use std::fs;
use std::future::Future;
use std::io::Write;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_harness::swarm::{CreateSwarmRequest, SwarmOrchestrator};
use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatRequest, ChatResponse, LlmProvider, TokenUsage};
use agent_mcp::McpSupervisor;
use agent_storage::Storage;
use agent_types::{AppConfig, DataPaths, SwarmMessageKind, SwarmStatus};
use serde_json::{Value, json};
use tempfile::TempDir;
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

fn write_real_docx(path: &Path, paragraphs: &[&str]) {
    let file = fs::File::create(path).expect("create docx file");
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("[Content_Types].xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#,
    )
    .unwrap();

    zip.start_file("_rels/.rels", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#,
    )
    .unwrap();

    let mut body = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
    );
    for p in paragraphs {
        let escaped = p
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        body.push_str(&format!("<w:p><w:r><w:t>{escaped}</w:t></w:r></w:p>"));
    }
    body.push_str("</w:body></w:document>");

    zip.start_file("word/document.xml", opts).unwrap();
    zip.write_all(body.as_bytes()).unwrap();
    zip.finish().unwrap();
}

enum JudgeMode {
    Inflated92,
    Good91WithEvidence,
    UnparseableProse,
}

struct RubricTestLlm {
    expected_outputs: Vec<String>,
    worker_summary: String,
    judge_mode: JudgeMode,
    captured_eval_user_prompt: Mutex<Option<String>>,
    captured_eval_sys_prompt: Mutex<Option<String>>,
    saw_extracted_excerpt: AtomicBool,
}

impl LlmProvider for RubricTestLlm {
    fn model_name(&self) -> &str {
        "rubric-test-model"
    }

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
                    "goal": "Prepare market analysis report",
                    "analysis": "Single report writer stage",
                    "selectedSkills": [],
                    "tasks": [{
                        "agentKey": "report-writer",
                        "name": "Report Writer",
                        "objective": "Produce the requested report file",
                        "assignedSkills": [],
                        "servers": [],
                        "dependsOn": [],
                        "expectedOutputs": self.expected_outputs
                    }]
                })
                .to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    prompt_tokens: 40,
                    completion_tokens: 20,
                },
            }
        } else if sys.contains("Swarm Quality Evaluator") {
            *self.captured_eval_sys_prompt.lock().unwrap() = Some(sys.to_string());
            *self.captured_eval_user_prompt.lock().unwrap() = Some(usr.to_string());
            if usr.contains("<<<EXTRACTED CONTENT EXCERPT>>>") {
                self.saw_extracted_excerpt.store(true, Ordering::SeqCst);
            }
            let content = match self.judge_mode {
                JudgeMode::Inflated92 => json!({
                    "approved": true,
                    "score": 92,
                    "summary": "Worker completed successfully and formatted .docx report was generated and validated without errors.",
                    "findings": [],
                    "reworkTargets": []
                })
                .to_string(),
                JudgeMode::Good91WithEvidence => json!({
                    "approved": true,
                    "score": 91,
                    "summary": "Bao_cao_TTCK_chuan.docx meets all user requirements with concrete VN-Index, macro, trend, and recommendation analysis.",
                    "findings": [
                        "Bao_cao_TTCK_chuan.docx validated as clean OOXML with 120+ substantive words and concrete market figures."
                    ],
                    "requirementChecks": [
                        {
                            "requirement": "REQ-1 Word report (.docx)",
                            "met": true,
                            "evidence": "Bao_cao_TTCK_chuan.docx: 'VN-Index tăng 1,85% lên 1.285,4 điểm với thanh khoản bình quân 18.400 tỷ đồng/phiên'"
                        },
                        {
                            "requirement": "Recommendations & rationale",
                            "met": true,
                            "evidence": "Bao_cao_TTCK_chuan.docx: 'Khuyến nghị nâng tỷ trọng cổ phiếu lên 70% danh mục'"
                        }
                    ],
                    "quotedEvidence": [
                        "Bao_cao_TTCK_chuan.docx: 'Chỉ số CPI tháng 11 tăng 2,77% so với cùng kỳ, tỷ giá USD/VND ổn định quanh 25.380 đồng'"
                    ],
                    "reworkTargets": []
                })
                .to_string(),
                JudgeMode::UnparseableProse => {
                    "Overall the task looks great! Everything completed smoothly. Final rating: 92/100."
                        .to_string()
                }
            };
            ChatResponse {
                content,
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    prompt_tokens: 60,
                    completion_tokens: 30,
                },
            }
        } else if sys.contains("Swarm Skill-Improver Agent") {
            ChatResponse {
                content: "skip".to_string(),
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    prompt_tokens: 20,
                    completion_tokens: 10,
                },
            }
        } else {
            ChatResponse {
                content: self.worker_summary.clone(),
                tool_calls: Vec::new(),
                usage: TokenUsage {
                    prompt_tokens: 30,
                    completion_tokens: 20,
                },
            }
        };

        Box::pin(async move { Ok(resp) })
    }
}

