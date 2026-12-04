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
            let is_craft = matches!(server.as_str(), "pdf" | "grid" | "word" | "mail" | "board");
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
