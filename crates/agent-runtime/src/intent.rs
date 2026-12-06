use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use agent_types::{McpServerConfig, Role};

use crate::artifacts::classify_artifact;
use crate::roles::role_packs;

const KEYWORD_RULES: &[(&str, &[&str])] = &[
    (
        "cad",
        &[
            "bản vẽ",
            "ban ve",
            "cad",
            "cadcraft",
            "autocad",
            "dwg",
            "dxf",
            "mặt bằng",
            "mat bang",
            "mặt cắt",
            "mat cat",
            "kiến trúc",
            "kien truc",
            "kết cấu",
            "ket cau",
            "bóc tách",
            "boc tach",
            "khối lượng",
            "khoi luong",
            "qto",
            "khung tên",
            "khung ten",
            "tỷ lệ bản vẽ",
            "ty le ban ve",
            "drawing",
            "drafting",
            "blueprint",
            "floor plan",
            "quantity takeoff",
        ],
    ),
    (
        "solid",
        &[
            "3d",
            "solid",
            "solidcraft",
            "step",
            "stp",
            "stl",
            "iges",
            "lắp ráp",
            "lap rap",
            "assembly",
            "bom",
            "bill of materials",
            "chi tiết máy",
            "chi tiet may",
            "cơ khí",
            "co khi",
            "mô hình 3d",
            "mo hinh 3d",
            "mass properties",
            "interference",
            "section view",
        ],
    ),
    (
        "photo",
        &[
            "ảnh",
            "hình ảnh",
            "hinh anh",
            "chỉnh ảnh",
            "chinh anh",
            "sửa ảnh",
            "sua anh",
            "cắt ảnh",
            "cat anh",
            "tách nền",
            "tach nen",
            "chỉnh màu",
            "chinh mau",
            "đóng dấu ảnh",
            "dong dau anh",
            "photo",
            "photocraft",
            "photoshop",
            "image",
            "png",
            "jpg",
            "jpeg",
            "webp",
            "resize",
            "crop",
            "watermark",
            "remove background",
        ],
    ),
    (
        "vector",
        &[
            "vector",
            "vectorcraft",
            "illustrator",
            "svg",
            "logo",
            "banner",
            "icon",
            "biểu tượng",
            "bieu tuong",
            "đồ họa vector",
            "do hoa vector",
            "bảng màu",
            "bang mau",
            "palette",
            "brand color",
            "màu thương hiệu",
            "mau thuong hieu",
            "artboard",
            "outline text",
            "infographic",
            "poster",
        ],
    ),
    (
        "film",
        &[
            "video",
            "phim",
            "film",
            "filmcraft",
            "clip",
            "mp4",
            "mov",
            "srt",
            "vtt",
            "phụ đề",
            "phu de",
            "subtitle",
            "subtitles",
            "storyboard",
            "phân cảnh",
            "phan canh",
            "kịch bản video",
            "kich ban video",
            "cắt video",
            "cat video",
            "dựng video",
            "dung video",
            "timeline video",
            "teaser",
            "trailer",
        ],
    ),
    (
        "fig",
        &[
            "fig",
            "figcraft",
            "figma",
            "mockup",
            "wireframe",
            "prototype",
            "ui",
            "ux",
            "giao diện",
            "giao dien",
            "design system",
            "component",
            "auto layout",
            "màn hình",
            "man hinh",
            "landing page",
        ],
    ),
    (
        "deck",
        &[
            "slide",
            "slides",
            "deck",
            "deckcraft",
            "pptx",
            "ppt",
            "powerpoint",
            "trình chiếu",
            "trinh chieu",
            "thuyết trình",
            "thuyet trinh",
            "presentation",
            "pitch deck",
            "bài giảng",
            "bai giang",
        ],
    ),
    (
        "pdf",
        &[
            "pdf",
            "pdfcraft",
            "acrobat",
            "ocr",
            "nhận diện chữ",
            "nhan dien chu",
            "gộp pdf",
            "gop pdf",
            "tách pdf",
            "tach pdf",
            "bôi đen",
            "boi den",
            "redact",
            "redaction",
            "chữ ký số",
            "chu ky so",
            "biểu mẫu pdf",
            "bieu mau pdf",
            "pdf form",
            "hóa đơn",
            "hoa don",
            "invoice",
            "scan",
        ],
    ),
    (
        "grid",
        &[
            "bảng tính",
            "bang tinh",
            "bảng giá",
            "bang gia",
            "bảng lương",
            "bang luong",
            "bảng kê",
            "bang ke",
            "bảng tổng hợp",
            "bang tong hop",
            "bảng số liệu",
            "bang so lieu",
            "bảng excel",
            "bang excel",
            "trang tính",
            "trang tinh",
            "grid",
            "gridcraft",
            "excel",
            "xlsx",
            "xlsm",
            "xls",
            "ods",
            "csv",
            "tsv",
            "sheet",
            "workbook",
            "spreadsheet",
            "công thức",
            "cong thuc",
            "thống kê",
            "thong ke",
            "tính toán",
            "tinh toan",
            "dự toán",
            "du toan",
            "ngân sách",
            "ngan sach",
            "budget",
            "báo giá",
            "bao gia",
        ],
    ),
    (
        "word",
        &[
            "word",
            "wordcraft",
            "docx",
            "doc",
            "odt",
            "rtf",
            "báo cáo",
            "bao cao",
            "văn bản",
            "van ban",
            "tài liệu",
            "tai lieu",
            "hợp đồng",
            "hop dong",
            "công văn",
            "cong van",
            "biên bản",
            "bien ban",
            "tờ trình",
            "to trinh",
            "đề xuất",
            "de xuat",
            "thuyết minh",
            "thuyet minh",
            "bài viết",
            "bai viet",
            "bài thơ",
            "bai tho",
            "report",
            "document",
            "contract",
            "proposal",
            "memo",
        ],
    ),
    (
        "mail",
        &[
            "email",
            "e-mail",
            "gmail",
            "outlook",
            "mail",
            "mailcraft",
            "inbox",
            "hộp thư",
            "hop thu",
            "phản hồi email",
            "phan hoi email",
            "phản hồi thư",
            "phan hoi thu",
            "gửi phản hồi",
            "gui phan hoi",
            "gửi thư",
            "gui thu",
            "soạn thư",
            "soan thu",
            "nhận thư",
            "nhan thu",
            "đọc thư",
            "doc thu",
            "trả lời thư",
            "tra loi thu",
            "trả lời email",
            "tra loi email",
            "thư điện tử",
            "thu dien tu",
            "bức thư",
            "buc thu",
            "thư mời",
            "thu moi",
            "gửi mail",
            "gui mail",
            "reply email",
        ],
    ),
    (
        "note",
        &[
            "ghi chú",
            "ghi chu",
            "note",
            "notes",
            "notecraft",
            "nhật ký",
            "nhat ky",
            "sổ tay",
            "so tay",
            "checklist",
            "meeting notes",
            "ghi chú họp",
            "ghi chu hop",
            "biên bản họp",
            "bien ban hop",
            "tóm tắt cuộc họp",
            "tom tat cuoc hop",
            "nội dung cuộc họp",
            "noi dung cuoc hop",
            "action items",
            "agenda",
            "tóm tắt nhanh",
            "tom tat nhanh",
        ],
    ),
];

