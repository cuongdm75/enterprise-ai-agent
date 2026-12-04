use std::collections::BTreeMap;

use agent_types::{FlowEdge, FlowGraph, FlowNode, FlowNodeKind, Job, PermissionTier, Step};
use chrono::Utc;
use serde_json::json;
use uuid::Uuid;

pub fn builtin_flow_graphs() -> Vec<FlowGraph> {
    vec![
        default_pdf_grid_word_graph(),
        default_mail_triage_graph(),
        default_business_jira_triage_graph(),
        default_cad_qto_graph(),
        default_media_brief_graph(),
    ]
}

pub fn default_pdf_grid_word_graph() -> FlowGraph {
    let mut tool_tiers = BTreeMap::new();
    tool_tiers.insert("pdf__extract_tables".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("grid__write_sheet".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("grid__read_sheet".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("word__write_report".into(), PermissionTier::DraftWrite);

    FlowGraph {
        id: "pdf-grid-word".to_string(),
        name: "PDF to Grid to Word".to_string(),
        description: "Extract tables from PDF input via PdfCraft, calculate totals in GridCraft, and generate an executive report in WordCraft.".to_string(),
        tainted_input: false,
        nodes: vec![
            FlowNode {
                id: "trigger_1".into(),
                kind: FlowNodeKind::Trigger,
                label: "Nhận file PDF đầu vào".into(),
                x: 40.0,
                y: 120.0,
                config: json!({
                    "trigger_type": "manual",
                    "extensions": ["pdf", "txt", "csv"]
                }),
            },
            FlowNode {
                id: "kb_1".into(),
                kind: FlowNodeKind::Knowledge,
                label: "Tra cứu SOP Báo giá".into(),
                x: 270.0,
                y: 120.0,
                config: json!({
                    "query": "quy trình báo giá bảng tính VAT báo cáo Word",
                    "tag": "SOP"
                }),
            },
            FlowNode {
                id: "extract_pdf".into(),
                kind: FlowNodeKind::CraftAction,
                label: "PdfCraft: Bóc tách bảng".into(),
                x: 500.0,
                y: 120.0,
                config: json!({
                    "server": "pdf",
                    "tool": "pdf__extract_tables",
                    "description": "Extract line items (item, qty, price) from the input PDF document."
                }),
            },
            FlowNode {
                id: "build_sheet".into(),
                kind: FlowNodeKind::CraftAction,
                label: "GridCraft: Lập bảng tính".into(),
                x: 730.0,
                y: 120.0,
                config: json!({
                    "server": "grid",
                    "tool": "grid__write_sheet",
                    "description": "Write calculated CSV spreadsheet with total column using GridCraft.",
                    "expected_output": "quote_summary.csv"
                }),
            },
            FlowNode {
                id: "write_report".into(),
                kind: FlowNodeKind::CraftAction,
                label: "WordCraft: Xuất báo cáo".into(),
                x: 960.0,
                y: 120.0,
                config: json!({
                    "server": "word",
                    "tool": "word__write_report",
                    "description": "Generate Markdown executive summary report referencing the spreadsheet.",
                    "expected_output": "quote_report.md"
                }),
            },
        ],
        edges: vec![
            FlowEdge {
                id: "e1".into(),
                source: "trigger_1".into(),
                target: "kb_1".into(),
                condition: None,
            },
            FlowEdge {
                id: "e2".into(),
                source: "kb_1".into(),
                target: "extract_pdf".into(),
                condition: None,
            },
            FlowEdge {
                id: "e3".into(),
                source: "extract_pdf".into(),
                target: "build_sheet".into(),
                condition: None,
            },
            FlowEdge {
                id: "e4".into(),
                source: "build_sheet".into(),
                target: "write_report".into(),
                condition: None,
            },
        ],
        tool_tiers,
        updated_at: None,
    }
}

pub fn default_mail_triage_graph() -> FlowGraph {
    let mut tool_tiers = BTreeMap::new();
    tool_tiers.insert("mail__read_inbox".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("mail__get_message".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("board__create_task".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("mail__save_draft".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("mail__send".into(), PermissionTier::ExternalSideEffect);

    FlowGraph {
        id: "mail-triage".to_string(),
        name: "Mail -> Giao việc".to_string(),
        description: "Tiếp nhận email từ MailCraft, tra cứu ma trận phân công và quy trình xử lý email, tạo thẻ giao việc và soạn bản nháp phản hồi chờ duyệt.".to_string(),
        tainted_input: true,
        nodes: vec![
            FlowNode {
                id: "trigger_mail".into(),
                kind: FlowNodeKind::Trigger,
                label: "MailCraft: Email mới".into(),
                x: 40.0,
                y: 120.0,
                config: json!({
                    "trigger_type": "mail",
                    "description": "Nhận email mới và đánh dấu tainted = true để chống Prompt Injection."
                }),
            },
            FlowNode {
                id: "kb_matrix".into(),
                kind: FlowNodeKind::Knowledge,
                label: "Tra cứu Ma trận phân công".into(),
                x: 270.0,
                y: 120.0,
                config: json!({
                    "query": "ma trận phân công quy trình xử lý email",
                    "tag": "SOP"
                }),
            },
            FlowNode {
                id: "triage".into(),
                kind: FlowNodeKind::LogicAi,
                label: "AI Triage: Ưu tiên & Deadline".into(),
                x: 500.0,
                y: 120.0,
                config: json!({
                    "mode": "classify",
                    "description": "Phân loại email, trích xuất hạn chót và đối chiếu ma trận phân công."
                }),
            },
            FlowNode {
                id: "create_task".into(),
                kind: FlowNodeKind::CraftAction,
                label: "Control Board: Tạo thẻ việc".into(),
                x: 730.0,
                y: 60.0,
                config: json!({
                    "server": "board",
                    "tool": "board__create_task",
                    "description": "Tạo thẻ giao việc đề xuất trên Control Board kèm người phụ trách."
                }),
            },
            FlowNode {
                id: "draft_reply".into(),
                kind: FlowNodeKind::CraftAction,
                label: "MailCraft: Lưu nháp phản hồi".into(),
                x: 730.0,
                y: 210.0,
                config: json!({
                    "server": "mail",
                    "tool": "mail__save_draft",
                    "description": "Soạn bản nháp thư phản hồi trong workspace (chưa gửi).",
                    "expected_output": "reply_draft.md"
                }),
            },
            FlowNode {
                id: "send_reply".into(),
                kind: FlowNodeKind::HumanGate,
                label: "Duyệt gửi Email (Tier 3)".into(),
                x: 980.0,
                y: 120.0,
                config: json!({
                    "gate_mode": "approval",
                    "server": "mail",
                    "tool": "mail__send",
                    "description": "Đề xuất gửi email phản hồi qua MailCraft (bắt buộc chờ quản lý phê duyệt)."
                }),
            },
        ],
        edges: vec![
            FlowEdge {
                id: "m1".into(),
                source: "trigger_mail".into(),
                target: "kb_matrix".into(),
                condition: None,
            },
            FlowEdge {
                id: "m2".into(),
                source: "kb_matrix".into(),
                target: "triage".into(),
                condition: None,
            },
            FlowEdge {
                id: "m3".into(),
                source: "triage".into(),
                target: "create_task".into(),
                condition: None,
            },
            FlowEdge {
                id: "m4".into(),
                source: "triage".into(),
                target: "draft_reply".into(),
                condition: None,
            },
            FlowEdge {
                id: "m5".into(),
                source: "create_task".into(),
                target: "send_reply".into(),
                condition: None,
            },
            FlowEdge {
                id: "m6".into(),
                source: "draft_reply".into(),
                target: "send_reply".into(),
                condition: None,
            },
        ],
        tool_tiers,
        updated_at: None,
    }
}

pub fn default_business_jira_triage_graph() -> FlowGraph {
    let mut tool_tiers = BTreeMap::new();
    tool_tiers.insert("jira__search_issues".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("jira__get_issue".into(), PermissionTier::ReadOnly);
    tool_tiers.insert(
        "jira__create_issue".into(),
        PermissionTier::ExternalSideEffect,
    );

    FlowGraph {
        id: "business-jira-triage".to_string(),
        name: "Business MCP: Tạo Ticket Jira".to_string(),
        description: "Tra cứu issue hiện có trên Business MCP (Jira/ERP) và đề xuất tạo ticket mới có Human Gate duyệt Tier 3.".to_string(),
        tainted_input: false,
        nodes: vec![
            FlowNode {
                id: "trig_jira".into(),
                kind: FlowNodeKind::Trigger,
                label: "Yêu cầu công việc mới".into(),
                x: 40.0,
                y: 120.0,
                config: json!({ "trigger_type": "manual" }),
            },
            FlowNode {
                id: "kb_jira".into(),
                kind: FlowNodeKind::Knowledge,
                label: "Tra cứu quy trình phân công".into(),
                x: 270.0,
                y: 120.0,
                config: json!({
                    "query": "ma trận phân công xử lý yêu cầu",
                    "tag": "SOP"
                }),
            },
            FlowNode {
                id: "jira_search".into(),
                kind: FlowNodeKind::BusinessMcpAction,
                label: "Jira: Kiểm tra ticket trùng".into(),
                x: 500.0,
                y: 120.0,
                config: json!({
                    "server": "jira",
                    "tool": "jira__search_issues",
                    "description": "Search existing Jira issues to avoid duplicate tickets."
                }),
            },
            FlowNode {
                id: "jira_create".into(),
                kind: FlowNodeKind::BusinessMcpAction,
                label: "Jira: Đề xuất tạo Ticket (Tier 3)".into(),
                x: 740.0,
                y: 120.0,
                config: json!({
                    "server": "jira",
                    "tool": "jira__create_issue",
                    "tier": "ExternalSideEffect",
                    "description": "Create a new Jira issue in project PROJ (requires Human Approval)."
                }),
            },
            FlowNode {
                id: "gate_jira".into(),
                kind: FlowNodeKind::HumanGate,
                label: "Duyệt tạo Ticket (Control Board)".into(),
                x: 980.0,
                y: 120.0,
                config: json!({
                    "gate_mode": "approval",
                    "server": "jira",
                    "tool": "jira__create_issue",
                    "description": "Quản lý kiểm tra thông tin ticket trước khi đẩy sang hệ thống Jira."
                }),
            },
        ],
        edges: vec![
            FlowEdge {
                id: "j1".into(),
                source: "trig_jira".into(),
                target: "kb_jira".into(),
                condition: None,
            },
            FlowEdge {
                id: "j2".into(),
                source: "kb_jira".into(),
                target: "jira_search".into(),
                condition: None,
            },
            FlowEdge {
                id: "j3".into(),
                source: "jira_search".into(),
                target: "jira_create".into(),
                condition: None,
            },
            FlowEdge {
                id: "j4".into(),
                source: "jira_create".into(),
                target: "gate_jira".into(),
                condition: None,
            },
        ],
        tool_tiers,
        updated_at: None,
    }
}

pub fn default_cad_qto_graph() -> FlowGraph {
    let mut tool_tiers = BTreeMap::new();
    tool_tiers.insert(
        "cad__check_drawing_standards".into(),
        PermissionTier::ReadOnly,
    );
    tool_tiers.insert("cad__extract_quantities".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("grid__write_sheet".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("cad__write_markup".into(), PermissionTier::DraftWrite);

    FlowGraph {
        id: "cad-qto".to_string(),
        name: "Kiểm tra bản vẽ -> Bóc tách khối lượng".to_string(),
        description: "Kiểm tra tiêu chuẩn bản vẽ CAD, bóc tách khối lượng vật tư sang bảng tính GridCraft và xuất biên bản review CADCraft.".to_string(),
        tainted_input: false,
        nodes: vec![
            FlowNode {
                id: "trig_cad".into(),
                kind: FlowNodeKind::Trigger,
                label: "Nhận bản vẽ CAD".into(),
                x: 40.0,
                y: 120.0,
                config: json!({
                    "trigger_type": "manual",
                    "extensions": ["txt", "dxf", "dwg"]
                }),
            },
            FlowNode {
                id: "kb_cad".into(),
                kind: FlowNodeKind::Knowledge,
                label: "Tra cứu Tiêu chuẩn & Đơn giá".into(),
                x: 260.0,
                y: 120.0,
                config: json!({
                    "query": "tiêu chuẩn bản vẽ kỹ thuật đơn giá vật tư",
                    "tag": "Technical Standard"
                }),
            },
            FlowNode {
                id: "cad_check".into(),
                kind: FlowNodeKind::CraftAction,
                label: "CADCraft: Kiểm tra tiêu chuẩn".into(),
                x: 480.0,
                y: 120.0,
                config: json!({
                    "server": "cad",
                    "tool": "cad__check_drawing_standards",
                    "description": "Kiểm tra khung tên, đơn vị mm, tỷ lệ, tên layer và ghi chú trên bản vẽ."
                }),
            },
            FlowNode {
                id: "cad_qto".into(),
                kind: FlowNodeKind::CraftAction,
                label: "CADCraft: Bóc tách khối lượng".into(),
                x: 700.0,
                y: 120.0,
                config: json!({
                    "server": "cad",
                    "tool": "cad__extract_quantities",
                    "description": "Thống kê số lượng block và tổng chiều dài tường A-WALL."
                }),
            },
            FlowNode {
                id: "cad_sheet".into(),
                kind: FlowNodeKind::CraftAction,
                label: "GridCraft: Bảng khối lượng dự toán".into(),
                x: 920.0,
                y: 120.0,
                config: json!({
                    "server": "grid",
                    "tool": "grid__write_sheet",
                    "description": "Lập bảng tính khối lượng và đơn giá vật tư.",
                    "expected_output": "khoi_luong_du_toan.csv"
                }),
            },
            FlowNode {
                id: "cad_markup".into(),
                kind: FlowNodeKind::CraftAction,
                label: "CADCraft: Xuất biên bản kiểm tra".into(),
                x: 1140.0,
                y: 120.0,
                config: json!({
                    "server": "cad",
                    "tool": "cad__write_markup",
                    "description": "Ghi biên bản các lỗi tiêu chuẩn bản vẽ ra file Markdown.",
                    "expected_output": "ban_ve_review.md"
                }),
            },
        ],
        edges: vec![
            FlowEdge { id: "c1".into(), source: "trig_cad".into(), target: "kb_cad".into(), condition: None },
            FlowEdge { id: "c2".into(), source: "kb_cad".into(), target: "cad_check".into(), condition: None },
            FlowEdge { id: "c3".into(), source: "cad_check".into(), target: "cad_qto".into(), condition: None },
            FlowEdge { id: "c4".into(), source: "cad_qto".into(), target: "cad_sheet".into(), condition: None },
            FlowEdge { id: "c5".into(), source: "cad_sheet".into(), target: "cad_markup".into(), condition: None },
        ],
        tool_tiers,
        updated_at: None,
    }
}

pub fn default_media_brief_graph() -> FlowGraph {
    let mut tool_tiers = BTreeMap::new();
    tool_tiers.insert("vector__create_banner".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("photo__resize_image".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("film__add_subtitles".into(), PermissionTier::DraftWrite);
    tool_tiers.insert(
        "film__generate_storyboard".into(),
        PermissionTier::DraftWrite,
    );
    tool_tiers.insert("deck__create_deck".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("mail__send".into(), PermissionTier::ExternalSideEffect);

    FlowGraph {
        id: "media-brief-review".to_string(),
        name: "Nhận brief -> Xử lý tài nguyên -> Trình duyệt".to_string(),
        description: "Nhận brief chiến dịch, tạo banner SVG đa kích thước, phụ đề SRT, storyboard, deck trình bày và trình duyệt gửi khách hàng.".to_string(),
        tainted_input: false,
        nodes: vec![
            FlowNode {
                id: "trig_media".into(),
                kind: FlowNodeKind::Trigger,
                label: "Nhận brief thiết kế".into(),
                x: 40.0,
                y: 120.0,
                config: json!({
                    "trigger_type": "manual",
                    "extensions": ["md", "txt"]
                }),
            },
            FlowNode {
                id: "kb_media".into(),
                kind: FlowNodeKind::Knowledge,
                label: "Tra cứu Brand Guideline & Quy trình".into(),
                x: 240.0,
                y: 120.0,
                config: json!({
                    "query": "brand guideline quy trình duyệt thiết kế phụ đề video",
                    "tag": "Policy"
                }),
            },
            FlowNode {
                id: "vec_banner".into(),
                kind: FlowNodeKind::CraftAction,
                label: "VectorCraft: Tạo Banner 1080x1080".into(),
                x: 440.0,
                y: 120.0,
                config: json!({
                    "server": "vector",
                    "tool": "vector__create_banner",
                    "description": "Tạo banner SVG chuẩn màu thương hiệu.",
                    "expected_output": "banner_1080x1080.svg"
                }),
            },
            FlowNode {
                id: "photo_resize".into(),
                kind: FlowNodeKind::CraftAction,
                label: "PhotoCraft: Resize đa định dạng".into(),
                x: 640.0,
                y: 120.0,
                config: json!({
                    "server": "photo",
                    "tool": "photo__resize_image",
                    "description": "Xuất các phiên bản 1200x628 và 1080x1920 giữ nguyên viewBox."
                }),
            },
            FlowNode {
                id: "film_srt".into(),
                kind: FlowNodeKind::CraftAction,
                label: "FilmCraft: Tạo phụ đề SRT".into(),
                x: 840.0,
                y: 60.0,
                config: json!({
                    "server": "film",
                    "tool": "film__add_subtitles",
                    "description": "Tạo file phụ đề video teaser 15s chuẩn <= 42 ký tự/dòng.",
                    "expected_output": "teaser_15s.srt"
                }),
            },
            FlowNode {
                id: "film_story".into(),
                kind: FlowNodeKind::CraftAction,
                label: "FilmCraft: Tạo Storyboard".into(),
                x: 840.0,
                y: 200.0,
                config: json!({
                    "server": "film",
                    "tool": "film__generate_storyboard",
                    "description": "Lập bảng phân cảnh storyboard chi tiết.",
                    "expected_output": "storyboard.md"
                }),
            },
            FlowNode {
                id: "deck_review".into(),
                kind: FlowNodeKind::CraftAction,
                label: "DeckCraft: Tạo Deck trình duyệt".into(),
                x: 1040.0,
                y: 120.0,
                config: json!({
                    "server": "deck",
                    "tool": "deck__create_deck",
                    "description": "Tổng hợp tài nguyên thành slide thuyết trình.",
                    "expected_output": "review_deck.md"
                }),
            },
            FlowNode {
                id: "gate_media".into(),
                kind: FlowNodeKind::HumanGate,
                label: "Duyệt gửi khách hàng (Tier 3)".into(),
                x: 1240.0,
                y: 120.0,
                config: json!({
                    "gate_mode": "approval",
                    "server": "mail",
                    "tool": "mail__send",
                    "description": "Gửi bộ tài nguyên chiến dịch cho khách hàng (chờ duyệt Tier 3)."
                }),
            },
        ],
        edges: vec![
            FlowEdge { id: "d1".into(), source: "trig_media".into(), target: "kb_media".into(), condition: None },
            FlowEdge { id: "d2".into(), source: "kb_media".into(), target: "vec_banner".into(), condition: None },
            FlowEdge { id: "d3".into(), source: "vec_banner".into(), target: "photo_resize".into(), condition: None },
            FlowEdge { id: "d4".into(), source: "photo_resize".into(), target: "film_srt".into(), condition: None },
            FlowEdge { id: "d5".into(), source: "photo_resize".into(), target: "film_story".into(), condition: None },
            FlowEdge { id: "d6".into(), source: "film_srt".into(), target: "deck_review".into(), condition: None },
            FlowEdge { id: "d7".into(), source: "film_story".into(), target: "deck_review".into(), condition: None },
            FlowEdge { id: "d8".into(), source: "deck_review".into(), target: "gate_media".into(), condition: None },
        ],
        tool_tiers,
        updated_at: None,
    }
}

/// Converts a completed Copilot Chat job and its tool steps into an editable FlowGraph template.
pub fn flow_graph_from_job(job: &Job, steps: &[Step], name: Option<&str>) -> FlowGraph {
    let short_id = &Uuid::new_v4().simple().to_string()[..8];
    let flow_id = format!("chat-flow-{short_id}");
    let flow_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Flow từ Chat: {}", job.title));

    let mut nodes = vec![FlowNode {
        id: "start".into(),
        kind: FlowNodeKind::Trigger,
        label: "Khởi chạy thủ công".into(),
        x: 40.0,
        y: 120.0,
        config: json!({
            "trigger_type": "manual",
            "description": job.title,
        }),
    }];
    let mut edges = Vec::new();
    let mut prev_id = "start".to_string();
    let mut x = 280.0;

    let mut tool_steps: Vec<&Step> = steps
        .iter()
        .filter(|s| s.tool_name.is_some() && s.status != "sandbox_denied")
        .collect();
    if tool_steps.is_empty() {
        let node_id = "ai_step_1".to_string();
        nodes.push(FlowNode {
            id: node_id.clone(),
            kind: FlowNodeKind::LogicAi,
            label: "Xử lý yêu cầu bằng AI".into(),
            x,
            y: 120.0,
            config: json!({
                "mode": "summarize",
                "description": job.title,
            }),
        });
        edges.push(FlowEdge {
            id: "e_start_1".into(),
            source: prev_id,
            target: node_id,
            condition: None,
        });
    } else {
        for (idx, st) in tool_steps.drain(..).enumerate() {
            let tool = st.tool_name.clone().unwrap_or_default();
            let server = tool
                .split_once("__")
                .map(|(s, _)| s.to_string())
                .unwrap_or_else(|| "word".to_string());
            let is_craft = matches!(
                server.as_str(),
                "pdf"
                    | "grid"
                    | "word"
                    | "mail"
                    | "deck"
                    | "note"
                    | "cad"
                    | "solid"
                    | "photo"
                    | "vector"
                    | "fig"
                    | "film"
                    | "board"
            );
            let node_id = format!("step_{}", idx + 1);
            nodes.push(FlowNode {
                id: node_id.clone(),
                kind: if is_craft {
                    FlowNodeKind::CraftAction
                } else {
                    FlowNodeKind::BusinessMcpAction
                },
                label: format!("{server}: {tool}"),
                x,
                y: 120.0,
                config: json!({
                    "server": server,
                    "tool": tool,
                    "description": format!("Execute `{tool}`"),
                }),
            });
            edges.push(FlowEdge {
                id: format!("e_{}", idx + 1),
                source: prev_id,
                target: node_id.clone(),
                condition: None,
            });
            prev_id = node_id;
            x += 240.0;
        }
    }

    FlowGraph {
        id: flow_id,
        name: flow_name,
        description: format!("Tự động tạo từ phiên Copilot Chat ({})", job.id),
        tainted_input: job.tainted,
        nodes,
        edges,
        tool_tiers: BTreeMap::new(),
        updated_at: Some(Utc::now()),
    }
}