fn build_orchestrator(tmp: &TempDir, llm: Arc<dyn LlmProvider>) -> SwarmOrchestrator {
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let knowledge = KnowledgeStore::new(storage.clone()).unwrap();
    let cfg = AppConfig::default();
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(5),
        40,
    ));
    SwarmOrchestrator::new(storage, knowledge, mcp, llm, paths, &cfg)
}

#[tokio::test]
async fn evaluator_e2e_template_only_docx_scores_low_despite_optimistic_judge() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_template_docx");
    fs::create_dir_all(&ws).unwrap();

    // Place a valid OOXML `.docx` on disk whose body is only a template skeleton (mirrors real Swarm 733174e3).
    let docx_path = ws.join("Bao_cao_phan_tich_TTCK_Viet_Nam_tuan.docx");
    write_real_docx(
        &docx_path,
        &[
            "1. Tóm tắt điều hành",
            "chưa có dữ liệu công bố",
            "2. Diễn biến thị trường trong tuần",
            "3. Các thay đổi vĩ mô và tác động",
            "- Lãi suất: chưa có dữ liệu công bố\\n- Tỷ giá: cao hơn niêm yết, vẫn thấp hơn đầu năm\\n- CPI: chưa có dữ liệu công bố\\n- Tín dụng: chưa có dữ liệu công bố",
            "4. Nhận diện xu thế thị trường và nhóm ngành",
            "chưa có dữ liệu công bố",
            "5. Rủi ro và kịch bản",
            "chưa có dữ liệu công bố",
            "6. KHUYẾN NGHỊ",
            "- Khuyến nghị: chưa có dữ liệu công bố (liên kết với các luận cứ vĩ mô trên)",
            "7. PHỤ LỤC NGUỒN THAM CHIẾU",
            "- Nguồn 1: Tiêu đề bài – ngày đăng DD/MM/YYYY\\n- Nguồn 2: Tiêu đề bài – ngày đăng DD/MM/YYYY",
        ],
    );

    let llm = Arc::new(RubricTestLlm {
        expected_outputs: vec!["Bao_cao_phan_tich_TTCK_Viet_Nam_tuan.docx".to_string()],
        worker_summary: "Báo cáo đã được tạo và lưu thành công tại Bao_cao_phan_tich_TTCK_Viet_Nam_tuan.docx. Đã kiểm tra doc__ooxml_validate không có lỗi.".to_string(),
        judge_mode: JudgeMode::Inflated92,
        captured_eval_user_prompt: Mutex::new(None),
        captured_eval_sys_prompt: Mutex::new(None),
        saw_extracted_excerpt: AtomicBool::new(false),
    });

    let orch = build_orchestrator(&tmp, llm.clone());
    let req = CreateSwarmRequest {
        prompt: "tìm kiếm các bài báo phân tích thị trường chứng khoán Việt nam tuần vừa rồi, phân tích các thay đổi vĩ mô và xu thế thị trường. Soạn báo cáo là file docx, có đưa ra các lý do khuyến nghị.".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 0,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };

    let run = orch.create_run(req).unwrap();
    let detail = orch.execute_run(&run.id, &[], false).await.unwrap();

    // Judge must have received the extracted DOCX text and template warning.
    assert!(llm.saw_extracted_excerpt.load(Ordering::SeqCst));
    let eval_user = llm.captured_eval_user_prompt.lock().unwrap().clone().unwrap();
    assert!(
        eval_user.contains("chưa có dữ liệu công bố"),
        "evaluator prompt must include extracted docx content"
    );
    assert!(
        eval_user.contains("[TEMPLATE-ONLY/EMPTY DELIVERABLE]"),
        "evaluator prompt must flag template-only docx in pre-audit warnings"
    );

    let eval_sys = llm.captured_eval_sys_prompt.lock().unwrap().clone().unwrap();
    assert!(eval_sys.contains("Calibrated Score Bands"));
    assert!(eval_sys.contains("Mandatory Evidence Quoting"));

    // Score MUST be hard-capped low (<= 45), NOT 92!
    let score = detail.run.evaluation_score.expect("score should be present");
    assert!(
        score <= 45,
        "template-only docx must score <= 45 even if judge returned 92, got {score}"
    );

    let eval_msg = detail
        .messages
        .iter()
        .find(|m| m.kind == SwarmMessageKind::Evaluation)
        .expect("evaluation message");
    assert!(eval_msg.content.contains("Cần chỉnh sửa"));
    let meta: Value = eval_msg.metadata.clone().expect("evaluation metadata");
    assert_eq!(meta["approved"], json!(false));
    assert!(
        meta["appliedCaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str().unwrap_or("").contains("template_only_deliverable"))
    );

    let final_out = detail.run.final_output.as_deref().unwrap_or("");
    assert!(
        final_out.contains("Cảnh báo chất lượng Swarm"),
        "low-scoring template docx run must display quality warning banner"
    );
}

