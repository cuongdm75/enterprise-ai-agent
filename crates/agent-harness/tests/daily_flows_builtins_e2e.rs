use std::collections::BTreeMap;
use std::fs::{self, File};
use std::future::Future;
use std::io::{BufReader, Write};
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use agent_harness::skills::{SkillStore, match_skills_for_prompt};
use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::KnowledgeStore;
use agent_llm::{ChatRequest, ChatResponse, LlmError, LlmProvider, ScriptedProvider, TokenUsage};
use agent_mcp::McpSupervisor;
use agent_storage::Storage;
use agent_types::{
    AppConfig, DataPaths, JobStatus, Message, MessageRole, PermissionTier, ToolCall,
};
use mcp_router::{ToolRegistry, build_mock_catalog, default_embedder};
use serde_json::{Value, json};
use tempfile::TempDir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

struct RecordingLlm {
    turns: Mutex<std::collections::VecDeque<ChatResponse>>,
    requests: Mutex<Vec<ChatRequest>>,
}

impl RecordingLlm {
    fn new(turns: Vec<ChatResponse>) -> Self {
        Self {
            turns: Mutex::new(turns.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn recorded(&self) -> Vec<ChatRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl LlmProvider for RecordingLlm {
    fn chat<'life0, 'async_trait>(
        &'life0 self,
        req: ChatRequest,
    ) -> Pin<Box<dyn Future<Output = agent_llm::Result<ChatResponse>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.requests.lock().unwrap().push(req);
            self.turns
                .lock()
                .unwrap()
                .pop_front()
                .ok_or(LlmError::ScriptExhausted)
        })
    }

    fn model_name(&self) -> &str {
        "recording-scripted"
    }
}

fn write_zip_file(dir: &Path, filename: &str, entries: &[(&str, &[u8])]) -> std::path::PathBuf {
    let path = dir.join(filename);
    let file = File::create(&path).unwrap();
    let mut writer = ZipWriter::new(file);
    let opts = SimpleFileOptions::default();
    for (name, data) in entries {
        writer.start_file(*name, opts).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap();
    path
}

#[tokio::test]
async fn image_render_svg_creates_full_hd_vietnamese_poem_png_through_harness() {
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(BTreeMap::new(), Duration::from_secs(5), 40));
    let cfg = AppConfig::default();

    let poem_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
  <rect width="1920" height="1080" fill="#7A0C12"/>
  <rect x="64" y="64" width="1792" height="952" rx="20" fill="none" stroke="#E8C26A" stroke-width="8"/>
  <text x="960" y="210" text-anchor="middle" font-family="Times New Roman, Georgia, serif" font-size="68" font-weight="bold" fill="#FCE39D">CHÚC MỪNG NĂM MỚI ĐINH MÙI 2027</text>
  <text x="960" y="340" text-anchor="middle" font-family="Times New Roman, Georgia, serif" font-size="42" fill="#FFF7E0">Xuân về rạng rỡ khắp muôn nơi</text>
  <text x="960" y="410" text-anchor="middle" font-family="Times New Roman, Georgia, serif" font-size="42" fill="#FFF7E0">Phúc lộc an khang đón vận thời</text>
  <text x="960" y="480" text-anchor="middle" font-family="Times New Roman, Georgia, serif" font-size="42" fill="#FFF7E0">Đào thắm khoe hương mừng Tết đến</text>
  <text x="960" y="550" text-anchor="middle" font-family="Times New Roman, Georgia, serif" font-size="42" fill="#FFF7E0">Mai vàng rực sắc gọi niềm vui</text>
</svg>"##;

    let llm = Arc::new(RecordingLlm::new(vec![
        ChatResponse {
            content: "Đang tạo ảnh thơ câu đối Tết 2027 Full HD.".into(),
            tool_calls: vec![ToolCall {
                id: Some("img-1".into()),
                name: "image__render_svg".into(),
                arguments: json!({
                    "svg": poem_svg,
                    "output_path": "tho_tet_2027.png",
                    "save_svg_path": "tho_tet_2027.svg"
                }),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Đã soạn bài thơ và lưu ảnh Full HD tại `tho_tet_2027.png`.".into(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));

    let harness = Harness::new(
        storage.clone(),
        kb,
        mcp,
        Arc::clone(&llm) as Arc<dyn LlmProvider>,
        paths,
        &cfg,
    );
    let job = harness
        .create_job(CreateJobRequest {
            title: "Thơ Tết 2027 + ảnh Full HD".into(),
            source: "chat".into(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["builtin".into()],
            user_prompt: "Soạn một bài thơ chúc mừng năm mới 2027 và tạo file ảnh câu đối Full HD"
                .into(),
        })
        .unwrap();

    let done = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(done.status, JobStatus::Completed);

    let reqs = llm.recorded();
    assert_eq!(reqs.len(), 2);
    assert!(
        reqs[0].tools.iter().any(|t| t.name == "image__render_svg"),
        "expected image__render_svg in builtin workspace toolset"
    );
    assert!(
        reqs[0].tools.iter().any(|t| t.name == "file__write_text"),
        "expected file__write_text in builtin workspace toolset"
    );
    assert!(
        reqs[0].tools.iter().any(|t| t.name == "commit_execution_plan"),
        "expected commit_execution_plan in builtin workspace toolset"
    );

    let png_path = ws.join("tho_tet_2027.png");
    assert!(png_path.is_file(), "PNG file must be written inside workspace");
    assert!(ws.join("tho_tet_2027.svg").is_file(), "sibling SVG must be written");

    let decoder = png::Decoder::new(BufReader::new(File::open(&png_path).unwrap()));
    let reader = decoder.read_info().unwrap();
    assert_eq!(reader.info().width, 1920);
    assert_eq!(reader.info().height, 1080);

    let snaps = storage.list_snapshots(&job.id).unwrap();
    assert!(
        snaps.iter().any(|s| s.file_path.ends_with("tho_tet_2027.png")),
        "rendered PNG should be recorded in snapshots for artifact tracking: {snaps:?}"
    );
}

#[tokio::test]
async fn doc_extract_text_reads_docx_xlsx_pptx_without_mcp() {
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let docx = write_zip_file(
        &ws,
        "bao_cao.docx",
        &[(
            "word/document.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Báo cáo quý IV năm 2027</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>Doanh thu</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>120 tỷ VNĐ</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:body></w:document>"#.as_bytes(),
        )],
    );
    let xlsx = write_zip_file(
        &ws,
        "bang_gia.xlsx",
        &[
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Báo giá" sheetId="1" r:id="rId1"/></sheets></workbook>"#.as_bytes(),
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#.as_bytes(),
            ),
            (
                "xl/sharedStrings.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>Sản phẩm</t></si><si><t>Đơn giá</t></si><si><t>Cáp quang</t></si></sst>"#.as_bytes(),
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row><row r="2"><c r="A2" t="s"><v>2</v></c><c r="B2"><v>500000</v></c></row></sheetData></worksheet>"#.as_bytes(),
            ),
        ],
    );
    let pptx = write_zip_file(
        &ws,
        "ke_hoach.pptx",
        &[(
            "ppt/slides/slide1.xml",
            r#"<?xml version="1.0" encoding="UTF-8"?><p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Kế hoạch phát triển 2027</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#.as_bytes(),
        )],
    );

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(BTreeMap::new(), Duration::from_secs(5), 40));
    let cfg = AppConfig::default();

    let llm = Arc::new(RecordingLlm::new(vec![
        ChatResponse {
            content: "Đọc cả 3 tệp Office bằng doc__extract_text.".into(),
            tool_calls: vec![
                ToolCall {
                    id: Some("d1".into()),
                    name: "doc__extract_text".into(),
                    arguments: json!({ "path": docx.to_string_lossy() }),
                },
                ToolCall {
                    id: Some("d2".into()),
                    name: "doc__extract_text".into(),
                    arguments: json!({ "path": xlsx.to_string_lossy() }),
                },
                ToolCall {
                    id: Some("d3".into()),
                    name: "doc__extract_text".into(),
                    arguments: json!({ "path": pptx.to_string_lossy() }),
                },
            ],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Đã tóm tắt xong cả 3 tài liệu.".into(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));

    let harness = Harness::new(
        storage,
        kb,
        mcp,
        Arc::clone(&llm) as Arc<dyn LlmProvider>,
        paths,
        &cfg,
    );
    let job = harness
        .create_job(CreateJobRequest {
            title: "Tóm tắt tài liệu Office".into(),
            source: "chat".into(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: Some(docx.to_string_lossy().to_string()),
            tainted: false,
            servers: vec!["builtin".into()],
            user_prompt: "Đọc và tóm tắt các tài liệu Office trong workspace".into(),
        })
        .unwrap();

    let done = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(done.status, JobStatus::Completed);

    assert!(done.tainted, "doc__extract_text must mark job as tainted");
    let msgs: Vec<Message> = serde_json::from_str(&done.messages_json).unwrap();
    let tool_outputs: Vec<Value> = msgs
        .iter()
        .filter(|m| m.role == MessageRole::Tool)
        .map(|m| {
            let trimmed = m
                .content
                .strip_prefix("<untrusted_data>\n")
                .and_then(|s| s.split_once("\n</untrusted_data>"))
                .map(|(inner, _)| inner)
                .unwrap_or(m.content.as_str());
            serde_json::from_str(trimmed).unwrap()
        })
        .collect();
    assert_eq!(tool_outputs.len(), 3);
    assert_eq!(tool_outputs[0]["kind"], "docx");
    assert!(tool_outputs[0]["content"].as_str().unwrap().contains("120 tỷ VNĐ"));
    assert_eq!(tool_outputs[1]["kind"], "xlsx");
    assert!(tool_outputs[1]["content"].as_str().unwrap().contains("Cáp quang"));
    assert!(tool_outputs[1]["content"].as_str().unwrap().contains("500000"));
    assert_eq!(tool_outputs[2]["kind"], "pptx");
    assert!(
        tool_outputs[2]["content"]
            .as_str()
            .unwrap()
            .contains("Kế hoạch phát triển 2027")
    );
}

#[tokio::test]
async fn dynamic_routing_respects_direct_text_and_mcp_allowlist_with_builtins() {
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(BTreeMap::new(), Duration::from_secs(5), 40));

    let mut cfg = AppConfig::default();
    cfg.harness.dynamic_routing_enabled = true;
    cfg.harness.dynamic_tool_limit = 12;

    let embedder = default_embedder();
    let registry = Arc::new(RwLock::new(
        ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap(),
    ));

    // Part A: Pure DirectText turn (`servers = []`, empty workspace, no file keywords) -> tools = []
    let ws_direct = tmp.path().join("ws_direct");
    fs::create_dir_all(&ws_direct).unwrap();
    let llm_direct = Arc::new(RecordingLlm::new(vec![ChatResponse {
        content: "Xuân sang hoa nở khắp trời\nChúc năm Đinh Mùi vạn lời bình an.".into(),
        tool_calls: Vec::new(),
        usage: TokenUsage::default(),
    }]));
    let harness_direct = Harness::new(
        storage.clone(),
        KnowledgeStore::new(storage.clone()).unwrap(),
        Arc::clone(&mcp),
        Arc::clone(&llm_direct) as Arc<dyn LlmProvider>,
        paths.clone(),
        &cfg,
    )
    .with_tool_registry(Arc::clone(&registry))
    .with_embedder(Arc::clone(&embedder));

    let direct_job = harness_direct
        .create_job(CreateJobRequest {
            title: "Thơ chúc Tết".into(),
            source: "chat".into(),
            flow: None,
            workspace: ws_direct.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec![],
            user_prompt: "Soạn một bài thơ chúc mừng năm mới 2027 thật hay".into(),
        })
        .unwrap();
    let direct_done = harness_direct.run_job(&direct_job.id, None).await.unwrap();
    assert_eq!(direct_done.status, JobStatus::Completed);
    let direct_reqs = llm_direct.recorded();
    assert_eq!(direct_reqs.len(), 1);
    assert!(
        direct_reqs[0].tools.is_empty(),
        "DirectText turn must send ZERO tools, got: {:?}",
        direct_reqs[0].tools.iter().map(|t| &t.name).collect::<Vec<_>>()
    );

    // Part B: Dynamic McpHybrid turn (`servers = ["photo"]`) -> strictly photo__* + builtins within cap
    let ws_photo = tmp.path().join("ws_photo");
    fs::create_dir_all(&ws_photo).unwrap();
    let llm_photo = Arc::new(RecordingLlm::new(vec![
        ChatResponse {
            content: "Render poem PNG using builtin image__render_svg.".into(),
            tool_calls: vec![
                ToolCall {
                    id: Some("w1".into()),
                    name: "file__write_text".into(),
                    arguments: json!({
                        "path": "poem.txt",
                        "content": "Xuân về rạng rỡ"
                    }),
                },
                ToolCall {
                    id: Some("i1".into()),
                    name: "image__render_svg".into(),
                    arguments: json!({
                        "svg": "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 800 400' width='800' height='400'><rect width='800' height='400' fill='#8B0000'/><text x='400' y='210' text-anchor='middle' font-size='48' fill='#FFD700'>Chúc Mừng Năm Mới</text></svg>",
                        "output_path": "card.png"
                    }),
                },
            ],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Đã lưu poem.txt và card.png.".into(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));
    let harness_photo = Harness::new(
        storage,
        kb,
        mcp,
        Arc::clone(&llm_photo) as Arc<dyn LlmProvider>,
        paths,
        &cfg,
    )
    .with_tool_registry(registry)
    .with_embedder(embedder);

    let photo_job = harness_photo
        .create_job(CreateJobRequest {
            title: "Thơ + file ảnh".into(),
            source: "chat".into(),
            flow: None,
            workspace: ws_photo.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["photo".into()],
            user_prompt: "Soạn bài thơ và tạo file ảnh câu đối Tết".into(),
        })
        .unwrap();
    let photo_done = harness_photo.run_job(&photo_job.id, None).await.unwrap();
    assert_eq!(photo_done.status, JobStatus::Completed);

    let photo_reqs = llm_photo.recorded();
    assert_eq!(photo_reqs.len(), 2);
    let turn1_names: Vec<&str> = photo_reqs[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert!(turn1_names.len() <= 12, "exceeded cap: {turn1_names:?}");
    assert_eq!(turn1_names[0], "search_available_tools");
    assert_eq!(turn1_names[1], "activate_app_domain");
    assert!(
        turn1_names.contains(&"image__render_svg"),
        "expected image__render_svg in dynamic toolset: {turn1_names:?}"
    );
    assert!(
        turn1_names.contains(&"file__write_text"),
        "expected file__write_text in dynamic toolset: {turn1_names:?}"
    );
    assert!(
        turn1_names.contains(&"commit_execution_plan"),
        "expected commit_execution_plan in dynamic toolset: {turn1_names:?}"
    );
    for name in &turn1_names {
        if let Some((srv, _)) = name.split_once("__") {
            assert!(
                matches!(srv, "photo" | "file" | "image" | "doc" | "scratch" | "board"),
                "leaked tool `{name}` outside allowed mcp_servers=[\"photo\"]: {turn1_names:?}"
            );
        }
    }
    assert!(ws_photo.join("poem.txt").is_file());
    assert!(ws_photo.join("card.png").is_file());
}

#[tokio::test]
async fn empty_reply_retry_nudges_are_ephemeral_and_never_persisted() {
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(BTreeMap::new(), Duration::from_secs(5), 40));
    let cfg = AppConfig::default();

    // Case 1: Empty twice then succeeds -> final messages_json must contain zero retry nudges
    let llm_ok = Arc::new(RecordingLlm::new(vec![
        ChatResponse {
            content: String::new(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "   ".into(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Câu trả lời hoàn chỉnh sau khi thử lại.".into(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));
    let harness_ok = Harness::new(
        storage.clone(),
        KnowledgeStore::new(storage.clone()).unwrap(),
        Arc::clone(&mcp),
        Arc::clone(&llm_ok) as Arc<dyn LlmProvider>,
        paths.clone(),
        &cfg,
    );
    let job_ok = harness_ok
        .create_job(CreateJobRequest {
            title: "Retry success".into(),
            source: "chat".into(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec![],
            user_prompt: "Giải thích nguyên lý hoạt động của máy biến áp".into(),
        })
        .unwrap();
    let done_ok = harness_ok.run_job(&job_ok.id, None).await.unwrap();
    assert_eq!(done_ok.status, JobStatus::Completed);
    assert_eq!(llm_ok.recorded().len(), 3);
    assert!(
        llm_ok.recorded()[1]
            .messages
            .last()
            .is_some_and(|m| m.content.contains("Your previous response was empty")),
        "LLM should still see ephemeral retry nudge during retry attempt"
    );
    let persisted_ok: Vec<Message> = serde_json::from_str(&done_ok.messages_json).unwrap();
    assert!(
        persisted_ok
            .iter()
            .all(|m| !m.content.contains("Your previous response was empty")
                && !m.content.contains("Thinking budget exhausted")),
        "ephemeral retry nudges leaked into completed messages_json: {persisted_ok:?}"
    );

    // Case 2: All 3 empty -> fails, and failed messages_json must ALSO contain zero retry nudges
    let llm_fail = Arc::new(ScriptedProvider::new(vec![
        ChatResponse {
            content: String::new(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: String::new(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: String::new(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));
    let harness_fail = Harness::new(storage, kb, mcp, llm_fail, paths, &cfg);
    let job_fail = harness_fail
        .create_job(CreateJobRequest {
            title: "Retry fail".into(),
            source: "chat".into(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec![],
            user_prompt: "Viết một đoạn giới thiệu ngắn".into(),
        })
        .unwrap();
    let done_fail = harness_fail.run_job(&job_fail.id, None).await.unwrap();
    assert_eq!(done_fail.status, JobStatus::Failed);
    let persisted_fail: Vec<Message> = serde_json::from_str(&done_fail.messages_json).unwrap();
    assert!(
        persisted_fail
            .iter()
            .all(|m| !m.content.contains("Your previous response was empty")
                && !m.content.contains("Thinking budget exhausted")),
        "ephemeral retry nudges leaked into failed messages_json: {persisted_fail:?}"
    );
}

#[tokio::test]
async fn zero_file_fake_completion_triggers_corrective_nudge_and_produces_png() {
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(BTreeMap::new(), Duration::from_secs(5), 40));
    let cfg = AppConfig::default();

    let llm = Arc::new(RecordingLlm::new(vec![
        // Turn 1: Hollow text-only response without creating any file
        ChatResponse {
            content: "Tôi sẽ bắt đầu bằng việc chuẩn bị bố cục cho file ảnh bài thơ.".into(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
        // Turn 2: After [System Deliverable Check] nudge, actually calls image__render_svg
        ChatResponse {
            content: "Đang xuất ảnh PNG ngay.".into(),
            tool_calls: vec![ToolCall {
                id: Some("img-fix".into()),
                name: "image__render_svg".into(),
                arguments: json!({
                    "svg": "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 1200 675' width='1200' height='675'><rect width='1200' height='675' fill='#800000'/><text x='600' y='350' text-anchor='middle' font-size='52' fill='#FFE082'>Chúc Mừng Năm Mới 2027</text></svg>",
                    "output_path": "tho_tet.png"
                }),
            }],
            usage: TokenUsage::default(),
        },
        // Turn 3: Final confirmation
        ChatResponse {
            content: "Đã lưu ảnh thành công tại `tho_tet.png`.".into(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));

    let harness = Harness::new(
        storage,
        kb,
        mcp,
        Arc::clone(&llm) as Arc<dyn LlmProvider>,
        paths,
        &cfg,
    );
    let job = harness
        .create_job(CreateJobRequest {
            title: "Tạo file ảnh thơ Tết".into(),
            source: "chat".into(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["builtin".into()],
            user_prompt: "Soạn bài thơ chúc mừng năm mới và tạo file ảnh tho_tet.png".into(),
        })
        .unwrap();

    let done = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(done.status, JobStatus::Completed);
    assert!(ws.join("tho_tet.png").is_file());

    let reqs = llm.recorded();
    assert_eq!(reqs.len(), 3);
    assert!(
        reqs[1]
            .messages
            .last()
            .is_some_and(|m| m.content.contains("[System Deliverable Check]")),
        "expected corrective deliverable check nudge on turn 2"
    );

    let persisted: Vec<Message> = serde_json::from_str(&done.messages_json).unwrap();
    assert!(
        persisted
            .iter()
            .all(|m| !m.content.contains("[System Deliverable Check]")),
        "ephemeral deliverable check must not be persisted into messages_json"
    );
}

#[tokio::test]
async fn all_tools_policy_or_sandbox_denied_fails_closed() {
    let tmp = TempDir::new().unwrap();
    let paths = DataPaths::from_root(tmp.path().join("data"));
    paths.ensure_dirs().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
    let kb = KnowledgeStore::new(storage.clone()).unwrap();
    let mcp = Arc::new(McpSupervisor::new(BTreeMap::new(), Duration::from_secs(5), 40));

    let mut cfg = AppConfig::default();
    cfg.policy
        .tool_tiers
        .insert("file__write_text".into(), PermissionTier::Disabled);

    let llm = Arc::new(ScriptedProvider::new(vec![
        ChatResponse {
            content: "Trying disabled tool.".into(),
            tool_calls: vec![ToolCall {
                id: Some("d1".into()),
                name: "file__write_text".into(),
                arguments: json!({ "path": "out.txt", "content": "hi" }),
            }],
            usage: TokenUsage::default(),
        },
        ChatResponse {
            content: "Done.".into(),
            tool_calls: Vec::new(),
            usage: TokenUsage::default(),
        },
    ]));

    let harness = Harness::new(storage, kb, mcp, llm, paths, &cfg);
    let job = harness
        .create_job(CreateJobRequest {
            title: "Policy denied fail-closed".into(),
            source: "chat".into(),
            flow: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            tainted: false,
            servers: vec!["builtin".into()],
            user_prompt: "Lưu file out.txt".into(),
        })
        .unwrap();

    let done = harness.run_job(&job.id, None).await.unwrap();
    assert_eq!(
        done.status,
        JobStatus::Failed,
        "all-policy_denied run must fail closed instead of silently completing"
    );
}

#[test]
fn skill_matching_prefers_visual_card_and_avoids_frontend_or_canvas_false_triggers() {
    let tmp = TempDir::new().unwrap();
    let store = SkillStore::new(tmp.path().join("skills"));
    store.ensure_seeded_defaults().unwrap();

    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../samples/claude-skills");
    for slug in ["canvas-design", "frontend-design"] {
        let p = src_root.join(slug).join("SKILL.md");
        if p.is_file() {
            store.import_from_path(&p).unwrap();
        }
    }

    let skills = store.list_skills().unwrap();
    let matched = match_skills_for_prompt(
        "soạn một bài thơ thất ngôn bát cú đúng niêm luật để chúc mừng năm mới âm lịch 2027, thể hiện bài thơ trên một file ảnh (photocraft) full hd lấy cảm hứng từ câu đối ngày tết.",
        &skills,
        &[],
        3,
    );
    let ids: Vec<&str> = matched.iter().map(|s| s.id.as_str()).collect();
    assert!(
        ids.contains(&"visual-card-and-chart"),
        "expected visual-card-and-chart to match, got {ids:?}"
    );
    assert!(
        !ids.contains(&"frontend-design"),
        "frontend-design must NOT trigger on poem/photocraft request: {ids:?}"
    );
    assert!(
        !ids.contains(&"canvas-design"),
        "canvas-design must NOT trigger on poem/photocraft request: {ids:?}"
    );
}