fn contains_whole_word(haystack: &str, kw: &str) -> bool {
    if kw.is_empty() {
        return false;
    }
    for (start, _) in haystack.match_indices(kw) {
        let end = start + kw.len();
        let left_ok = haystack[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let right_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
    }
    false
}

fn contains_mail_thu_word(haystack: &str) -> bool {
    for (start, _) in haystack.match_indices("thư") {
        let end = start + "thư".len();
        let left_ok = haystack[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let right_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if !left_ok || !right_ok {
            continue;
        }
        let after = haystack[end..].trim_start();
        if after.starts_with("mục") || after.starts_with("viện") {
            continue;
        }
        return true;
    }
    false
}

fn contains_keyword(haystack: &str, kw: &str) -> bool {
    if kw.starts_with('.') {
        haystack.contains(kw)
    } else {
        // Enforce Unicode alphanumeric boundaries on ALL keywords (single & multi-word)
        // to eliminate Vietnamese unaccented substring traps (e.g. `tinh toan ven`, `bang keo`).
        contains_whole_word(haystack, kw)
    }
}

fn is_knowledge_qa_query(lower: &str) -> bool {
    const QA_HINTS: &[&str] = &[
        "tra cứu",
        "tra cuu",
        "giải thích",
        "giai thich",
        "quy định",
        "quy dinh",
        "là gì",
        "la gi",
        "dịch sang",
        "dich sang",
        "cho hỏi",
        "cho hoi",
        "hỏi đáp",
        "hoi dap",
        "chính sách",
        "chinh sach",
        "sop",
        "faq",
        "explain",
        "what is",
        "translate",
    ];
    QA_HINTS.iter().any(|h| contains_whole_word(lower, h))
}

fn is_suite_query(lower: &str) -> bool {
    const SUITE_TERMS: &[&str] = &[
        "artcraft",
        "craft suite",
        "bộ ứng dụng",
        "bo ung dung",
        "các ứng dụng",
        "cac ung dung",
        "tất cả ứng dụng",
        "tat ca ung dung",
        "hệ sinh thái",
        "he sinh thai",
        "all craft",
        "all apps",
        "multi-app",
    ];
    contains_whole_word(lower, "craft")
        || SUITE_TERMS.iter().any(|t| contains_keyword(lower, t))
}

fn is_suite_overview_intent(lower: &str) -> bool {
    const OVERVIEW_HINTS: &[&str] = &[
        "giới thiệu",
        "gioi thieu",
        "liệt kê",
        "liet ke",
        "so sánh",
        "so sanh",
        "tổng quan",
        "tong quan",
        "overview",
        "list all",
        "compare",
    ];
    OVERVIEW_HINTS.iter().any(|h| lower.contains(h))
}

fn is_business_server_named(lower: &str, name: &str, srv: &McpServerConfig) -> bool {
    let name_lower = name.to_ascii_lowercase();
    if contains_whole_word(lower, &name_lower)
        || (name_lower.len() > 3 && lower.contains(&name_lower))
    {
        return true;
    }
    if let Some(ref disp) = srv.display_name {
        const STOP: &[&str] = &["demo", "mcp", "http", "sse", "bearer", "api", "app", "server"];
        for raw_tok in disp.split(|c: char| !c.is_alphanumeric()) {
            let tok = raw_tok.to_ascii_lowercase();
            if tok.len() >= 3 && !STOP.contains(&tok.as_str()) && contains_whole_word(lower, &tok) {
                return true;
            }
        }
    }
    false
}

fn has_generic_business_intent(lower: &str) -> bool {
    const BIZ_KEYWORDS: &[&str] = &[
        "ticket",
        "issue",
        "backlog",
        "sprint",
        "webhook",
        "phiếu yêu cầu",
        "phieu yeu cau",
        "hệ thống nội bộ",
        "he thong noi bo",
        "đồng bộ hệ thống",
        "dong bo he thong",
        "business mcp",
    ];
    BIZ_KEYWORDS.iter().any(|kw| contains_keyword(lower, kw))
}

pub fn route_chat_servers(
    prompt: &str,
    roles: &[Role],
    configured: &BTreeMap<String, McpServerConfig>,
) -> Vec<String> {
    route_chat_servers_with_input(prompt, None, roles, configured)
}

pub fn route_chat_servers_with_input(
    prompt: &str,
    input_path: Option<&Path>,
    roles: &[Role],
    configured: &BTreeMap<String, McpServerConfig>,
) -> Vec<String> {
    let lower = prompt.to_lowercase();
    let mut selected: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    if let Some(inp) = input_path {
        let (_, _, _, srv_opt) = classify_artifact(inp);
        if let Some(srv) = srv_opt
            && configured.get(srv).is_some_and(|s| s.enabled)
            && seen.insert(srv.to_string())
        {
            selected.push(srv.to_string());
        }
    }

    for (server, keywords) in KEYWORD_RULES {
        let matched = keywords.iter().any(|kw| contains_keyword(&lower, kw))
            || (*server == "mail" && contains_mail_thu_word(&lower));
        if configured.get(*server).is_some_and(|s| s.enabled)
            && matched
            && seen.insert((*server).to_string())
        {
            selected.push((*server).to_string());
        }
    }

    // Handle `soạn`/`soan` only when no other drafting target (mail/deck/note/film/vector) was chosen.
    if !seen.contains("word")
        && (contains_whole_word(&lower, "soạn") || contains_whole_word(&lower, "soan"))
        && !selected
            .iter()
            .any(|s| matches!(s.as_str(), "mail" | "deck" | "note" | "film" | "vector"))
        && configured.get("word").is_some_and(|s| s.enabled)
        && seen.insert("word".to_string())
    {
        selected.push("word".to_string());
    }

    if is_suite_query(&lower) && (selected.is_empty() || is_suite_overview_intent(&lower)) {
        for (name, srv) in configured {
            if !srv.is_business && srv.enabled && seen.insert(name.clone()) {
                selected.push(name.clone());
            }
        }
    }

    if selected.is_empty() && !is_knowledge_qa_query(&lower) {
        let packs = role_packs();
        for role in roles {
            if let Some(pack) = packs.iter().find(|p| p.role == *role) {
                for app in &pack.apps {
                    if configured.get(app).is_some_and(|s| s.enabled) && seen.insert(app.clone()) {
                        selected.push(app.clone());
                    }
                }
            }
        }
    }

    if selected.is_empty() && !is_knowledge_qa_query(&lower) {
        for app in ["pdf", "grid", "word", "mail"] {
            if configured.get(app).is_some_and(|s| s.enabled) && seen.insert(app.to_string()) {
                selected.push(app.to_string());
            }
        }
    }

    if seen.insert("board".to_string()) {
        selected.push("board".to_string());
    }

    let named_business: Vec<String> = configured
        .iter()
        .filter(|(name, srv)| {
            srv.is_business && srv.enabled && is_business_server_named(&lower, name, srv)
        })
        .map(|(name, _)| name.clone())
        .collect();

    if !named_business.is_empty() {
        for name in named_business {
            if seen.insert(name.clone()) {
                selected.push(name);
            }
        }
    } else if has_generic_business_intent(&lower) {
        for (name, srv) in configured {
            if srv.is_business && srv.enabled && seen.insert(name.clone()) {
                selected.push(name.clone());
            }
        }
    }

    selected
}

/// Returns true only when a task spans >= 3 Craft/Business apps or explicitly requests multi-agent orchestration.
pub fn should_suggest_swarm(prompt: &str, servers: &[String], _input_path: Option<&Path>) -> bool {
    let lower = prompt.to_lowercase();
    if contains_whole_word(&lower, "swarm")
        || contains_whole_word(&lower, "đa tác tử")
        || contains_whole_word(&lower, "da tac tu")
        || contains_whole_word(&lower, "song song")
    {
        return true;
    }
    let active_app_count = servers.iter().filter(|s| s.as_str() != "board").count();
    active_app_count >= 3 && !is_suite_overview_intent(&lower)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured_all() -> BTreeMap<String, McpServerConfig> {
        let mut map = BTreeMap::new();
        for s in [
            "pdf", "grid", "word", "mail", "deck", "note", "cad", "solid", "photo", "vector",
            "fig", "film",
        ] {
            map.insert(
                s.to_string(),
                McpServerConfig::stdio("mock", vec!["--app".into(), s.into()]),
            );
        }
        let mut jira = McpServerConfig::http("http://127.0.0.1:9999/mcp", Default::default());
        jira.enabled = true;
        map.insert("jira".to_string(), jira);
        map
    }

    #[test]
    fn matches_cad_and_grid_from_prompt() {
        let cfg = configured_all();
        let servers = route_chat_servers(
            "Kiểm tra bản vẽ mặt bằng và lập bảng tính khối lượng",
            &[Role::Office],
            &cfg,
        );
        assert!(servers.contains(&"cad".to_string()));
        assert!(servers.contains(&"grid".to_string()));
        assert!(servers.contains(&"board".to_string()));
        assert!(
            !servers.contains(&"jira".to_string()),
            "irrelevant business MCP should not blow tool cap"
        );
        assert!(!servers.contains(&"film".to_string()));
    }

    #[test]
    fn vietnamese_traps_do_not_misroute_and_short_tokens_use_word_boundaries() {
        let cfg = configured_all();

        let palette = route_chat_servers("Thiết kế bảng màu thương hiệu mới", &[], &cfg);
        assert!(palette.contains(&"vector".to_string()));
        assert!(
            !palette.contains(&"grid".to_string()),
            "`bảng màu` must not match grid: {palette:?}"
        );

        let tax_greeting = route_chat_servers(
            "Chào anh, tính thuế doanh thu và soạn báo cáo nhanh",
            &[],
            &cfg,
        );
        assert!(
            !tax_greeting.contains(&"photo".to_string()),
            "`anh` / `nhanh` must not match photo: {tax_greeting:?}"
        );
        assert!(
            !tax_greeting.contains(&"mail".to_string()),
            "`thuế` / `doanh thu` must not match mail: {tax_greeting:?}"
        );
        assert!(tax_greeting.contains(&"word".to_string()));

        let config_folder =
            route_chat_servers("Mở thư mục cấu hình config trong Word giúp tôi", &[], &cfg);
        assert!(config_folder.contains(&"word".to_string()));
        assert!(
            !config_folder.contains(&"mail".to_string()),
            "`thư mục` must not match mail: {config_folder:?}"
        );
        assert!(
            !config_folder.contains(&"fig".to_string()),
            "`config` must not match fig: {config_folder:?}"
        );

        let send_letter = route_chat_servers("Soạn và gửi thư mời họp cho đối tác", &[], &cfg);
        assert!(send_letter.contains(&"mail".to_string()));
    }

    #[test]
    fn multi_app_and_business_relevance_routing() {
        let mut cfg = configured_all();
        let mut erp = McpServerConfig::http("http://127.0.0.1:9998/mcp", Default::default());
        erp.enabled = true;
        erp.display_name = Some("Odoo ERP".to_string());
        cfg.insert("erp".to_string(), erp);

        let suite = route_chat_servers("Giới thiệu các ứng dụng trong bộ ứng dụng", &[], &cfg);
        for app in [
            "word", "grid", "deck", "pdf", "mail", "note", "cad", "solid", "photo", "vector",
            "fig", "film",
        ] {
            assert!(suite.contains(&app.to_string()), "missing `{app}` in suite");
        }
        assert!(!suite.contains(&"jira".to_string()));
        assert!(!suite.contains(&"erp".to_string()));

        let ticket = route_chat_servers("Tạo ticket Jira mới về báo cáo", &[], &cfg);
        assert!(ticket.contains(&"jira".to_string()));
        assert!(!ticket.contains(&"erp".to_string()));

        let odoo = route_chat_servers("Đồng bộ dữ liệu đơn hàng với Odoo", &[], &cfg);
        assert!(odoo.contains(&"erp".to_string()));
        assert!(!odoo.contains(&"jira".to_string()));
    }

    #[test]
    fn falls_back_to_role_apps_when_no_keyword_matches() {
        let cfg = configured_all();
        let servers = route_chat_servers("Xin chào, tóm tắt giúp tôi", &[Role::Designer], &cfg);
        assert!(servers.contains(&"photo".to_string()));
        assert!(servers.contains(&"vector".to_string()));
        assert!(servers.contains(&"film".to_string()));
        assert!(!servers.contains(&"cad".to_string()));
    }

    #[test]
    fn falls_back_to_core_four_when_no_roles() {
        let cfg = configured_all();
        let servers = route_chat_servers("Làm giúp việc này", &[], &cfg);
        for app in ["pdf", "grid", "word", "mail", "board"] {
            assert!(servers.contains(&app.to_string()), "missing {app}");
        }
    }

    #[test]
    fn matches_vietnamese_word_drafting_and_artcraft_requests() {
        let mut cfg = configured_all();
        cfg.remove("jira");

        let word_only = route_chat_servers(
            "dùng wordcraft và soạn một bài thơ chúc mừng năm mới",
            &[Role::Office],
            &cfg,
        );
        assert_eq!(word_only, vec!["word".to_string(), "board".to_string()]);

        let contract = route_chat_servers("Soạn giúp tôi văn bản hợp đồng", &[Role::Designer], &cfg);
        assert!(contract.contains(&"word".to_string()));
        assert!(!contract.contains(&"cad".to_string()));

        let all_craft = route_chat_servers(
            "Hãy giới thiệu các ứng dụng trong bộ artcraft",
            &[],
            &cfg,
        );
        assert!(all_craft.contains(&"word".to_string()));
        assert!(all_craft.contains(&"grid".to_string()));
        assert!(all_craft.contains(&"deck".to_string()));
    }

    #[test]
    fn bilingual_traps_input_path_qa_and_direct_vs_swarm_routing() {
        let cfg = configured_all();

        // Multi-word / unaccented traps must NOT trigger unrelated Craft apps
        let integrity = route_chat_servers("Kiểm tra tính toàn vẹn dữ liệu và mua băng keo trong Word", &[], &cfg);
        assert!(integrity.contains(&"word".to_string()));
        assert!(!integrity.contains(&"grid".to_string()), "trap hit grid: {integrity:?}");

        let timeline = route_chat_servers("Lập timeline dự án trong Word", &[], &cfg);
        assert!(timeline.contains(&"word".to_string()));
        assert!(!timeline.contains(&"film".to_string()), "`timeline` must not hit film");

        let letter = route_chat_servers("Soạn và gửi thư mời họp cho đối tác", &[], &cfg);
        assert_eq!(letter, vec!["mail".to_string(), "board".to_string()]);

        let quote = route_chat_servers("Lập bảng báo giá chi tiết", &[], &cfg);
        assert_eq!(quote, vec!["grid".to_string(), "board".to_string()]);

        let meeting = route_chat_servers("Ghi chú họp sprint và action items", &[], &cfg);
        assert!(meeting.contains(&"note".to_string()));

        // Pure KB/Q&A query must NOT spawn heavy Craft apps
        let qa = route_chat_servers("Tra cứu quy định nghỉ phép là gì?", &[Role::Designer], &cfg);
        assert_eq!(qa, vec!["board".to_string()]);

        // Attached input_path routes directly to matching Craft app
        let attached = route_chat_servers_with_input(
            "Kiểm tra file đính kèm giúp tôi",
            Some(Path::new("D:/tmp/nha_xuong.dwg")),
            &[Role::Office],
            &cfg,
        );
        assert!(attached.contains(&"cad".to_string()));
        assert!(!attached.contains(&"film".to_string()));

        assert!(!should_suggest_swarm("Soạn hợp đồng Word", &["word".into(), "board".into()], None));
        assert!(should_suggest_swarm(
            "Trích xuất PDF rồi lập bảng tính Excel và soạn báo cáo Word",
            &["pdf".into(), "grid".into(), "word".into(), "board".into()],
            None
        ));
    }
}