#[tokio::test]
async fn evaluator_e2e_good_substantive_docx_scores_high() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_good_docx");
    fs::create_dir_all(&ws).unwrap();

    let docx_path = ws.join("Bao_cao_TTCK_chuan.docx");
    write_real_docx(
        &docx_path,
        &[
            "BÁO CÁO PHÂN TÍCH THỊ TRƯỜNG CHỨNG KHOÁN VIỆT NAM TUẦN 15-21/12/2026",
            "Ngày phát hành: 21/12/2026 | Đơn vị: Phòng Phân tích Đầu tư",
            "1. TÓM TẮT ĐIỀU HÀNH",
            "Trong tuần giao dịch 15/12 đến 21/12/2026, chỉ số VN-Index tăng 1,85% đóng cửa tại 1.285,4 điểm với thanh khoản bình quân trên sàn HOSE đạt 18.400 tỷ đồng/phiên. Khối ngoại quay lại mua ròng 1.120 tỷ đồng tập trung vào nhóm ngân hàng và công nghệ thông tin.",
            "2. PHÂN TÍCH CÁC THAY ĐỔI VĨ MÔ",
            "Ngân hàng Nhà nước tiếp tục giữ ổn định lãi suất điều hành; tỷ giá USD/VND tại Vietcombank ổn định quanh 25.380 đồng khi chỉ số DXY hạ nhiệt về 104,2. Chỉ số CPI tháng 11 tăng 2,77% so với cùng kỳ, thấp hơn mục tiêu 4,0% của Quốc hội, tạo dư địa tăng trưởng tín dụng toàn hệ thống đạt 13,8%.",
            "3. XU THẾ THỊ TRƯỜNG VÀ NHÓM NGÀNH",
            "Xu thế thị trường ngắn hạn chuyển sang tích lũy tích cực hướng tới vùng kháng cự 1.300 điểm. Nhóm ngân hàng (VCB, ACB, MBB) và khu công nghiệp dẫn dắt dòng tiền nhờ kết quả kinh doanh quý 4 dự phóng tăng trưởng 16%.",
            "4. KHUYẾN NGHỊ ĐẦU TƯ VÀ LÝ DO",
            "Khuyến nghị nâng tỷ trọng cổ phiếu lên 70% danh mục và giữ 30% tiền mặt phòng thủ. Lý do khuyến nghị: định giá P/B ngành ngân hàng ở mức hấp dẫn 1,3 lần, áp lực tỷ giá hạ nhiệt, và dòng vốn FDI giải ngân duy trì đà tăng trưởng ổn định.",
            "5. NGUỒN THAM CHIẾU",
            "Sở Giao dịch Chứng khoán TP.HCM (HOSE, 21/12/2026), Tổng cục Thống kê (GSO, 12/2026), CafeF và Vietstock tuần 15-21/12/2026.",
        ],
    );

    let llm = Arc::new(RubricTestLlm {
        expected_outputs: vec!["Bao_cao_TTCK_chuan.docx".to_string()],
        worker_summary: "Báo cáo đã được tạo và lưu thành công tại Bao_cao_TTCK_chuan.docx.".to_string(),
        judge_mode: JudgeMode::Good91WithEvidence,
        captured_eval_user_prompt: Mutex::new(None),
        captured_eval_sys_prompt: Mutex::new(None),
        saw_extracted_excerpt: AtomicBool::new(false),
    });

    let orch = build_orchestrator(&tmp, llm.clone());
    let req = CreateSwarmRequest {
        prompt: "tìm kiếm các bài báo phân tích thị trường chứng khoán Việt nam tuần vừa rồi, phân tích các thay đổi vĩ mô và xu thế thị trường. Soạn báo cáo là file docx, có đưa ra các lý do khuyến nghị.".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 0,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };

    let run = orch.create_run(req).unwrap();
    let detail = orch.execute_run(&run.id, &[], false).await.unwrap();

    assert_eq!(detail.run.status, SwarmStatus::Completed);
    assert_eq!(detail.run.evaluation_score, Some(91));

    let eval_msg = detail
        .messages
        .iter()
        .find(|m| m.kind == SwarmMessageKind::Evaluation)
        .expect("evaluation message");
    assert!(eval_msg.content.contains("91/100"));
    assert!(eval_msg.content.contains("Đạt yêu cầu"));
    let meta: Value = eval_msg.metadata.clone().expect("evaluation metadata");
    assert_eq!(meta["approved"], json!(true));
    assert_eq!(meta["scoreBand"], json!("exemplary"));
    assert!(meta["appliedCaps"].as_array().unwrap().is_empty());

    let final_out = detail.run.final_output.as_deref().unwrap_or("");
    assert!(!final_out.contains("Cảnh báo chất lượng Swarm"));
}

