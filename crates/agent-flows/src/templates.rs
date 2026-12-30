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
        default_arch_qto_graph(),
        default_media_brief_graph(),
        default_video_vfx_pipeline_graph(),
        default_meeting_notes_actions_graph(),
        default_doc_to_deck_graph(),
    ]
}

pub fn default_pdf_grid_word_graph() -> FlowGraph {
    let mut tool_tiers = BTreeMap::new();
    tool_tiers.insert("pdf__doc_open".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("pdf__doc_info".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("pdf__text_extract".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("pdf__text_find".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("pdf__page_render".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("pdf__tool_search".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("pdf__tool_call".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("pdf__doc_close".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("grid__new_workbook".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("grid__write_range".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("grid__set_cell".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("grid__format_range".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("grid__read_range".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("grid__evaluate_formula".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("grid__save_workbook".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("word__new_document".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("word__type_text".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("word__insert_table".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("word__list_commands".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("word__execute".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("word__inspect_document".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("word__render_page".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("word__save_document".into(), PermissionTier::DraftWrite);
    // Mock-craft-mcp compatibility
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
                    "tool": "pdf__text_extract",
                    "description": "Open PDF via `pdf__doc_open`, extract line items (item, qty, price) with `pdf__text_extract` / `pdf__text_find` (or `pdf__tool_search` + `pdf__tool_call` for OCR, or `pdf__extract_tables` on mock), then `pdf__doc_close`."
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
                    "tool": "grid__write_range",
                    "description": "Create calculated spreadsheet via GridCraft (`grid__new_workbook` -> `grid__write_range` with `=` formulas -> `grid__format_range` -> `grid__save_workbook`, or `grid__write_sheet` on mock).",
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
                    "tool": "word__save_document",
                    "description": "Generate executive summary report via WordCraft (`word__new_document` -> `word__type_text` / `word__insert_table` / `word__execute` -> `word__inspect_document` -> `word__save_document`, or `word__write_report` on mock).",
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
    // Live MailCraft 0.19.0 MCP tool names
    tool_tiers.insert("mail__status".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("mail__list_messages".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("mail__read_message".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("mail__list_contacts".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("mail__open_mailbox".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("mail__inspect_mailbox".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("mail__list_folders".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("board__create_task".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("mail__save_mailbox".into(), PermissionTier::DraftWrite);
    tool_tiers.insert(
        "mail__send_message".into(),
        PermissionTier::ExternalSideEffect,
    );
    // Legacy / mock-craft-mcp compatibility aliases
    tool_tiers.insert("mail__read_inbox".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("mail__get_message".into(), PermissionTier::ReadOnly);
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
                    "tool": "mail__save_mailbox",
                    "description": "Soạn bản nháp thư phản hồi trong workspace qua `mail__save_mailbox` / `file__write_text` (hoặc `mail__save_draft` trên mock — chưa gửi).",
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
                    "tool": "mail__send_message",
                    "description": "Đề xuất gửi email phản hồi qua MailCraft `mail__send_message` (hoặc `mail__send` trên mock; bắt buộc chờ quản lý phê duyệt)."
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
    // CADCraft 0.22.1
    tool_tiers.insert("cad__open".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("cad__new_drawing".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("cad__agent_folders".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("cad__inspect_drawing".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("cad__query_entities".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("cad__find_text".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("cad__list_commands".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("cad__command_line".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("cad__execute".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("cad__render".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("cad__save".into(), PermissionTier::DraftWrite);
    // PdfCraft 0.23.1-vector.1 (PDF vector/scan triage)
    tool_tiers.insert("pdf__doc_open".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("pdf__doc_info".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("pdf__text_extract".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("pdf__page_render".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("pdf__tool_search".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("pdf__tool_call".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("pdf__doc_close".into(), PermissionTier::DraftWrite);
    // GridCraft
    tool_tiers.insert("grid__new_workbook".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("grid__write_range".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("grid__set_cell".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("grid__format_range".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("grid__read_range".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("grid__evaluate_formula".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("grid__save_workbook".into(), PermissionTier::DraftWrite);
    // WordCraft
    tool_tiers.insert("word__new_document".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("word__open_document".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("word__batch".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("word__save_document".into(), PermissionTier::DraftWrite);
    // Deterministic builders & QA
    tool_tiers.insert("doc__dxf_qto".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("doc__spec_to_xlsx".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("doc__markdown_to_docx".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("doc__extract_text".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("doc__xlsx_audit".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("doc__ooxml_validate".into(), PermissionTier::ReadOnly);
    // Mock-craft-mcp compatibility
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
        description: "Phân loại bản vẽ CAD/PDF (vector hoặc scan), kiểm tra tiêu chuẩn trên CADCraft 0.22.1, bóc tách khối lượng xác định qua `doc__dxf_qto`, lập bảng tính dự toán (.xlsx/.csv) và xuất biên bản review (.md/.docx).".to_string(),
        tainted_input: false,
        nodes: vec![
            FlowNode {
                id: "trig_cad".into(),
                kind: FlowNodeKind::Trigger,
                label: "Nhận bản vẽ CAD/PDF".into(),
                x: 40.0,
                y: 120.0,
                config: json!({
                    "trigger_type": "manual",
                    "extensions": ["txt", "dxf", "dwg", "pdf"]
                }),
            },
            FlowNode {
                id: "kb_cad".into(),
                kind: FlowNodeKind::Knowledge,
                label: "Tra cứu Tiêu chuẩn & Đơn giá".into(),
                x: 240.0,
                y: 120.0,
                config: json!({
                    "query": "tiêu chuẩn bản vẽ kỹ thuật đơn giá vật tư",
                    "tag": "Technical Standard"
                }),
            },
            FlowNode {
                id: "pdf_triage".into(),
                kind: FlowNodeKind::CraftAction,
                label: "PdfCraft: Phân loại PDF vector/scan".into(),
                x: 440.0,
                y: 120.0,
                config: json!({
                    "server": "pdf",
                    "tool": "pdf__tool_call",
                    "description": "Nếu đầu vào là `.pdf`, mở bằng `pdf__doc_open` -> `pdf__tool_search` + `pdf__tool_call` gọi `doc_extract_vectors {summary_only:true}`. Vector (`polylines>0`): xuất `doc_export_dxf` + hiệu chuẩn tỷ lệ 2 điểm. Scan tiếng Việt (`polylines==0`, `skipped_images>0`): `pdf__page_render` + Vision LLM + HITL (KHÔNG dùng `ocrs` EN-only cho BOQ)."
                }),
            },
            FlowNode {
                id: "cad_check".into(),
                kind: FlowNodeKind::CraftAction,
                label: "CADCraft: Kiểm tra tiêu chuẩn".into(),
                x: 640.0,
                y: 120.0,
                config: json!({
                    "server": "cad",
                    "tool": "cad__inspect_drawing",
                    "description": "Mở bản vẽ `.dxf`/`.dwg` bằng `cad__open` (dùng `cad__agent_folders` nếu cần), kiểm tra `getvar INSUNITS` (cảnh báo nếu `0`), rà soát tiêu chuẩn qua `cad__inspect_drawing {entities:false}`, `cad__find_text` (`limit<=50`), và `cad__query_entities` (lọc `layer`/`type`/`limit<=50`)."
                }),
            },
            FlowNode {
                id: "cad_qto".into(),
                kind: FlowNodeKind::CraftAction,
                label: "QTO xác định: doc__dxf_qto".into(),
                x: 840.0,
                y: 120.0,
                config: json!({
                    "server": "cad",
                    "tool": "doc__dxf_qto",
                    "description": "Bóc tách khối lượng xác định bằng `doc__dxf_qto` (`space:\"model\"`): chiều dài line/arc/bulge polyline, diện tích chỉ polyline đóng (`closed==true`), block tách `top_level` vs `nested`. Đối chiếu chéo `countlist {space:\"model\", nested:false}`."
                }),
            },
            FlowNode {
                id: "cad_sheet".into(),
                kind: FlowNodeKind::CraftAction,
                label: "GridCraft / XLSX: Bảng khối lượng dự toán".into(),
                x: 1040.0,
                y: 120.0,
                config: json!({
                    "server": "grid",
                    "tool": "doc__spec_to_xlsx",
                    "description": "Ưu tiên `doc__spec_to_xlsx` dựng 3 sheet (`Input`, `Detail`, `Summary`) có công thức `=` và `GRAND_TOTAL` tại `<workspace>/khoi_luong_du_toan.xlsx` (kiểm toán `doc__xlsx_audit` + `doc__ooxml_validate`). Đồng thời xuất `<workspace>/khoi_luong_du_toan.csv` qua GridCraft (`grid__new_workbook` -> `grid__write_range` không truyền `sheet` / `grid__set_cell {cell, input}` -> `grid__save_workbook`; mock: `grid__write_sheet`).",
                    "expected_output": "khoi_luong_du_toan.csv"
                }),
            },
            FlowNode {
                id: "cad_markup".into(),
                kind: FlowNodeKind::CraftAction,
                label: "CADCraft: Render đối chiếu & review".into(),
                x: 1240.0,
                y: 120.0,
                config: json!({
                    "server": "cad",
                    "tool": "cad__render",
                    "description": "Kết xuất đối chiếu bằng `cad__render {background:\"white\", plot_style:\"monochrome.ctb\", width:1600}` (và `cad__save` nếu cần) rồi xuất biên bản `ban_ve_review.md` khớp 100% bảng tính.",
                    "expected_output": "ban_ve_review.md"
                }),
            },
            FlowNode {
                id: "word_report".into(),
                kind: FlowNodeKind::CraftAction,
                label: "WordCraft: Thuyết minh DOCX (tùy chọn)".into(),
                x: 1440.0,
                y: 120.0,
                config: json!({
                    "server": "word",
                    "tool": "doc__markdown_to_docx",
                    "description": "Khi yêu cầu thuyết minh `.docx`, xuất qua `doc__markdown_to_docx` (hoặc `word__open_document` -> `word__batch` -> `word__save_document`) và kiểm chứng `doc__ooxml_validate`."
                }),
            },
        ],
        edges: vec![
            FlowEdge { id: "c1".into(), source: "trig_cad".into(), target: "kb_cad".into(), condition: None },
            FlowEdge { id: "c2".into(), source: "kb_cad".into(), target: "pdf_triage".into(), condition: None },
            FlowEdge { id: "c3".into(), source: "pdf_triage".into(), target: "cad_check".into(), condition: None },
            FlowEdge { id: "c4".into(), source: "cad_check".into(), target: "cad_qto".into(), condition: None },
            FlowEdge { id: "c5".into(), source: "cad_qto".into(), target: "cad_sheet".into(), condition: None },
            FlowEdge { id: "c6".into(), source: "cad_sheet".into(), target: "cad_markup".into(), condition: None },
            FlowEdge { id: "c7".into(), source: "cad_markup".into(), target: "word_report".into(), condition: None },
        ],
        tool_tiers,
        updated_at: None,
    }
}

pub fn default_media_brief_graph() -> FlowGraph {
    let mut tool_tiers = BTreeMap::new();
    tool_tiers.insert("vector__read_svg".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("vector__check_brand_palette".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("vector__create_banner".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("photo__get_image_info".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("photo__check_brand_colors".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("photo__resize_image".into(), PermissionTier::DraftWrite);
    // Real FilmCraft MCP tools (v0.21.1 verified)
    tool_tiers.insert("film__project_inspect".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("film__sequence_inspect".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("film__doc_inspect".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("film__render_frame".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("film__render_preview".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("film__command_list".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("film__media_import".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("film__command_run".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("film__command_batch".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("file__inspect".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("file__read_chunk".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("file__write_text".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("deck__new_presentation".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("deck__add_slide".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("deck__add_text_box".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("deck__insert_picture".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("deck__inspect_slide".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("deck__render_slide".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("deck__save_presentation".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("deck__export".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("mail__save_draft".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("mail__send".into(), PermissionTier::ExternalSideEffect);
    // Mock-craft-mcp compatibility
    tool_tiers.insert("film__add_subtitles".into(), PermissionTier::DraftWrite);
    tool_tiers.insert(
        "film__generate_storyboard".into(),
        PermissionTier::DraftWrite,
    );
    tool_tiers.insert("deck__create_deck".into(), PermissionTier::DraftWrite);

    FlowGraph {
        id: "media-brief-review".to_string(),
        name: "Nhận brief -> Xử lý tài nguyên -> Trình duyệt".to_string(),
        description: "Nhận brief chiến dịch, tạo banner SVG đa kích thước, phụ đề SRT, storyboard, deck trình bày và trình duyệt gửi khách hàng.".to_string(),
        tainted_input: true,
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
                    "tool": "film__command_run",
                    "description": "Tạo file phụ đề video teaser 15s chuẩn <= 42 ký tự/dòng qua `film__command_run` (`captions.newTrack` / `captions.add` / `captions.export`) hoặc `file__write_text` (legacy mock: `film__add_subtitles`).",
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
                    "tool": "film__project_inspect",
                    "description": "Lập bảng phân cảnh storyboard chi tiết khớp `teaser_15s.srt` qua `film__project_inspect` / `film__command_run` / `file__write_text` (legacy mock: `film__generate_storyboard`).",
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
                    "tool": "deck__save_presentation",
                    "description": "Tổng hợp tài nguyên thành slide thuyết trình via `deck__new_presentation` -> `deck__add_slide` -> `deck__insert_picture` / `deck__add_text_box` -> `deck__render_slide` -> `deck__save_presentation` / `deck__export` (hoặc `deck__create_deck` nếu dùng mock).",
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

pub fn default_video_vfx_pipeline_graph() -> FlowGraph {
    let mut tool_tiers = BTreeMap::new();
    // EffectCraft (v0.27.0 verified)
    tool_tiers.insert("effect__doc_inspect".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("effect__get_comp".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("effect__describe_command".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("effect__list_effects".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("effect__render_frame".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("effect__render_preview".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("effect__open_project".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("effect__save_project".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("effect__execute_command".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("effect__command_run".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("effect__batch".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("effect__add_keyframe".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("effect__add_effect".into(), PermissionTier::DraftWrite);
    // FilmCraft (v0.21.1 verified)
    tool_tiers.insert("film__project_inspect".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("film__sequence_inspect".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("film__command_list".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("film__render_frame".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("film__render_preview".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("film__media_import".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("film__command_run".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("film__command_batch".into(), PermissionTier::DraftWrite);
    // Local file verification
    tool_tiers.insert("file__inspect".into(), PermissionTier::ReadOnly);

    FlowGraph {
        id: "video-vfx-pipeline".to_string(),
        name: "Video VFX Pipeline: EffectCraft -> FilmCraft".to_string(),
        description: "Tạo overlay chuyển động/VFX trong suốt bằng EffectCraft (ProRes 4444 RGBA hoặc PNG Sequence RGBA), ghép lên track V2+ trong FilmCraft cùng footage gốc, chỉnh màu Lumetri/âm thanh/phụ đề SRT và xuất MP4 H.264.".to_string(),
        tainted_input: false,
        nodes: vec![
            FlowNode {
                id: "trig_vfx".into(),
                kind: FlowNodeKind::Trigger,
                label: "Nhận footage & brief VFX".into(),
                x: 40.0,
                y: 120.0,
                config: json!({
                    "trigger_type": "manual",
                    "extensions": ["mp4", "mov", "fcproj", "ecproj", "md"]
                }),
            },
            FlowNode {
                id: "effect_overlay".into(),
                kind: FlowNodeKind::CraftAction,
                label: "EffectCraft: Dựng VFX/Title RGBA".into(),
                x: 280.0,
                y: 120.0,
                config: json!({
                    "server": "effect",
                    "tool": "effect__batch",
                    "description": "Tạo comp không nền solid (`comp.new` -> `layer.newText` / `layer.newShape` -> `effect__add_keyframe` với `timeBase: \"comp\"` -> `effect__add_effect` vd `ec.stylize.glow`), kiểm tra bằng `effect__render_frame {transparent:true}` và lưu `.ecproj` (hoặc CLI `effectcraft-cli render --format prores --prores 4444 --channels rgba --out overlay.mov`; nếu xuất PNG sequence phải lọc `*.png` để né `.effectcraft-cleanup-*`).",
                    "expected_output": "overlay.mov"
                }),
            },
            FlowNode {
                id: "film_assemble".into(),
                kind: FlowNodeKind::CraftAction,
                label: "FilmCraft: Ghép timeline & hậu kỳ".into(),
                x: 540.0,
                y: 120.0,
                config: json!({
                    "server": "film",
                    "tool": "film__command_batch",
                    "description": "Import footage + `overlay.mov` qua `film__media_import`, dựng timeline (`timeline.place`, `timeline.razor`, `sequence.applyVideoTransition`), chỉnh màu `lumetri`, ducking `essentialSound.generateDucking`, tạo phụ đề `captions.newTrack` / `captions.add` / `captions.export` (ticks = `254016000000`/s).",
                    "expected_output": "project.fcproj"
                }),
            },
            FlowNode {
                id: "film_export".into(),
                kind: FlowNodeKind::CraftAction,
                label: "FilmCraft: Kiểm chứng & xuất MP4".into(),
                x: 800.0,
                y: 120.0,
                config: json!({
                    "server": "film",
                    "tool": "film__command_run",
                    "description": "Kiểm tra frame bằng `film__render_frame`, sau đó xuất H.264 MP4 qua `film__command_run` (`file.exportMedia`) hoặc CLI `filmcraft-cli export final.mp4 --format h264` (trên Windows hiện `hevc`/`av1` unavailable). Xác nhận file đích bằng `file__inspect`.",
                    "expected_output": "final.mp4"
                }),
            },
        ],
        edges: vec![
            FlowEdge { id: "v1".into(), source: "trig_vfx".into(), target: "effect_overlay".into(), condition: None },
            FlowEdge { id: "v2".into(), source: "effect_overlay".into(), target: "film_assemble".into(), condition: None },
            FlowEdge { id: "v3".into(), source: "film_assemble".into(), target: "film_export".into(), condition: None },
        ],
        tool_tiers,
        updated_at: None,
    }
}

pub fn default_meeting_notes_actions_graph() -> FlowGraph {
    let mut tool_tiers = BTreeMap::new();
    // Live NoteCraft 0.0.44 MCP tool names
    tool_tiers.insert("note__tree".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("note__search".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("note__read_page".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("note__write_page".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("note__new_notebook".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("note__new_node".into(), PermissionTier::DraftWrite);
    // Legacy / mock-craft-mcp compatibility aliases
    tool_tiers.insert("note__list_notes".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("note__read_note".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("note__write_note".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("board__create_task".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("word__new_document".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("word__type_text".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("word__insert_table".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("word__save_document".into(), PermissionTier::DraftWrite);

    FlowGraph {
        id: "meeting-notes-actions".to_string(),
        name: "Biên bản họp -> Action Items".to_string(),
        description: "Tổng hợp ghi chú cuộc họp vào NoteCraft, tạo đầu việc trên Control Board và xuất biên bản Word (.docx/.md).".to_string(),
        tainted_input: false,
        nodes: vec![
            FlowNode {
                id: "trig_meet".into(),
                kind: FlowNodeKind::Trigger,
                label: "Nhận ghi chú cuộc họp".into(),
                x: 40.0,
                y: 120.0,
                config: json!({
                    "trigger_type": "manual",
                    "extensions": ["txt", "md", "docx"]
                }),
            },
            FlowNode {
                id: "note_save".into(),
                kind: FlowNodeKind::CraftAction,
                label: "NoteCraft: Lưu ghi chú họp".into(),
                x: 280.0,
                y: 120.0,
                config: json!({
                    "server": "note",
                    "tool": "note__write_page",
                    "description": "Chuẩn hóa bối cảnh, quyết định chính và action items bằng `note__write_page` / `file__write_text` (hoặc `note__write_note` trên mock).",
                    "expected_output": "meeting_notes.md"
                }),
            },
            FlowNode {
                id: "board_actions".into(),
                kind: FlowNodeKind::CraftAction,
                label: "Control Board: Tạo Action Items".into(),
                x: 520.0,
                y: 120.0,
                config: json!({
                    "server": "board",
                    "tool": "board__create_task",
                    "description": "Tạo thẻ công việc trên Control Board cho từng action item có người phụ trách và hạn xử lý."
                }),
            },
            FlowNode {
                id: "word_minutes".into(),
                kind: FlowNodeKind::CraftAction,
                label: "WordCraft: Xuất biên bản họp".into(),
                x: 760.0,
                y: 120.0,
                config: json!({
                    "server": "word",
                    "tool": "word__save_document",
                    "description": "Xuất biên bản cuộc họp chuẩn doanh nghiệp vào workspace.",
                    "expected_output": "bien_ban_hop.docx"
                }),
            },
        ],
        edges: vec![
            FlowEdge { id: "mn1".into(), source: "trig_meet".into(), target: "note_save".into(), condition: None },
            FlowEdge { id: "mn2".into(), source: "note_save".into(), target: "board_actions".into(), condition: None },
            FlowEdge { id: "mn3".into(), source: "board_actions".into(), target: "word_minutes".into(), condition: None },
        ],
        tool_tiers,
        updated_at: None,
    }
}

pub fn default_doc_to_deck_graph() -> FlowGraph {
    let mut tool_tiers = BTreeMap::new();
    tool_tiers.insert("pdf__doc_open".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("pdf__text_extract".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("pdf__doc_close".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("deck__new_presentation".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("deck__add_slide".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("deck__add_text_box".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("deck__inspect_slide".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("deck__render_slide".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("deck__save_presentation".into(), PermissionTier::DraftWrite);

    FlowGraph {
        id: "doc-to-deck".to_string(),
        name: "Tài liệu -> Slide thuyết trình".to_string(),
        description: "Trích xuất ý chính từ tài liệu nguồn (PDF/Word/Markdown) và tạo bộ slide thuyết trình chuẩn DeckCraft.".to_string(),
        tainted_input: false,
        nodes: vec![
            FlowNode {
                id: "trig_deck".into(),
                kind: FlowNodeKind::Trigger,
                label: "Nhận tài liệu nguồn".into(),
                x: 40.0,
                y: 120.0,
                config: json!({
                    "trigger_type": "manual",
                    "extensions": ["pdf", "docx", "md", "txt"]
                }),
            },
            FlowNode {
                id: "extract_doc".into(),
                kind: FlowNodeKind::CraftAction,
                label: "PdfCraft: Đọc tài liệu".into(),
                x: 280.0,
                y: 120.0,
                config: json!({
                    "server": "pdf",
                    "tool": "pdf__text_extract",
                    "description": "Đọc và trích xuất nội dung trọng tâm từ tài liệu PDF/văn bản nguồn."
                }),
            },
            FlowNode {
                id: "build_deck".into(),
                kind: FlowNodeKind::CraftAction,
                label: "DeckCraft: Tạo bộ Slide".into(),
                x: 540.0,
                y: 120.0,
                config: json!({
                    "server": "deck",
                    "tool": "deck__save_presentation",
                    "description": "Dựng slide mở đầu, các slide nội dung action-title và slide đề xuất, kiểm tra trực quan rồi lưu .pptx.",
                    "expected_output": "presentation.pptx"
                }),
            },
        ],
        edges: vec![
            FlowEdge { id: "dd1".into(), source: "trig_deck".into(), target: "extract_doc".into(), condition: None },
            FlowEdge { id: "dd2".into(), source: "extract_doc".into(), target: "build_deck".into(), condition: None },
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
                    | "effect"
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

pub fn default_arch_qto_graph() -> FlowGraph {
    let mut tool_tiers = BTreeMap::new();
    // Clarification (Phase 3)
    tool_tiers.insert("ask_user_clarification".into(), PermissionTier::ReadOnly);
    // CADCraft 0.22.1
    tool_tiers.insert("cad__open".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("cad__agent_folders".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("cad__inspect_drawing".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("cad__query_entities".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("cad__find_text".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("cad__list_commands".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("cad__execute".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("cad__render".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("cad__save".into(), PermissionTier::DraftWrite);
    // PdfCraft 0.23.1-vector.1 (PDF vector/scan triage)
    tool_tiers.insert("pdf__doc_open".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("pdf__doc_info".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("pdf__text_extract".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("pdf__page_render".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("pdf__tool_search".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("pdf__tool_call".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("pdf__doc_close".into(), PermissionTier::DraftWrite);
    // GridCraft
    tool_tiers.insert("grid__new_workbook".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("grid__write_range".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("grid__set_cell".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("grid__format_range".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("grid__read_range".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("grid__evaluate_formula".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("grid__save_workbook".into(), PermissionTier::DraftWrite);
    // WordCraft
    tool_tiers.insert("word__new_document".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("word__open_document".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("word__batch".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("word__save_document".into(), PermissionTier::DraftWrite);
    // Deterministic builders & verification tools
    tool_tiers.insert("doc__dxf_qto".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("doc__spec_to_xlsx".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("doc__markdown_to_docx".into(), PermissionTier::DraftWrite);
    tool_tiers.insert("doc__extract_text".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("doc__xlsx_audit".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("doc__ooxml_validate".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("file__inspect".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("file__list_dir".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("file__read_chunk".into(), PermissionTier::ReadOnly);
    tool_tiers.insert("file__write_text".into(), PermissionTier::DraftWrite);

    FlowGraph {
        id: "arch-qto".to_string(),
        name: "Đọc hiểu bản vẽ kiến trúc -> Bóc tách khối lượng (cửa, tường, trần, sàn)".to_string(),
        description: "Phân loại bản vẽ kiến trúc `.dxf`/`.dwg`/`.pdf` (vector hoặc scan), làm rõ tham số còn thiếu (`wall_height_mm`, tỷ lệ PDF) qua `ask_user_clarification`, bóc tách xác định bằng `doc__dxf_qto` (`arch_qto` summary: số cửa đi/cửa sổ từ block + nhận diện heuristic cung mở cửa, diện tích tường ròng đã trừ ô mở, diện tích trần/sàn theo phòng và phân tầng), đối chiếu trên CADCraft và xuất bảng tổng hợp `.xlsx`/`.csv`/`.md`/`.docx`.".to_string(),
        tainted_input: false,
        nodes: vec![
            FlowNode {
                id: "inspect_input".into(),
                kind: FlowNodeKind::CraftAction,
                label: "Kiểm tra đầu vào CAD/PDF & làm rõ".into(),
                x: 80.0,
                y: 120.0,
                config: json!({
                    "server": "cad",
                    "tool": "cad__open",
                    "description": "Xác định tệp đầu vào (`.dxf`/`.dwg`/`.pdf`) bằng `file__list_dir`/`file__inspect` (tối đa 1 lần). Nếu là `.pdf`: mở bằng `pdf__doc_open`, gọi `pdf__tool_search` + `pdf__tool_call` chạy `doc_extract_vectors {summary_only:true}`; nếu PDF vector (`polylines > 0`) thì xuất `doc_export_dxf {preserve_layers:true, include_text:true}` và kiểm tra/hiệu chuẩn tỷ lệ 2 điểm; nếu PDF scan tiếng Việt (`polylines == 0`, `skipped_images > 0`) thì kết xuất `pdf__page_render` + Vision LLM + HITL (KHÔNG dùng `ocrs` EN-only để tính BOQ). Nếu là `.dxf`/`.dwg`, mở bằng `cad__open {path}` (dùng `cad__agent_folders` nếu cần), kiểm tra `getvar INSUNITS` (cảnh báo nếu `0`). Nếu thiếu `wall_height_mm` hoặc tỷ lệ PDF/đơn vị bản vẽ chưa rõ (`INSUNITS=0`), gọi `ask_user_clarification` (kèm mặc định hợp lý `wall_height_mm=3300`)."
                }),
            },
            FlowNode {
                id: "arch_qto".into(),
                kind: FlowNodeKind::CraftAction,
                label: "Bóc tách kiến trúc: doc__dxf_qto".into(),
                x: 340.0,
                y: 120.0,
                config: json!({
                    "server": "cad",
                    "tool": "doc__dxf_qto",
                    "description": "Chạy bóc tách xác định bằng `doc__dxf_qto` (`space:\"model\"`, truyền `wall_height_mm` đã xác nhận, mặc định `3300` nếu người dùng chọn mặc định). Đọc cả tổng hợp chuẩn lẫn khối `arch_qto`: cửa đi/cửa sổ (`block` vs `heuristic_arc`), diện tích tường thô/trừ ô mở/ròng (`net_wall_area_m2`), diện tích trần/sàn theo từng phòng và phân cụm theo tầng."
                }),
            },
            FlowNode {
                id: "verify_takeoff".into(),
                kind: FlowNodeKind::CraftAction,
                label: "Đối chiếu chéo trên CADCraft".into(),
                x: 600.0,
                y: 120.0,
                config: json!({
                    "server": "cad",
                    "tool": "cad__render",
                    "description": "Đối chiếu chéo kết quả `doc__dxf_qto`: so sánh `blocks.top_level` vs `blocks.nested`, tách rõ nguồn `block` vs `heuristic_arc`, kiểm tra nhãn phòng tiếng Việt bằng `cad__find_text` (`limit<=50`) và `cad__query_entities`, rồi kết xuất ảnh đối chiếu `cad__render {background:\"white\", plot_style:\"monochrome.ctb\", width:1600}` (1 lần)."
                }),
            },
            FlowNode {
                id: "report".into(),
                kind: FlowNodeKind::CraftAction,
                label: "Xuất bảng tổng hợp XLSX & báo cáo".into(),
                x: 860.0,
                y: 120.0,
                config: json!({
                    "server": "grid",
                    "tool": "doc__spec_to_xlsx",
                    "description": "Xuất `<workspace>/khoi_luong_kien_truc.xlsx` bằng `doc__spec_to_xlsx` (3 sheet: `Input`, `Detail`, `Summary`, kiểm toán bằng `doc__xlsx_audit` + `doc__ooxml_validate`). Đồng thời ghi `<workspace>/arch_qto_report.md` (nêu rõ đơn vị `INSUNITS`, `wall_height_mm`, nguồn `block` vs `heuristic_arc`, giả định mặc định và cảnh báo polyline hở); xuất `.docx` qua `doc__markdown_to_docx` khi được yêu cầu. Xác nhận tệp tồn tại trên đĩa bằng `file__inspect`.",
                    "expected_output": "arch_qto_report.md"
                }),
            },
        ],
        edges: vec![
            FlowEdge {
                id: "e1".into(),
                source: "inspect_input".into(),
                target: "arch_qto".into(),
                condition: None,
            },
            FlowEdge {
                id: "e2".into(),
                source: "arch_qto".into(),
                target: "verify_takeoff".into(),
                condition: None,
            },
            FlowEdge {
                id: "e3".into(),
                source: "verify_takeoff".into(),
                target: "report".into(),
                condition: None,
            },
        ],
        tool_tiers,
        updated_at: Some(Utc::now()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn parse_top_level_toml_header(content: &str) -> (String, bool) {
        let mut id: Option<String> = None;
        let mut tainted_input: Option<bool> = None;

        for raw_line in content.strip_prefix('\u{feff}').unwrap_or(content).lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') {
                break;
            }
            if let Some((key, val)) = line.split_once('=') {
                let key = key.trim();
                let val = val.split('#').next().unwrap_or("").trim();
                match key {
                    "id" => {
                        let parsed = val
                            .strip_prefix('"')
                            .and_then(|s| s.strip_suffix('"'))
                            .expect("quoted id string in flow TOML");
                        id = Some(parsed.to_string());
                    }
                    "tainted_input" => {
                        let parsed = match val {
                            "true" => true,
                            "false" => false,
                            other => panic!("unexpected tainted_input value: {other}"),
                        };
                        tainted_input = Some(parsed);
                    }
                    _ => {}
                }
            }
        }

        (
            id.expect("missing top-level `id` in flow TOML"),
            tainted_input.expect("missing top-level `tainted_input` in flow TOML"),
        )
    }

    #[test]
    fn template_tainted_input_matches_all_flow_toml_files() {
        let flows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../flows");
        let graphs: BTreeMap<String, FlowGraph> = builtin_flow_graphs()
            .into_iter()
            .map(|g| (g.id.clone(), g))
            .collect();

        let mut toml_files: Vec<_> = fs::read_dir(&flows_dir)
            .expect("read flows directory")
            .map(|entry| entry.expect("dir entry").path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("toml"))
            .collect();
        toml_files.sort();
        assert!(
            toml_files.len() >= 6,
            "expected at least 6 flow TOML files in {}",
            flows_dir.display()
        );

        for path in toml_files {
            let content = fs::read_to_string(&path).expect("read flow TOML");
            let (id, toml_tainted) = parse_top_level_toml_header(&content);
            let graph = graphs
                .get(&id)
                .unwrap_or_else(|| panic!("no template graph found for flow `{id}`"));
            assert_eq!(
                graph.tainted_input, toml_tainted,
                "tainted_input mismatch for flow `{id}` ({})",
                path.display()
            );
        }
    }
}