#[tokio::test]
async fn evaluator_e2e_missing_deliverable_hard_capped_at_or_below_50() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_missing_deliverable");
    fs::create_dir_all(&ws).unwrap();

    // Only write a markdown note; the required `.docx` and `.xlsx` do not exist.
    fs::write(
        ws.join("notes.md"),
        "# Research Notes\n\nCollected macro notes, did not export docx or xlsx.",
    )
    .unwrap();

    let llm = Arc::new(RubricTestLlm {
        expected_outputs: vec!["notes.md".to_string()],
        worker_summary: "Đã hoàn tất thu thập ghi chú.".to_string(),
        judge_mode: JudgeMode::Inflated92,
        captured_eval_user_prompt: Mutex::new(None),
        captured_eval_sys_prompt: Mutex::new(None),
        saw_extracted_excerpt: AtomicBool::new(false),
    });

    let orch = build_orchestrator(&tmp, llm);
    let req = CreateSwarmRequest {
        prompt: "Thống kê dữ liệu vào một file xlsx và xuất ra file báo cáo docx.".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 0,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };

    let run = orch.create_run(req).unwrap();
    let detail = orch.execute_run(&run.id, &[], false).await.unwrap();

    let score = detail.run.evaluation_score.expect("score should be present");
    assert!(
        score <= 50,
        "missing required .docx/.xlsx deliverables must cap score <= 50, got {score}"
    );

    let eval_msg = detail
        .messages
        .iter()
        .find(|m| m.kind == SwarmMessageKind::Evaluation)
        .expect("evaluation message");
    let meta: Value = eval_msg.metadata.clone().expect("evaluation metadata");
    assert_eq!(meta["approved"], json!(false));
    assert!(
        meta["appliedCaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str().unwrap_or("").contains("missing_deliverable"))
    );
}

#[tokio::test]
async fn evaluator_e2e_parse_failure_treats_as_fail_unknown_without_high_fallback() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_parse_fail");
    fs::create_dir_all(&ws).unwrap();

    fs::write(
        ws.join("output.md"),
        "# Analysis\n\nDetailed summary of findings with real content.",
    )
    .unwrap();

    let llm = Arc::new(RubricTestLlm {
        expected_outputs: vec!["output.md".to_string()],
        worker_summary: "Wrote output.md".to_string(),
        judge_mode: JudgeMode::UnparseableProse,
        captured_eval_user_prompt: Mutex::new(None),
        captured_eval_sys_prompt: Mutex::new(None),
        saw_extracted_excerpt: AtomicBool::new(false),
    });

    let orch = build_orchestrator(&tmp, llm);
    let req = CreateSwarmRequest {
        prompt: "Summarize analysis notes".to_string(),
        input_path: None,
        workspace: ws.to_string_lossy().to_string(),
        max_rework_rounds: 0,
        skill_hints: Vec::new(),
        auto_apply_skill_improvements: false,
    };

    let run = orch.create_run(req).unwrap();
    let detail = orch.execute_run(&run.id, &[], false).await.unwrap();

    // Parse failure MUST leave evaluation_score as None (unknown) — NEVER fallback 85 or 92!
    assert_eq!(
        detail.run.evaluation_score, None,
        "parse failure must store None (unknown), not a fallback score"
    );

    let eval_msg = detail
        .messages
        .iter()
        .find(|m| m.kind == SwarmMessageKind::Evaluation)
        .expect("evaluation message");
    assert!(eval_msg.content.contains("Không xác định"));
    let meta: Value = eval_msg.metadata.clone().expect("evaluation metadata");
    assert_eq!(meta["approved"], json!(false));
    assert_eq!(meta["status"], json!("parse_failed"));
    assert_eq!(meta["score"], json!(0));

    let final_out = detail.run.final_output.as_deref().unwrap_or("");
    assert!(final_out.contains("Cảnh báo chất lượng Swarm"));
    assert!(final_out.contains("Không xác định"));
}

#[tokio::test]
async fn evaluator_detects_md_placeholders_empty_sections_literal_newlines_and_broken_structure() {
    use agent_harness::evaluator::{
        EvaluationOutcome, EvaluationStatus, enforce_rubric_and_caps, inspect_workspace_evidence,
    };
    use agent_types::{SwarmAgentNode, SwarmAgentRole, SwarmAgentStatus, SwarmPlan, SwarmPlanTask};

    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_md_defects");
    fs::create_dir_all(&ws).unwrap();

    let md_path = ws.join("market_report.md");
    fs::write(
        &md_path,
        concat!(
            "# Báo cáo thị trường\n\n",
            "## 1. Tóm tắt\n",
            "Nội dung phân tích chi tiết với các số liệu thực tế tuần 21-27/12/2026 về VN-Index, tỷ giá USD/VND, giá dầu Brent và triển vọng lãi suất Fed trong giai đoạn tới.\n",
            "Dòng lỗi có literal \\n và thêm một \\n nữa trong cùng văn bản.\n\n",
            "## 2. Mục trống chưa viết\n",
            "##3. Heading lỗi thiếu khoảng trắng\n",
            "Còn sót [TODO] chưa hoàn thiện.\n\n",
            "| Cột A | Cột B | Cột C |\n",
            "| --- | --- |\n",
            "| 1 | 2 | 3 |\n\n",
            "```rust\nfn unclosed() {}\n"
        ),
    )
    .unwrap();

    let plan = SwarmPlan {
        goal: "Soạn báo cáo thị trường markdown".to_string(),
        analysis: "Test".to_string(),
        selected_skills: Vec::new(),
        tasks: vec![SwarmPlanTask {
            agent_key: "md-writer".to_string(),
            name: "MD Writer".to_string(),
            objective: "Write market_report.md".to_string(),
            assigned_skills: Vec::new(),
            servers: Vec::new(),
            depends_on: Vec::new(),
            expected_outputs: vec!["market_report.md".to_string()],
            model: None,
            write_scope: Vec::new(),
            concurrency_hint: None,
        }],
    };
    let workers = vec![SwarmAgentNode {
        id: "w1".to_string(),
        swarm_id: "sw1".to_string(),
        agent_key: "md-writer".to_string(),
        name: "MD Writer".to_string(),
        role: SwarmAgentRole::Subagent,
        status: SwarmAgentStatus::Completed,
        model: None,
        assigned_skills: Vec::new(),
        servers: Vec::new(),
        depends_on: Vec::new(),
        objective: "Write market_report.md".to_string(),
        attempt: 1,
        output_summary: Some("Wrote market_report.md".to_string()),
        artifacts: vec![md_path.to_string_lossy().to_string()],
        error: None,
        token_in: 10,
        token_out: 10,
        started_at: None,
        finished_at: None,
    }];

    let evidence = inspect_workspace_evidence(
        "Soạn báo cáo thị trường",
        &ws.to_string_lossy(),
        None,
        &plan,
        &workers,
        &[],
    );
    let art = &evidence.artifacts[0];
    assert!(art.placeholder_hits.iter().any(|h| h == "[TODO]"));
    assert!(art.literal_escaped_newline_count >= 2);
    assert!(!art.md_empty_sections.is_empty(), "expected empty md section detection");
    assert!(
        art.md_structure_issues.len() >= 3,
        "expected broken heading + table mismatch + unclosed code fence, got {:?}",
        art.md_structure_issues
    );
    assert!(evidence.has_hard_reject_defect());

    let outcome = enforce_rubric_and_caps(
        EvaluationOutcome {
            approved: true,
            score: 98,
            summary: "Looks fine".to_string(),
            findings: Vec::new(),
            rework_targets: Vec::new(),
            requirement_checks: Vec::new(),
            quoted_evidence: Vec::new(),
            applied_caps: Vec::new(),
            score_band: None,
            status: EvaluationStatus::Evaluated,
        },
        &evidence,
        &workers,
    );
    assert!(!outcome.approved);
    assert!(outcome.score <= 45, "got {}", outcome.score);
    assert!(!outcome.rework_targets.is_empty());
    let fb = &outcome.rework_targets[0].feedback;
    assert!(
        fb.contains("[CHỈNH SỬA]") || fb.contains("[LÀM LẠI]") || fb.contains("[CẬP NHẬT]"),
        "expected explicit action label in directive: {fb}"
    );
    assert!(fb.contains("100/100"), "expected 100/100 target criteria: {fb}");
}

#[test]
fn evaluator_enforces_unmet_requirement_checks_and_generates_directives_below_95() {
    use agent_harness::evaluator::{
        EvaluationOutcome, EvaluationStatus, RequirementCheck, enforce_rubric_and_caps,
        inspect_workspace_evidence,
    };
    use agent_types::{SwarmAgentNode, SwarmAgentRole, SwarmAgentStatus, SwarmPlan, SwarmPlanTask};

    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws_unmet_req");
    fs::create_dir_all(&ws).unwrap();
    let file_path = ws.join("summary.md");
    fs::write(
        &file_path,
        "# Summary\n\nDetailed market summary covering VN-Index trends, macroeconomic indicators, liquidity analysis, and sector outlook for the final week of December 2026 with verified numbers and clear narrative.",
    )
    .unwrap();

    let plan = SwarmPlan {
        goal: "Write summary".to_string(),
        analysis: "Test".to_string(),
        selected_skills: Vec::new(),
        tasks: vec![SwarmPlanTask {
            agent_key: "writer".to_string(),
            name: "Writer".to_string(),
            objective: "Write summary.md".to_string(),
            assigned_skills: Vec::new(),
            servers: Vec::new(),
            depends_on: Vec::new(),
            expected_outputs: vec!["summary.md".to_string()],
            model: None,
            write_scope: Vec::new(),
            concurrency_hint: None,
        }],
    };
    let workers = vec![SwarmAgentNode {
        id: "w1".to_string(),
        swarm_id: "sw2".to_string(),
        agent_key: "writer".to_string(),
        name: "Writer".to_string(),
        role: SwarmAgentRole::Subagent,
        status: SwarmAgentStatus::Completed,
        model: None,
        assigned_skills: Vec::new(),
        servers: Vec::new(),
        depends_on: Vec::new(),
        objective: "Write summary.md".to_string(),
        attempt: 1,
        output_summary: Some("Done".to_string()),
        artifacts: vec![file_path.to_string_lossy().to_string()],
        error: None,
        token_in: 10,
        token_out: 10,
        started_at: None,
        finished_at: None,
    }];

    let evidence = inspect_workspace_evidence(
        "Write summary",
        &ws.to_string_lossy(),
        None,
        &plan,
        &workers,
        &[],
    );

    // 1. Unmet requirement check MUST cap & reject even if judge approved at 97.
    let unmet = enforce_rubric_and_caps(
        EvaluationOutcome {
            approved: true,
            score: 97,
            summary: "Almost perfect".to_string(),
            findings: Vec::new(),
            rework_targets: Vec::new(),
            requirement_checks: vec![
                RequirementCheck {
                    requirement: "REQ-1 File exists".to_string(),
                    met: true,
                    evidence: "summary.md: 'Detailed market summary covering VN-Index trends'".to_string(),
                },
                RequirementCheck {
                    requirement: "REQ-2 Risk table".to_string(),
                    met: false,
                    evidence: "Missing risk matrix table".to_string(),
                },
            ],
            quoted_evidence: vec![
                "summary.md: 'Detailed market summary covering VN-Index trends'".to_string(),
            ],
            applied_caps: Vec::new(),
            score_band: None,
            status: EvaluationStatus::Evaluated,
        },
        &evidence,
        &workers,
    );
    assert!(!unmet.approved);
    assert!(unmet.score <= 55, "half unmet should cap <= 55, got {}", unmet.score);
    assert!(
        unmet
            .applied_caps
            .iter()
            .any(|c| c.contains("unmet_requirement_checks"))
    );
    assert!(!unmet.rework_targets.is_empty());
    assert!(unmet.rework_targets[0].feedback.contains("[CẬP NHẬT]"));

    // 2. Score 92 (< 95) with all requirements met still produces [CHỈNH SỬA] directive.
    let polish = enforce_rubric_and_caps(
        EvaluationOutcome {
            approved: true,
            score: 92,
            summary: "Good".to_string(),
            findings: vec!["Add exact timestamps for each source.".to_string()],
            rework_targets: Vec::new(),
            requirement_checks: vec![RequirementCheck {
                requirement: "REQ-1 File exists".to_string(),
                met: true,
                evidence: "summary.md: 'Detailed market summary covering VN-Index trends'".to_string(),
            }],
            quoted_evidence: vec![
                "summary.md: 'Detailed market summary covering VN-Index trends'".to_string(),
            ],
            applied_caps: Vec::new(),
            score_band: None,
            status: EvaluationStatus::Evaluated,
        },
        &evidence,
        &workers,
    );
    assert_eq!(polish.score, 92);
    assert_eq!(polish.rework_targets.len(), 1);
    assert!(polish.rework_targets[0].feedback.contains("[CHỈNH SỬA]"));
    assert!(polish.rework_targets[0].feedback.contains("100/100"));
}
