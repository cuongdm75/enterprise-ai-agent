use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use agent_types::{McpServerConfig, Role};
use mcp_router::fold_vietnamese_ascii;

use crate::artifacts::classify_artifact;
use crate::roles::role_packs;

/// Virtual server identifier signaling that a turn requires built-in workspace tools
/// (`file__*`, `image__render_svg`, `doc__extract_text`, etc.) without external MCP servers.
pub const BUILTIN_WORKSPACE_SERVER: &str = "builtin";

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
            "floorplan",
            "room layout",
            "stair",
            "quantity takeoff",
            "takeoff",
            "boq",
            "ngôi nhà",
            "ngoi nha",
            "nhà phố",
            "nha pho",
            "nhà ống",
            "nha ong",
            "biệt thự",
            "biet thu",
            "nhà cấp 4",
            "nha cap 4",
            "phòng khách",
            "phong khach",
            "phòng bếp",
            "phong bep",
            "phòng ngủ",
            "phong ngu",
            "phòng tắm",
            "phong tam",
            "nhà vệ sinh",
            "nha ve sinh",
            "wc",
            "cầu thang",
            "cau thang",
            "hành lang",
            "hanh lang",
            "ban công",
            "ban cong",
            "sân thượng",
            "san thuong",
            "mảnh đất",
            "manh dat",
            "khu đất",
            "khu dat",
            "lô đất",
            "lo dat",
            "mặt tiền",
            "mat tien",
            "chiều rộng",
            "chieu rong",
            "chiều dài",
            "chieu dai",
            "quy hoạch",
            "quy hoach",
            "thiết kế nhà",
            "thiet ke nha",
            "vẽ nhà",
            "ve nha",
            "cửa đi",
            "cua di",
            "cửa sổ",
            "cua so",
            "đếm cửa",
            "dem cua",
            "diện tích tường",
            "dien tich tuong",
            "diện tích trần",
            "dien tich tran",
            "diện tích sàn",
            "dien tich san",
            "tầng 1",
            "tang 1",
            "tầng 2",
            "tang 2",
            "tầng 3",
            "tang 3",
            "tầng trệt",
            "tang tret",
            "lầu 1",
            "lau 1",
            "lầu 2",
            "lau 2",
            // P&ID (ISA-5.1)
            "p&id",
            "pid",
            "piping",
            "lưu đồ công nghệ",
            "luu do cong nghe",
            "sơ đồ công nghệ",
            "so do cong nghe",
            "đường ống công nghệ",
            "duong ong cong nghe",
            "fic",
            "fcv",
            "psv",
            "isa-5.1",
            // Electrical (IEC 60617 SLD & Control)
            "sơ đồ điện",
            "so do dien",
            "đơn tuyến",
            "don tuyen",
            "một sợi",
            "mot soi",
            "single line",
            "sld",
            "tủ điện",
            "tu dien",
            "tủ phân phối",
            "tu phan phoi",
            "msb",
            "mdb",
            "mạch điều khiển",
            "mach dieu khien",
            "mạch động lực",
            "mach dong luc",
            "khởi động từ",
            "khoi dong tu",
            "mccb",
            "mcb",
            "rcbo",
            "rccb",
            "spd",
            "electrical schematic",
            "wiring diagram",
            "iec 60617",
            // Mechanical 2D (ISO 128)
            "bản vẽ cơ khí",
            "ban ve co khi",
            "chi tiết cơ khí",
            "chi tiet co khi",
            "mặt bích",
            "mat bich",
            "flange",
            "trục bậc",
            "truc bac",
            "stepped shaft",
            "giá đỡ",
            "gia do",
            "bracket",
            "bánh răng",
            "banh rang",
            "spur gear",
            "mặt cắt a-a",
            "mat cat a-a",
            "hình chiếu",
            "hinh chieu",
            "mechanical drawing",
            "pcd",
            "iso 128",
            // MEP / HVAC / Plumbing / Lighting / Cable sizing / Earthing / LPS / FA / ICT
            "mep",
            "cơ điện",
            "co dien",
            "hvac",
            "ống gió",
            "ong gio",
            "ahu",
            "chiller",
            "smacna",
            "plumbing",
            "cấp thoát nước",
            "cap thoat nuoc",
            "ppr",
            "pvc",
            "drainage",
            "sprinkler",
            "nfpa",
            "pccc",
            "chữa cháy",
            "chua chay",
            "chiếu sáng",
            "chieu sang",
            "lighting",
            "lumen",
            "lux",
            "cable sizing",
            "chọn cáp",
            "chon cap",
            "voltage drop",
            "sụt áp",
            "sut ap",
            "panel balancing",
            "cân bằng pha",
            "can bang pha",
            "tiếp địa",
            "tiep dia",
            "earthing",
            "chống sét",
            "chong set",
            "lightning protection",
            "lps",
            "báo cháy",
            "bao chay",
            "fire alarm",
            "điện nhẹ",
            "dien nhe",
            "ict",
            "cat6a",
            "public address",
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
            "3mf",
            "obj",
            "glb",
            "gltf",
            "usdz",
            "3dm",
            "iges",
            "extrude",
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
            "dựng 3d",
            "dung 3d",
            "phối cảnh",
            "phoi canh",
            "phối cảnh 3d",
            "phoi canh 3d",
            "nhà 3d",
            "nha 3d",
            "tường 3d",
            "tuong 3d",
            "khối 3d",
            "khoi 3d",
            "render 3d",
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
            "bản vẽ svg",
            "ban ve svg",
            "sơ đồ svg",
            "so do svg",
            "mặt bằng svg",
            "mat bang svg",
            "vẽ vector",
            "ve vector",
            "illustration",
            "diagram",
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
            "mkv",
            "webm",
            "fcproj",
            "fcgt",
            "lumetri",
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
            "cắt ghép",
            "cat ghep",
            "ghép video",
            "ghep video",
            "ghép các video",
            "ghep cac video",
            "nối video",
            "noi video",
            "dựng video",
            "dung video",
            "chỉnh sửa film",
            "chinh sua film",
            "chỉnh sửa video",
            "chinh sua video",
            "thêm chuyển cảnh",
            "them chuyen canh",
            "chỉnh màu video",
            "chinh mau video",
            "xuất mp4",
            "xuat mp4",
            "timeline video",
            "teaser",
            "trailer",
        ],
    ),
    (
        "effect",
        &[
            "effectcraft",
            "vfx",
            "motion graphics",
            "keyframe",
            "compositing",
            "chroma key",
            "green screen",
            "xóa phông",
            "xoa phong",
            "tách nền video",
            "tach nen video",
            "kỹ xảo",
            "ky xao",
            "đồ họa chuyển động",
            "do hoa chuyen dong",
            "intro chuyển động",
            "intro chuyen dong",
            "glow",
            "particle",
            "track matte",
            "mask",
            "roto",
            "precomp",
            "ecproj",
            "aep",
            "lottie",
            "after effects",
            "aftereffects",
            "ổn định khung hình",
            "on dinh khung hinh",
            "stabilize",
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
    (
        "zalo",
        &[
            "zalo",
            "ctdozlite",
            "zalo lite",
            "tin nhắn zalo",
            "tin nhan zalo",
            "nhắn zalo",
            "nhan zalo",
            "nhóm zalo",
            "nhom zalo",
            "gửi zalo",
            "gui zalo",
            "chat zalo",
            "đọc zalo",
            "doc zalo",
            "tin zalo chưa đọc",
            "tin zalo chua doc",
            "tin nhắn zalo chưa đọc",
            "tin nhan zalo chua doc",
            "zalo chưa đọc",
            "zalo chua doc",
            "kiểm tra zalo",
            "kiem tra zalo",
            "xem zalo",
            "tổng hợp zalo",
            "tong hop zalo",
            "tổng hợp việc zalo",
            "tong hop viec zalo",
            "giao việc zalo",
            "giao viec zalo",
            "phân công zalo",
            "phan cong zalo",
            "nhiệm vụ zalo",
            "nhiem vu zalo",
            "tạo task zalo",
            "tao task zalo",
            "lịch hẹn zalo",
            "lich hen zalo",
            "assign task zalo",
            "zalo triage",
            "zalo task",
            "zalo tasks",
            "check zalo",
            "unread zalo",
        ],
    ),
];

pub(crate) fn contains_whole_word(haystack: &str, kw: &str) -> bool {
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

/// Detects `<num>x<num>[m|mm|cm]` (supporting ASCII `x`/`X` and Unicode `×`).
fn has_dimension_pair(lower: &str) -> bool {
    let chars: Vec<char> = lower.chars().collect();
    let len = chars.len();
    let mut i = 0;
    while i < len {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start_num1 = i;
        while i < len && chars[i].is_ascii_digit() {
            i += 1;
        }
        if i + 1 < len && (chars[i] == '.' || chars[i] == ',') && chars[i + 1].is_ascii_digit() {
            i += 1;
            while i < len && chars[i].is_ascii_digit() {
                i += 1;
            }
        }
        let left_ok = start_num1 == 0 || !chars[start_num1 - 1].is_alphanumeric();
        if !left_ok {
            continue;
        }
        let mut sep = i;
        while sep < len && chars[sep].is_whitespace() {
            sep += 1;
        }
        if sep >= len || !matches!(chars[sep], 'x' | '×') {
            continue;
        }
        let mut num2 = sep + 1;
        while num2 < len && chars[num2].is_whitespace() {
            num2 += 1;
        }
        let start_num2 = num2;
        while num2 < len && chars[num2].is_ascii_digit() {
            num2 += 1;
        }
        if num2 == start_num2 {
            i = sep + 1;
            continue;
        }
        if num2 + 1 < len
            && (chars[num2] == '.' || chars[num2] == ',')
            && chars[num2 + 1].is_ascii_digit()
        {
            num2 += 1;
            while num2 < len && chars[num2].is_ascii_digit() {
                num2 += 1;
            }
        }
        // Optional unit suffix (m, mm, cm) must end at a non-alphanumeric boundary.
        let mut end = num2;
        while end < len && chars[end].is_whitespace() {
            end += 1;
        }
        let unit_end = if end + 1 < len
            && ((chars[end] == 'm' && chars[end + 1] == 'm')
                || (chars[end] == 'c' && chars[end + 1] == 'm'))
        {
            end + 2
        } else if end < len && chars[end] == 'm' {
            end + 1
        } else {
            num2
        };
        let right_ok = unit_end >= len || !chars[unit_end].is_alphanumeric();
        if right_ok {
            return true;
        }
        i = num2;
    }
    false
}

fn has_floor_count_phrase(folded: &str) -> bool {
    let tokens: Vec<&str> = folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    for win in tokens.windows(2) {
        let is_num_0 = win[0].bytes().all(|b| b.is_ascii_digit());
        let is_num_1 = win[1].bytes().all(|b| b.is_ascii_digit());
        if (is_num_0 && matches!(win[1], "tang" | "lau"))
            || (matches!(win[0], "tang" | "lau") && is_num_1)
        {
            return true;
        }
    }
    false
}

fn has_arch_noun(folded: &str) -> bool {
    const ARCH_NOUNS: &[&str] = &[
        "nha",
        "ngoi nha",
        "nha pho",
        "nha ong",
        "biet thu",
        "dat",
        "manh dat",
        "khu dat",
        "lo dat",
        "phong",
        "phong khach",
        "phong bep",
        "phong ngu",
        "phong tam",
        "cau thang",
        "mat bang",
        "ban ve",
        "kien truc",
        "floorplan",
        "floor plan",
        "blueprint",
        "house",
        "villa",
        "apartment",
        "room",
    ];
    ARCH_NOUNS
        .iter()
        .any(|n| contains_whole_word(folded, n))
}

fn has_arch_floorplan_signal(lower: &str) -> bool {
    let folded = fold_vietnamese_ascii(lower);
    if !has_arch_noun(&folded) {
        return false;
    }
    if has_dimension_pair(lower) {
        return true;
    }
    let has_verb = [
        "ve", "thiet ke", "chia", "dung", "lap", "tao", "draw", "design", "draft", "layout",
        "plan",
    ]
    .iter()
    .any(|v| contains_whole_word(&folded, v));
    has_verb
        && (has_floor_count_phrase(&folded)
            || contains_whole_word(&folded, "ngoi nha")
            || contains_whole_word(&folded, "nha pho")
            || contains_whole_word(&folded, "nha ong")
            || contains_whole_word(&folded, "biet thu")
            || contains_whole_word(&folded, "cau thang")
            || contains_whole_word(&folded, "mat bang")
            || contains_whole_word(&folded, "floor plan")
            || contains_whole_word(&folded, "floorplan"))
}

fn has_cad_qto_signal(lower: &str) -> bool {
    let folded = fold_vietnamese_ascii(lower);
    const QTO_SIGNALS: &[&str] = &[
        "boc tach",
        "khoi luong",
        "qto",
        "takeoff",
        "quantity takeoff",
        "boq",
        "dem cua",
        "dien tich tuong",
        "dien tich tran",
        "dien tich san",
        "thong ke cua",
        "count door",
        "count window",
        "wall area",
        "ceiling area",
    ];
    QTO_SIGNALS
        .iter()
        .any(|s| contains_whole_word(&folded, s))
}

pub fn has_pid_signal(lower: &str) -> bool {
    let folded = fold_vietnamese_ascii(lower);
    const PID_SIGNALS: &[&str] = &[
        "p&id",
        "pid",
        "piping",
        "luu do cong nghe",
        "so do cong nghe",
        "duong ong cong nghe",
        "fic",
        "fcv",
        "psv",
        "isa-5.1",
    ];
    PID_SIGNALS
        .iter()
        .any(|s| contains_whole_word(&folded, s))
}

pub fn has_electrical_signal(lower: &str) -> bool {
    let folded = fold_vietnamese_ascii(lower);
    // Distinguish Vietnamese "tủ điện" (electrical panel) from "từ điển" (dictionary),
    // both of which fold to "tu dien".
    if contains_whole_word(lower, "tủ điện")
        || (contains_whole_word(&folded, "tu dien") && !contains_whole_word(lower, "từ điển"))
    {
        return true;
    }
    const ELEC_SIGNALS: &[&str] = &[
        "so do dien",
        "don tuyen",
        "mot soi",
        "single line",
        "sld",
        "tu phan phoi",
        "msb",
        "mdb",
        "mach dieu khien",
        "mach dong luc",
        "khoi dong tu",
        "mccb",
        "mcb",
        "rcbo",
        "rccb",
        "spd",
        "electrical schematic",
        "wiring diagram",
        "iec 60617",
    ];
    ELEC_SIGNALS
        .iter()
        .any(|s| contains_whole_word(&folded, s))
}

pub fn has_mechanical_2d_signal(lower: &str) -> bool {
    let folded = fold_vietnamese_ascii(lower);
    const MECH_SIGNALS: &[&str] = &[
        "ban ve co khi",
        "chi tiet co khi",
        "mat bich",
        "flange",
        "truc bac",
        "stepped shaft",
        "gia do",
        "bracket",
        "banh rang",
        "spur gear",
        "mat cat a-a",
        "hinh chieu",
        "mechanical drawing",
        "pcd",
        "iso 128",
    ];
    MECH_SIGNALS
        .iter()
        .any(|s| contains_whole_word(&folded, s))
}

fn has_engineering_drawing_signal(lower: &str) -> bool {
    has_pid_signal(lower) || has_electrical_signal(lower) || has_mechanical_2d_signal(lower)
}

fn has_explicit_3d_signal(lower: &str) -> bool {
    let folded = fold_vietnamese_ascii(lower);
    const SIGNALS_3D: &[&str] = &[
        "3d",
        "solid",
        "solidcraft",
        "step",
        "stp",
        "stl",
        "3mf",
        "obj",
        "glb",
        "gltf",
        "usdz",
        "3dm",
        "iges",
        "extrude",
        "isometric",
        "truc do",
        "lap rap",
        "assembly",
        "mo hinh 3d",
        "dung 3d",
        "phoi canh",
        "phoi canh 3d",
        "nha 3d",
        "tuong 3d",
        "khoi 3d",
        "render 3d",
        "mass properties",
        "interference",
        "section view",
    ];
    SIGNALS_3D
        .iter()
        .any(|kw| contains_whole_word(&folded, kw))
}

fn is_explicit_2d_only_request(lower: &str) -> bool {
    if has_explicit_3d_signal(lower) {
        return false;
    }
    let folded = fold_vietnamese_ascii(lower);
    has_mechanical_2d_signal(lower)
        || contains_whole_word(&folded, "2d")
        || contains_whole_word(&folded, "dxf")
        || contains_whole_word(&folded, "dwg")
}

fn has_unmapped_creation_verb(lower: &str) -> bool {
    let folded = fold_vietnamese_ascii(lower);
    const CREATION_VERBS: &[&str] = &[
        "ve",
        "dung",
        "thiet ke",
        "draw",
        "sketch",
        "design",
        "model",
        "render",
    ];
    CREATION_VERBS
        .iter()
        .any(|v| contains_whole_word(&folded, v))
}

/// Refined CAD/3D intent scope for domain-aware step budgets and tool caps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CadIntentScope {
    None,
    Draft,
    Qto,
    Model3d,
    CrossDomain2d3d,
}

pub fn classify_cad_intent_scope(
    prompt: &str,
    input_path: Option<&Path>,
    servers: &[String],
) -> CadIntentScope {
    let lower = prompt.to_lowercase();
    let has_cad_srv = servers.iter().any(|s| s == "cad");
    let has_solid_srv = servers.iter().any(|s| s == "solid");
    let input_is_cad_or_pdf = input_path.is_some_and(|p| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "dxf" | "dwg" | "dwt" | "pdf"
                )
            })
    });

    if has_cad_srv && has_solid_srv {
        return CadIntentScope::CrossDomain2d3d;
    }
    if has_solid_srv {
        return CadIntentScope::Model3d;
    }
    if (has_cad_srv || input_is_cad_or_pdf) && has_cad_qto_signal(&lower) {
        return CadIntentScope::Qto;
    }
    if has_cad_srv || has_arch_floorplan_signal(&lower) || has_engineering_drawing_signal(&lower) {
        return CadIntentScope::Draft;
    }
    CadIntentScope::None
}

/// Computes domain-aware effective `max_steps` keeping `base_max_steps` as the floor.
pub fn effective_max_steps_for_intent(
    base_max_steps: usize,
    prompt: &str,
    input_path: Option<&Path>,
    servers: &[String],
) -> usize {
    let min_steps = match classify_cad_intent_scope(prompt, input_path, servers) {
        CadIntentScope::Draft => 45,
        CadIntentScope::Qto => 35,
        CadIntentScope::Model3d => 50,
        CadIntentScope::CrossDomain2d3d => 60,
        CadIntentScope::None => return base_max_steps,
    };
    base_max_steps.max(min_steps)
}

/// Computes domain-aware dynamic tool cap (`16` for CAD/QTO/3D, `20` for cross-domain 2D+3D).
pub fn effective_tool_cap_for_intent(
    base_cap: usize,
    prompt: &str,
    input_path: Option<&Path>,
    servers: &[String],
) -> usize {
    let min_cap = match classify_cad_intent_scope(prompt, input_path, servers) {
        CadIntentScope::Draft | CadIntentScope::Qto | CadIntentScope::Model3d => 16,
        CadIntentScope::CrossDomain2d3d => 20,
        CadIntentScope::None => return base_cap,
    };
    base_cap.max(min_cap)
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

fn is_web_research_query(lower: &str) -> bool {
    if lower.contains("http://") || lower.contains("https://") {
        return true;
    }
    let folded = fold_vietnamese_ascii(lower);

    const LOCAL_SCOPE_GUARDS: &[&str] = &[
        "trong file",
        "trong tep",
        "trong tai lieu",
        "trong workspace",
        "trong thu muc",
        "trong ma nguon",
        "trong codebase",
        "trong bang tinh",
        "trong excel",
        "trong word",
        "trong slide",
        "in codebase",
        "in the file",
        "in workspace",
        "in excel",
        "in word",
        "in the document",
    ];
    if LOCAL_SCOPE_GUARDS
        .iter()
        .any(|g| lower.contains(g) || folded.contains(g))
    {
        return false;
    }

    const RESEARCH_HINTS: &[&str] = &[
        "tim kiem web",
        "tim kiem tren web",
        "tim kiem tren mang",
        "tim tren mang",
        "tim kiem internet",
        "tim tren internet",
        "tim kiem truc tuyen",
        "tim kiem thong tin",
        "tim thong tin",
        "tra cuu mang",
        "tra cuu online",
        "tra cuu internet",
        "tra cuu truc tuyen",
        "tra cuu thong tin",
        "truy cap internet",
        "nghien cuu sau",
        "nghien cuu ve",
        "tim kiem ve",
        "tra cuu ve",
        "tim hieu tren mang",
        "tim hieu ve",
        "tong hop thong tin",
        "tong hop tin tuc",
        "tong hop nghien cuu",
        "tong hop ket qua nghien cuu",
        "kiem chung thong tin",
        "kiem chung",
        "xac minh thong tin",
        "doi chieu thong tin",
        "kiem tra thong tin",
        "deep research",
        "web research",
        "web search",
        "search online",
        "search the web",
        "search internet",
        "search the internet",
        "search for information",
        "find information",
        "google search",
        "look up online",
        "look up information",
        "research online",
        "research about",
        "research on",
        "research ve",
        "run research",
        "do research",
        "browse the web",
        "fact check",
        "fact-check",
        "verify claim",
        "verify claims",
        "verify this claim",
        "verify the claim",
        "verify facts",
        "cross-verify",
        "cross verify",
        "cross-check",
        "synthesize findings",
        "so sanh thi truong",
        "cap nhat thi truong",
        "dien bien thi truong",
        "tin tuc moi nhat",
        "thong tin moi nhat",
        "gia vang",
        "ty gia",
        "thoi tiet",
        "chung khoan",
        "latest news",
        "current price",
    ];
    if RESEARCH_HINTS
        .iter()
        .any(|h| lower.contains(h) || folded.contains(h))
    {
        return true;
    }

    // Explicit standalone research intent (already past LOCAL_SCOPE_GUARDS above),
    // e.g. "Research Rust async runtimes" or "Nghiên cứu AI agent".
    if contains_whole_word(&folded, "research") || folded.contains("nghien cuu") {
        return true;
    }

    const SEARCH_OR_VERIFY_VERBS: &[&str] = &[
        "tim kiem",
        "tra cuu",
        "nghien cuu",
        "tim hieu",
        "tong hop",
        "xac minh",
        "kiem tra",
        "cap nhat",
        "search",
        "research",
        "look up",
        "find",
        "verify",
        "investigate",
        "synthesize",
    ];
    const EXTERNAL_TARGETS: &[&str] = &[
        "internet",
        "online",
        "truc tuyen",
        "the gioi",
        "hom nay",
        "hien nay",
        "moi nhat",
        "gan nhat",
        "tin tuc",
        "thi truong",
        "thong tin",
        "so lieu",
        "nguon",
        "dung hay sai",
        "chinh xac",
        "latest",
        "news",
        "today",
        "current",
        "information",
        "findings",
        "claims",
        "claim",
        "facts",
        "sources",
        "web",
    ];

    let has_verb = SEARCH_OR_VERIFY_VERBS
        .iter()
        .any(|v| contains_whole_word(&folded, v) || folded.contains(v));
    let has_target = EXTERNAL_TARGETS
        .iter()
        .any(|t| contains_whole_word(&folded, t) || folded.contains(t));
    has_verb && has_target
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
        let matched = (*server != "solid" || !is_explicit_2d_only_request(&lower))
            && (keywords.iter().any(|kw| contains_keyword(&lower, kw))
                || (*server == "mail" && contains_mail_thu_word(&lower)));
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

    if (has_arch_floorplan_signal(&lower) || has_engineering_drawing_signal(&lower))
        && configured.get("cad").is_some_and(|s| s.enabled)
        && seen.insert("cad".to_string())
    {
        selected.push("cad".to_string());
    }

    if is_web_research_query(&lower) && seen.insert("research".to_string()) {
        selected.push("research".to_string());
    }

    if is_suite_query(&lower) && (selected.is_empty() || is_suite_overview_intent(&lower)) {
        for (name, srv) in configured {
            if !srv.is_business && srv.enabled && seen.insert(name.clone()) {
                selected.push(name.clone());
            }
        }
    }

    let skip_default_office = is_knowledge_qa_query(&lower) || has_unmapped_creation_verb(&lower);
    if selected.is_empty() && !skip_default_office {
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

    if selected.is_empty() && !skip_default_office {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestMode {
    /// Pure text conversation (poem text only, Q&A, translate, brainstorm) — zero tools needed.
    DirectText,
    /// Needs built-in workspace tools (`file__*`, `image__render_svg`, `doc__extract_text`)
    /// with zero external MCP servers (e.g. text/HTML/JSON/SVG/image creation or attached files without Craft MCP).
    WorkspaceBuiltin,
    /// Single-step MCP hybrid request (matched Craft/Business MCP server(s) + workspace builtins).
    SingleStep,
    /// Multi-step MCP hybrid request spanning ordered clauses/apps (+ workspace builtins).
    MultiStep,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecomposedStep {
    pub index: usize,
    pub title: String,
    pub objective: String,
    pub servers: Vec<String>,
    pub depends_on_prev: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestPlan {
    pub mode: RequestMode,
    pub steps: Vec<DecomposedStep>,
    pub required_servers: Vec<String>,
}

impl RequestPlan {
    /// Returns `true` when the request requires at least one external Craft/Business MCP server.
    pub fn is_mcp_hybrid(&self) -> bool {
        matches!(self.mode, RequestMode::SingleStep | RequestMode::MultiStep)
    }

    /// Returns `true` when built-in workspace tools (`file__*`, `image__*`, `doc__*`) should be exposed.
    pub fn needs_workspace_builtins(&self) -> bool {
        self.mode != RequestMode::DirectText
    }
}

const FILE_OUTPUT_INTENT_KEYWORDS: &[&str] = &[
    "word",
    "wordcraft",
    "docx",
    "doc",
    "odt",
    "rtf",
    ".docx",
    ".doc",
    "excel",
    "grid",
    "gridcraft",
    "xlsx",
    "xlsm",
    "xls",
    "ods",
    "csv",
    "tsv",
    "spreadsheet",
    "workbook",
    "bảng tính",
    "bang tinh",
    "trang tính",
    "trang tinh",
    "bảng excel",
    "bang excel",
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
    "pdf",
    "pdfcraft",
    "acrobat",
    "cad",
    "cadcraft",
    "autocad",
    "dwg",
    "dxf",
    "solid",
    "solidcraft",
    "step",
    "stp",
    "stl",
    "iges",
    "photo",
    "photocraft",
    "photoshop",
    "png",
    ".png",
    "jpg",
    ".jpg",
    "jpeg",
    ".jpeg",
    "webp",
    "vector",
    "vectorcraft",
    "illustrator",
    "svg",
    ".svg",
    "fig",
    "figcraft",
    "figma",
    "film",
    "filmcraft",
    "mp4",
    "mov",
    "mkv",
    "webm",
    "fcproj",
    "fcgt",
    "srt",
    "vtt",
    "effectcraft",
    "ecproj",
    "ecprojx",
    "ectemplate",
    "aep",
    "aepx",
    "lottie",
    "mailcraft",
    "notecraft",
    "txt",
    ".txt",
    "md",
    ".md",
    "markdown",
    "html",
    ".html",
    "json",
    ".json",
    "yaml",
    ".yaml",
    "yml",
    ".yml",
    "xml",
    ".xml",
    "ảnh",
    "hình ảnh",
    "hinh anh",
    "file ảnh",
    "file anh",
    "tệp ảnh",
    "tep anh",
    "tạo ảnh",
    "tao anh",
    "xuất ảnh",
    "xuat anh",
    "lưu ảnh",
    "luu anh",
    "poster",
    "biểu đồ",
    "bieu do",
    "sơ đồ",
    "so do",
    "infographic",
    "thiệp",
    "thiep",
    "câu đối",
    "cau doi",
    "tranh",
    "chart",
    "diagram",
    "file",
    "tệp",
    "tep",
    "tập tin",
    "tap tin",
    "lưu",
    "luu",
    "xuất",
    "xuat",
    "export",
    "save",
];

const CREATIVE_TEXT_ONLY_HINTS: &[&str] = &[
    "bài thơ",
    "bai tho",
    "làm thơ",
    "lam tho",
    "viết thơ",
    "viet tho",
    "soạn thơ",
    "soan tho",
    "poem",
    "poetry",
    "đoạn văn",
    "doan van",
    "câu chuyện",
    "cau chuyen",
    "lời chúc",
    "loi chuc",
    "khẩu hiệu",
    "khau hieu",
    "slogan",
    "caption",
    "tóm tắt",
    "tom tat",
    "giải thích",
    "giai thich",
    "dịch",
    "dich",
    "translate",
    "summarize",
    "brainstorm",
    "rewrite",
    "proofread",
    "lên ý tưởng",
    "len y tuong",
    "viết lại",
    "viet lai",
    "sửa chính tả",
    "sua chinh ta",
];

const ACTION_VERBS_FOR_APP: &[&str] = &[
    "tạo",
    "tao",
    "lập",
    "lap",
    "soạn",
    "soan",
    "viết",
    "viet",
    "xuất",
    "xuat",
    "lưu",
    "luu",
    "chỉnh",
    "chinh",
    "sửa",
    "sua",
    "gộp",
    "gop",
    "tách",
    "tach",
    "trích xuất",
    "trich xuat",
    "đọc",
    "doc",
    "kiểm tra",
    "kiem tra",
    "gửi",
    "gui",
    "thiết kế",
    "thiet ke",
    "vẽ",
    "ve",
    "cắt",
    "cat",
    "dựng",
    "dung",
    "đồng bộ",
    "dong bo",
    "create",
    "make",
    "build",
    "generate",
    "export",
    "save",
    "edit",
    "extract",
    "send",
    "draft",
    "design",
];

fn has_explicit_file_or_app_output_intent(lower: &str) -> bool {
    if has_arch_floorplan_signal(lower) || has_engineering_drawing_signal(lower) {
        return true;
    }
    let folded = fold_vietnamese_ascii(lower);
    FILE_OUTPUT_INTENT_KEYWORDS.iter().any(|kw| {
        // Keep diacritic-sensitive keywords ("doc" vs "đọc", "ảnh" vs "anh") on raw lowercase.
        if *kw == "doc" || *kw == "ảnh" {
            contains_keyword(lower, kw)
        } else {
            contains_keyword(lower, kw) || contains_keyword(&folded, kw)
        }
    })
}

fn has_action_verb(lower: &str) -> bool {
    let folded = fold_vietnamese_ascii(lower);
    ACTION_VERBS_FOR_APP
        .iter()
        .any(|v| contains_whole_word(lower, v) || contains_whole_word(&folded, v))
}

fn has_explicit_no_file_intent(lower: &str) -> bool {
    const NEGATIVE_FILE_HINTS: &[&str] = &[
        "không cần file",
        "khong can file",
        "không tạo file",
        "khong tao file",
        "không xuất file",
        "khong xuat file",
        "không cần tệp",
        "khong can tep",
        "trả lời trực tiếp",
        "tra loi truc tiep",
        "chỉ trả lời",
        "chi tra loi",
        "direct text",
        "no file",
    ];
    let folded = fold_vietnamese_ascii(lower);
    NEGATIVE_FILE_HINTS
        .iter()
        .any(|h| contains_whole_word(lower, h) || contains_whole_word(&folded, h))
}

fn is_pure_text_clause(lower: &str) -> bool {
    if lower.trim().is_empty() {
        return true;
    }
    if is_web_research_query(lower) {
        return false;
    }
    let folded = fold_vietnamese_ascii(lower);
    if has_explicit_no_file_intent(lower) && !has_explicit_file_or_app_output_intent(lower) {
        return true;
    }
    if is_knowledge_qa_query(lower)
        && !has_action_verb(lower)
        && !has_explicit_file_or_app_output_intent(lower)
    {
        return true;
    }
    if is_knowledge_qa_query(lower)
        && !contains_whole_word(&folded, "xuat")
        && !contains_whole_word(&folded, "luu")
        && !contains_whole_word(&folded, "tao")
        && !contains_whole_word(&folded, "lap")
        && !contains_whole_word(&folded, "soan")
        && !contains_whole_word(&folded, "ve")
        && !contains_whole_word(&folded, "export")
        && !contains_whole_word(&folded, "save")
        && !contains_whole_word(&folded, "create")
    {
        return true;
    }
    let creative_hit = CREATIVE_TEXT_ONLY_HINTS
        .iter()
        .any(|h| contains_whole_word(lower, h) || contains_whole_word(&folded, h));
    creative_hit && !has_explicit_file_or_app_output_intent(lower)
}

fn has_explicit_non_word_file_target(lower: &str, folded: &str) -> bool {
    const NON_WORD_TARGETS: &[&str] = &[
        "photocraft",
        "photoshop",
        "photo",
        "image",
        "picture",
        "illustration",
        "poster",
        "infographic",
        "cau doi",
        "thiep",
        "tranh",
        "file anh",
        "tep anh",
        "hinh anh",
        "tao anh",
        "xuat anh",
        "luu anh",
        "png",
        ".png",
        "jpg",
        ".jpg",
        "jpeg",
        ".jpeg",
        "webp",
        "svg",
        ".svg",
        "txt",
        ".txt",
        "md",
        ".md",
        "markdown",
        "html",
        ".html",
        "json",
        ".json",
        "yaml",
        ".yaml",
        "yml",
        ".yml",
        "xml",
        ".xml",
        "csv",
        ".csv",
        "xlsx",
        "xls",
        "excel",
        "grid",
        "gridcraft",
        "pptx",
        "ppt",
        "slide",
        "slides",
        "deck",
        "deckcraft",
        "powerpoint",
        "pdf",
        "pdfcraft",
        "cad",
        "cadcraft",
        "dwg",
        "dxf",
        "fig",
        "figcraft",
        "figma",
        "film",
        "filmcraft",
        "mp4",
        "mov",
        "mkv",
        "webm",
        "fcproj",
        "srt",
        "vtt",
        "effectcraft",
        "vfx",
        "ecproj",
        "aep",
        "lottie",
        "vector",
        "vectorcraft",
        "solid",
        "solidcraft",
        "mail",
        "mailcraft",
        "email",
        "note",
        "notecraft",
        "bieu do",
        "so do",
        "chart",
        "diagram",
    ];
    contains_keyword(lower, "ảnh")
        || NON_WORD_TARGETS
            .iter()
            .any(|kw| contains_keyword(lower, kw) || contains_keyword(folded, kw))
}

fn clause_matches_server(lower: &str, server: &str) -> bool {
    let folded = fold_vietnamese_ascii(lower);
    match server {
        "photo" => {
            const PHOTO_STRONG: &[&str] = &[
                "hinh anh",
                "chinh anh",
                "sua anh",
                "cat anh",
                "tao anh",
                "xuat anh",
                "luu anh",
                "file anh",
                "tep anh",
                "dong dau anh",
                "cau doi",
                "thiep",
                "tranh",
                "poster",
                "photo",
                "photocraft",
                "photoshop",
                "image",
                "picture",
                "illustration",
                "png",
                "jpg",
                "jpeg",
                "webp",
                "resize",
                "crop",
                "watermark",
                "remove background",
            ];
            let is_video_context = ["video", "film", "clip", "mp4", "mov", "vfx", "green screen", "chroma key"]
                .iter()
                .any(|kw| contains_keyword(&folded, kw));
            let photo_color_or_bg = !is_video_context
                && (contains_keyword(&folded, "tach nen")
                    || contains_keyword(&folded, "chinh mau"));
            contains_keyword(lower, "ảnh")
                || photo_color_or_bg
                || PHOTO_STRONG
                    .iter()
                    .any(|kw| contains_keyword(&folded, kw))
        }
        "grid" => {
            const GRID_STRONG: &[&str] = &[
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
                "lập bảng",
                "lap bang",
                "tạo bảng",
                "tao bang",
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
                "báo giá",
                "bao gia",
                "dự toán",
                "du toan",
            ];
            GRID_STRONG.iter().any(|kw| contains_keyword(lower, kw))
        }
        "word" => {
            const WORD_EXPLICIT: &[&str] = &["word", "wordcraft", "docx", "doc", "odt", "rtf"];
            if WORD_EXPLICIT.iter().any(|kw| contains_keyword(lower, kw)) {
                return true;
            }
            if has_explicit_non_word_file_target(lower, &folded) {
                return false;
            }
            const WORD_DELIVERABLES: &[&str] = &[
                "bao cao",
                "van ban",
                "hop dong",
                "cong van",
                "bien ban",
                "to trinh",
                "de xuat",
                "thuyet minh",
                "report",
                "document",
                "contract",
                "proposal",
                "memo",
            ];
            let has_deliverable = WORD_DELIVERABLES
                .iter()
                .any(|kw| contains_keyword(&folded, kw));
            let has_file_target = contains_whole_word(&folded, "file")
                || contains_whole_word(&folded, "tep")
                || contains_whole_word(&folded, "luu")
                || contains_whole_word(&folded, "xuat")
                || contains_whole_word(&folded, "save")
                || contains_whole_word(&folded, "export");
            (has_deliverable && has_action_verb(lower) && !is_pure_text_clause(lower))
                || (has_file_target
                    && !is_pure_text_clause(lower)
                    && (contains_whole_word(&folded, "bai tho") || contains_whole_word(&folded, "poem")))
        }
        "note" => {
            const NOTE_STRONG: &[&str] = &[
                "notecraft",
                "ghi chu hop",
                "bien ban hop",
                "tom tat cuoc hop",
                "meeting notes",
                "action items",
                "so tay",
                "nhat ky",
                "tao ghi chu",
                "luu ghi chu",
                "checklist",
            ];
            NOTE_STRONG.iter().any(|kw| contains_keyword(&folded, kw))
                || (contains_whole_word(&folded, "note")
                    && (has_action_verb(lower) || has_explicit_file_or_app_output_intent(lower)))
        }
        "film" => {
            const FILM_STRONG: &[&str] = &[
                "film",
                "filmcraft",
                "video",
                "mp4",
                "mov",
                "mkv",
                "webm",
                "fcproj",
                "fcgt",
                "lumetri",
                "srt",
                "vtt",
                "phu de",
                "subtitle",
                "subtitles",
                "storyboard",
                "phan canh",
                "kich ban video",
                "cat video",
                "cat ghep",
                "ghep video",
                "ghep cac video",
                "noi video",
                "dung video",
                "chinh sua film",
                "chinh sua video",
                "them chuyen canh",
                "chinh mau video",
                "them phu de",
                "xuat mp4",
                "timeline video",
                "teaser",
                "trailer",
            ];
            FILM_STRONG.iter().any(|kw| contains_keyword(&folded, kw))
        }
        "effect" => {
            // Deliberately avoid bare "effect" / "hieu ung" so DeckCraft slides & PhotoCraft filters
            // never falsely activate EffectCraft.
            const EFFECT_STRONG: &[&str] = &[
                "effectcraft",
                "vfx",
                "motion graphics",
                "keyframe",
                "compositing",
                "chroma key",
                "green screen",
                "xoa phong",
                "tach nen video",
                "ky xao",
                "do hoa chuyen dong",
                "intro chuyen dong",
                "glow",
                "particle",
                "track matte",
                "mask",
                "roto",
                "precomp",
                "ecproj",
                "ecprojx",
                "ectemplate",
                "aep",
                "aepx",
                "lottie",
                "after effects",
                "aftereffects",
                "on dinh khung hinh",
                "stabilize",
            ];
            EFFECT_STRONG.iter().any(|kw| contains_keyword(&folded, kw))
        }
        "cad" => {
            if has_arch_floorplan_signal(lower) || has_engineering_drawing_signal(lower) {
                return true;
            }
            if let Some((_, keywords)) = KEYWORD_RULES.iter().find(|(srv, _)| *srv == "cad") {
                keywords.iter().any(|kw| contains_keyword(lower, kw))
            } else {
                false
            }
        }
        "solid" => {
            if is_explicit_2d_only_request(lower) {
                return false;
            }
            if let Some((_, keywords)) = KEYWORD_RULES.iter().find(|(srv, _)| *srv == "solid") {
                keywords.iter().any(|kw| contains_keyword(lower, kw))
            } else {
                false
            }
        }
        _ => {
            if let Some((_, keywords)) = KEYWORD_RULES.iter().find(|(srv, _)| *srv == server) {
                keywords.iter().any(|kw| contains_keyword(lower, kw))
                    || (server == "mail" && contains_mail_thu_word(lower))
            } else {
                false
            }
        }
    }
}

fn match_clause_servers(
    clause: &str,
    configured: &BTreeMap<String, McpServerConfig>,
) -> Vec<String> {
    let lower = clause.to_lowercase();
    let folded = fold_vietnamese_ascii(&lower);
    if is_pure_text_clause(&lower) {
        return Vec::new();
    }

    let mut matched = Vec::new();
    let mut seen = BTreeSet::new();

    for (server, _) in KEYWORD_RULES {
        if configured.get(*server).is_some_and(|s| s.enabled)
            && clause_matches_server(&lower, server)
            && seen.insert((*server).to_string())
        {
            matched.push((*server).to_string());
        }
    }

    if is_web_research_query(&lower) && seen.insert("research".to_string()) {
        matched.push("research".to_string());
    }

    // Check explicit `word` fallback only when clause asks to write/save a generic file
    // without naming another explicit file format (image, txt/md/html/json/svg, etc.).
    if matched.is_empty()
        && !has_explicit_non_word_file_target(&lower, &folded)
        && (contains_whole_word(&folded, "file") || contains_whole_word(&folded, "tep"))
        && (contains_whole_word(&folded, "soan")
            || contains_whole_word(&folded, "viet")
            || contains_whole_word(&folded, "luu")
            || contains_whole_word(&folded, "xuat")
            || contains_whole_word(&folded, "tao"))
        && configured.get("word").is_some_and(|s| s.enabled)
        && seen.insert("word".to_string())
    {
        matched.push("word".to_string());
    }

    // Explicit Control Board / task tracking request.
    if (contains_whole_word(&lower, "control board")
        || contains_whole_word(&lower, "board")
        || contains_whole_word(&lower, "tạo task")
        || contains_whole_word(&lower, "tao task")
        || contains_whole_word(&lower, "đầu việc")
        || contains_whole_word(&lower, "dau viec")
        || contains_whole_word(&lower, "giao việc")
        || contains_whole_word(&lower, "giao viec"))
        && seen.insert("board".to_string())
    {
        matched.push("board".to_string());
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
                matched.push(name);
            }
        }
    } else if has_generic_business_intent(&lower) {
        for (name, srv) in configured {
            if srv.is_business && srv.enabled && seen.insert(name.clone()) {
                matched.push(name.clone());
            }
        }
    }

    if matched.len() > 2 {
        matched.truncate(2);
    }
    matched
}

#[derive(Debug, Clone)]
struct RawClause {
    text: String,
    depends_on_prev: bool,
}

fn lowercase_with_orig_offsets(s: &str) -> (String, Vec<usize>) {
    let mut lower = String::with_capacity(s.len());
    let mut byte_map = Vec::with_capacity(s.len() + 1);
    for (orig_idx, ch) in s.char_indices() {
        for lc in ch.to_lowercase() {
            let start = lower.len();
            lower.push(lc);
            for _ in start..lower.len() {
                byte_map.push(orig_idx);
            }
        }
    }
    byte_map.push(s.len());
    (lower, byte_map)
}

fn find_next_step_delimiter(s: &str) -> Option<(usize, usize, bool)> {
    // Returns (orig_byte_start, orig_byte_end_of_consumed_delimiter, depends_on_prev).
    let (lower, byte_map) = lowercase_with_orig_offsets(s);
    let mut best: Option<(usize, usize, bool)> = None;

    let mut consider_orig = |orig_start: usize, orig_end: usize, depends: bool| {
        if orig_start == 0 {
            return;
        }
        match best {
            Some((b_start, _, _)) if orig_start >= b_start => {}
            _ => best = Some((orig_start, orig_end, depends)),
        }
    };

    for arrow in ["->", "→"] {
        if let Some(pos) = s.find(arrow) {
            consider_orig(pos, pos + arrow.len(), true);
        }
    }

    // Sequential phrases that are fully consumed.
    for (phrase, depends) in [
        ("sau đó", true),
        ("sau do", true),
        ("tiếp theo", true),
        ("tiep theo", true),
        ("đồng thời", false),
        ("dong thoi", false),
        ("and then", true),
        ("rồi", true),
        ("roi", true),
    ] {
        for (pos, _) in lower.match_indices(phrase) {
            let end = pos + phrase.len();
            let left_ok = pos == 0
                || !lower[..pos]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric());
            let right_ok = lower[end..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric());
            if left_ok && right_ok && pos > 0 {
                let orig_start = byte_map[pos];
                let orig_end = byte_map[end];
                consider_orig(orig_start, orig_end, depends);
                break;
            }
        }
    }

    // Multi-deliverable connectors: consume only the leading "và " / "va " / "and " and keep the verb.
    for (prefix, keep_offset) in [
        ("và xuất sang", "và ".len()),
        ("va xuat sang", "va ".len()),
        ("và xuất ra", "và ".len()),
        ("va xuat ra", "va ".len()),
        ("và trình bày thành", "và ".len()),
        ("va trinh bay thanh", "va ".len()),
        ("và tạo slide", "và ".len()),
        ("va tao slide", "va ".len()),
        ("và lập bảng", "và ".len()),
        ("va lap bang", "va ".len()),
        ("và chuyển sang", "và ".len()),
        ("va chuyen sang", "va ".len()),
        ("và tạo file", "và ".len()),
        ("va tao file", "va ".len()),
        ("và tạo ảnh", "và ".len()),
        ("va tao anh", "va ".len()),
        ("và lưu", "và ".len()),
        ("va luu", "va ".len()),
        ("và vẽ", "và ".len()),
        ("va ve", "va ".len()),
        ("và viết file", "và ".len()),
        ("va viet file", "va ".len()),
        ("and save", "and ".len()),
        ("and create", "and ".len()),
        ("and export", "and ".len()),
        ("and generate", "and ".len()),
        ("and draw", "and ".len()),
    ] {
        for (pos, _) in lower.match_indices(prefix) {
            let end = pos + prefix.len();
            let left_ok = pos == 0
                || !lower[..pos]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric());
            let right_ok = lower[end..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric());
            if left_ok && right_ok && pos > 0 {
                let orig_start = byte_map[pos];
                let orig_end = byte_map[pos + keep_offset];
                consider_orig(orig_start, orig_end, true);
                break;
            }
        }
    }

    // "Bước 2:", "Step 2." markers.
    for prefix in ["bước ", "buoc ", "step "] {
        for (pos, _) in lower.match_indices(prefix) {
            let left_ok = pos == 0
                || !lower[..pos]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric());
            if !left_ok || pos == 0 {
                continue;
            }
            let after = &lower[pos + prefix.len()..];
            let digits_len = after.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits_len > 0 {
                let mut end = pos + prefix.len() + digits_len;
                while end < lower.len()
                    && matches!(lower.as_bytes()[end], b':' | b'.' | b')' | b' ')
                {
                    end += 1;
                }
                let orig_start = byte_map[pos];
                let orig_end = byte_map[end];
                consider_orig(orig_start, orig_end, true);
                break;
            }
        }
    }

    // Numbered step markers like "1. ", "2. ", "1) ", "2) " (never inside a decimal number).
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let left_ok = i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b';';
            if left_ok {
                let mut j = i;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j < bytes.len()
                    && (bytes[j] == b'.' || bytes[j] == b')')
                    && j + 1 < bytes.len()
                    && bytes[j + 1].is_ascii_whitespace()
                    && i > 0
                {
                    consider_orig(i, j + 1, true);
                    break;
                }
            }
        }
        i += 1;
    }

    best
}

fn strip_leading_step_marker(s: &str) -> &str {
    let trimmed = s.trim();
    let bytes = trimmed.as_bytes();
    let mut j = 0;
    while j < bytes.len() && bytes[j].is_ascii_digit() {
        j += 1;
    }
    if j > 0
        && j < bytes.len()
        && (bytes[j] == b'.' || bytes[j] == b')')
        && j + 1 < bytes.len()
        && bytes[j + 1].is_ascii_whitespace()
    {
        return trimmed[j + 1..].trim();
    }
    let lower = trimmed.to_lowercase();
    for prefix in ["bước ", "buoc ", "step "] {
        if lower.starts_with(prefix) {
            let rest = &trimmed[prefix.len()..];
            let mut k = 0;
            while k < rest.len() && rest.as_bytes()[k].is_ascii_digit() {
                k += 1;
            }
            if k > 0 {
                let after = rest[k..].trim_start_matches([':', '.', ')', ' ']);
                if !after.is_empty() {
                    return after.trim();
                }
            }
        }
    }
    trimmed
}

fn split_prompt_into_clauses(prompt: &str) -> Vec<RawClause> {
    let mut clauses = Vec::new();
    let mut rest = prompt.trim();
    let mut next_depends = false;

    while !rest.is_empty() {
        if let Some((start, consume_end, sep_depends)) = find_next_step_delimiter(rest) {
            let head = strip_leading_step_marker(rest[..start].trim_matches(|c: char| {
                c.is_whitespace() || matches!(c, ',' | ';')
            }));
            if !head.is_empty() {
                clauses.push(RawClause {
                    text: head.to_string(),
                    depends_on_prev: next_depends,
                });
                next_depends = sep_depends;
            }
            rest = rest[consume_end..].trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, ',' | ';')
            });
        } else {
            let tail = strip_leading_step_marker(rest.trim_matches(|c: char| {
                c.is_whitespace() || matches!(c, ',' | ';')
            }));
            if !tail.is_empty() {
                clauses.push(RawClause {
                    text: tail.to_string(),
                    depends_on_prev: next_depends,
                });
            }
            break;
        }
    }

    clauses
}

fn refine_multi_server_clauses(
    clauses: Vec<RawClause>,
    configured: &BTreeMap<String, McpServerConfig>,
) -> Vec<RawClause> {
    let mut out = Vec::new();
    for clause in clauses {
        let servers = match_clause_servers(&clause.text, configured);
        if servers.len() >= 2 {
            let mut sub_split: Option<Vec<RawClause>> = None;
            for sep in [" và ", " and ", ";", ","] {
                let parts: Vec<&str> = clause
                    .text
                    .split(sep)
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .collect();
                if parts.len() >= 2 {
                    let part_servers: Vec<Vec<String>> = parts
                        .iter()
                        .map(|p| match_clause_servers(p, configured))
                        .collect();
                    let valid_non_empty = part_servers.iter().filter(|s| !s.is_empty()).count();
                    let distinct_sets: BTreeSet<Vec<String>> =
                        part_servers.iter().filter(|s| !s.is_empty()).cloned().collect();
                    if valid_non_empty >= 2 && distinct_sets.len() >= 2 {
                        let mut refined = Vec::new();
                        for (idx, p) in parts.into_iter().enumerate() {
                            refined.push(RawClause {
                                text: p.to_string(),
                                depends_on_prev: if idx == 0 {
                                    clause.depends_on_prev
                                } else {
                                    true
                                },
                            });
                        }
                        sub_split = Some(refined);
                        break;
                    }
                }
            }
            if let Some(refined) = sub_split {
                out.extend(refined);
                continue;
            }
        }
        out.push(clause);
    }
    out
}

fn is_save_or_export_clause(clause: &str) -> bool {
    let folded = fold_vietnamese_ascii(clause.trim());
    const PREFIXES: &[&str] = &[
        "luu",
        "xuat",
        "chuyen",
        "trinh bay",
        "tao",
        "ve",
        "the hien",
        "save",
        "export",
        "convert",
        "create",
        "generate",
        "make",
        "render",
        "draw",
    ];
    PREFIXES
        .iter()
        .any(|p| folded.starts_with(p) && contains_whole_word(&folded, p))
}

fn make_step_title(text: &str, index: usize) -> String {
    let clean: String = text
        .lines()
        .next()
        .unwrap_or(text)
        .trim()
        .chars()
        .take(48)
        .collect();
    if clean.is_empty() {
        format!("Bước {index}")
    } else {
        clean
    }
}

pub fn decompose_user_request(
    prompt: &str,
    input_path: Option<&Path>,
    configured: &BTreeMap<String, McpServerConfig>,
) -> RequestPlan {
    let trimmed = prompt.trim();
    let input_server = input_path.and_then(|inp| {
        let (_, _, _, srv_opt) = classify_artifact(inp);
        srv_opt
            .filter(|srv| configured.get(*srv).is_some_and(|s| s.enabled))
            .map(str::to_string)
    });

    if trimmed.is_empty() && input_path.is_none() {
        return RequestPlan {
            mode: RequestMode::DirectText,
            steps: Vec::new(),
            required_servers: Vec::new(),
        };
    }

    let initial_clauses = split_prompt_into_clauses(trimmed);
    let clauses = refine_multi_server_clauses(initial_clauses, configured);

    // Pair each clause with its matched servers, merging a leading pure-text drafting clause
    // into the immediate next save/export/create clause (e.g. "Soạn bài thơ và tạo file ảnh").
    let mut paired: Vec<(RawClause, Vec<String>)> = Vec::new();
    for clause in clauses {
        let servers = match_clause_servers(&clause.text, configured);
        if let Some((prev_clause, prev_servers)) = paired.last_mut()
            && prev_servers.is_empty()
            && !servers.is_empty()
            && is_save_or_export_clause(&clause.text)
        {
            prev_clause.text = format!("{} -> {}", prev_clause.text, clause.text);
            *prev_servers = servers;
            continue;
        }
        paired.push((clause, servers));
    }

    // Attach `input_path` server on step 1 if attached.
    if let Some(ref inp_srv) = input_server {
        if let Some((_, first_servers)) = paired.first_mut() {
            if !first_servers.contains(inp_srv) {
                first_servers.insert(0, inp_srv.clone());
                if first_servers.len() > 2 {
                    first_servers.truncate(2);
                }
            }
        } else {
            paired.push((
                RawClause {
                    text: trimmed.to_string(),
                    depends_on_prev: false,
                },
                vec![inp_srv.clone()],
            ));
        }
    }

    let active_clause_count = paired.iter().filter(|(_, s)| !s.is_empty()).count();
    if active_clause_count == 0 {
        let lower = trimmed.to_lowercase();
        let needs_builtin = input_path.is_some()
            || (!has_explicit_no_file_intent(&lower)
                && has_explicit_file_or_app_output_intent(&lower));
        if needs_builtin {
            let objective = if trimmed.is_empty() {
                "Inspect and process attached workspace file".to_string()
            } else {
                trimmed.to_string()
            };
            let builtin_srv = vec![BUILTIN_WORKSPACE_SERVER.to_string()];
            return RequestPlan {
                mode: RequestMode::WorkspaceBuiltin,
                steps: vec![DecomposedStep {
                    index: 1,
                    title: make_step_title(&objective, 1),
                    objective,
                    servers: builtin_srv.clone(),
                    depends_on_prev: false,
                }],
                required_servers: builtin_srv,
            };
        }
        return RequestPlan {
            mode: RequestMode::DirectText,
            steps: Vec::new(),
            required_servers: Vec::new(),
        };
    }

    let mut steps = Vec::new();
    let mut required_servers = Vec::new();
    let mut seen_servers = BTreeSet::new();

    if paired.len() == 1 {
        if let Some((clause, servers)) = paired.into_iter().next() {
            for s in &servers {
                if seen_servers.insert(s.clone()) {
                    required_servers.push(s.clone());
                }
            }
            steps.push(DecomposedStep {
                index: 1,
                title: make_step_title(&clause.text, 1),
                objective: clause.text,
                servers,
                depends_on_prev: false,
            });
        }
        return RequestPlan {
            mode: RequestMode::SingleStep,
            steps,
            required_servers,
        };
    }

    for (idx, (clause, servers)) in paired.into_iter().enumerate() {
        let step_index = idx + 1;
        for s in &servers {
            if seen_servers.insert(s.clone()) {
                required_servers.push(s.clone());
            }
        }
        steps.push(DecomposedStep {
            index: step_index,
            title: make_step_title(&clause.text, step_index),
            objective: clause.text,
            servers,
            depends_on_prev: idx > 0 && clause.depends_on_prev,
        });
    }

    let mode = if steps.len() > 1 {
        RequestMode::MultiStep
    } else {
        RequestMode::SingleStep
    };

    RequestPlan {
        mode,
        steps,
        required_servers,
    }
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

        let mut cfg_with_zalo = cfg.clone();
        cfg_with_zalo.insert(
            "zalo".to_string(),
            McpServerConfig::stdio("ctdozlite", vec!["--mcp".into()]),
        );
        for prompt in [
            "Đọc zalo và tổng hợp việc zalo hôm nay",
            "Kiểm tra tin zalo chưa đọc giúp tôi",
            "Xem zalo chưa đọc",
            "Phân công zalo cho nhóm dự án",
            "Assign task zalo from unread chats",
            "Run zalo triage and list action items",
        ] {
            let routed = route_chat_servers(prompt, &[], &cfg_with_zalo);
            assert!(
                routed.contains(&"zalo".to_string()),
                "expected `zalo` for `{prompt}`, got {routed:?}"
            );
            assert!(
                routed.contains(&"board".to_string()),
                "expected `board` for `{prompt}`, got {routed:?}"
            );
        }

        for mail_prompt in [
            "Kiểm tra tin chưa đọc trong hộp thư email",
            "Kiểm tra tin nhắn chưa đọc trên gmail",
        ] {
            let routed = route_chat_servers(mail_prompt, &[], &cfg_with_zalo);
            assert!(
                routed.contains(&"mail".to_string()),
                "expected `mail` for `{mail_prompt}`, got {routed:?}"
            );
            assert!(
                !routed.contains(&"zalo".to_string()),
                "unread email prompt `{mail_prompt}` must not co-route to `zalo`, got {routed:?}"
            );
        }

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

    #[test]
    fn decompose_pure_poem_and_qa_to_direct_text_with_zero_servers() {
        let cfg = configured_all();

        let poem = decompose_user_request("soạn một bài thơ chúc mừng năm mới", None, &cfg);
        assert_eq!(poem.mode, RequestMode::DirectText);
        assert!(
            poem.required_servers.is_empty(),
            "expected 0 servers, got {:?}",
            poem.required_servers
        );
        assert!(poem.steps.is_empty());

        let qa = decompose_user_request("Tra cứu quy định nghỉ phép là gì?", None, &cfg);
        assert_eq!(qa.mode, RequestMode::DirectText);
        assert!(qa.required_servers.is_empty());

        let single = decompose_user_request("Lập bảng báo giá chi tiết bằng Excel", None, &cfg);
        assert_eq!(single.mode, RequestMode::SingleStep);
        assert_eq!(single.steps.len(), 1);
        assert_eq!(single.steps[0].servers, vec!["grid".to_string()]);
        assert_eq!(single.required_servers, vec!["grid".to_string()]);
    }

    #[test]
    fn decompose_poem_docx_and_pptx_into_separate_word_and_deck_steps() {
        let cfg = configured_all();

        let plan = decompose_user_request(
            "Soạn bài thơ chúc mừng năm mới lưu file docx rồi tạo slide pptx",
            None,
            &cfg,
        );
        assert_eq!(plan.mode, RequestMode::MultiStep);
        assert_eq!(plan.steps.len(), 2);
        assert_eq!(plan.steps[0].index, 1);
        assert_eq!(plan.steps[0].servers, vec!["word".to_string()]);
        assert!(!plan.steps[0].depends_on_prev);
        assert_eq!(plan.steps[1].index, 2);
        assert_eq!(plan.steps[1].servers, vec!["deck".to_string()]);
        assert!(plan.steps[1].depends_on_prev);
        assert_eq!(
            plan.required_servers,
            vec!["word".to_string(), "deck".to_string()]
        );

        let parallel_or_export = decompose_user_request(
            "Soạn bài thơ chúc mừng năm mới xuất ra Word và trình bày thành slide PowerPoint",
            None,
            &cfg,
        );
        assert_eq!(parallel_or_export.mode, RequestMode::MultiStep);
        assert!(
            parallel_or_export
                .steps
                .iter()
                .any(|s| s.servers == vec!["word".to_string()])
        );
        assert!(
            parallel_or_export
                .steps
                .iter()
                .any(|s| s.servers == vec!["deck".to_string()])
        );
        assert!(
            parallel_or_export
                .steps
                .iter()
                .all(|s| !(s.servers.contains(&"word".to_string())
                    && s.servers.contains(&"deck".to_string())))
        );
    }

    #[test]
    fn decompose_pdf_grid_word_into_three_ordered_steps() {
        let cfg = configured_all();

        let plan = decompose_user_request(
            "Trích xuất dữ liệu hóa đơn -> lập bảng tính Excel -> xuất báo cáo Word",
            Some(Path::new("D:/tmp/hoa_don.pdf")),
            &cfg,
        );
        assert_eq!(plan.mode, RequestMode::MultiStep);
        assert_eq!(plan.steps.len(), 3);
        assert_eq!(plan.steps[0].index, 1);
        assert_eq!(plan.steps[0].servers, vec!["pdf".to_string()]);
        assert!(!plan.steps[0].depends_on_prev);
        assert_eq!(plan.steps[1].index, 2);
        assert_eq!(plan.steps[1].servers, vec!["grid".to_string()]);
        assert!(plan.steps[1].depends_on_prev);
        assert_eq!(plan.steps[2].index, 3);
        assert_eq!(plan.steps[2].servers, vec!["word".to_string()]);
        assert!(plan.steps[2].depends_on_prev);
        assert_eq!(
            plan.required_servers,
            vec!["pdf".to_string(), "grid".to_string(), "word".to_string()]
        );

        let numbered = decompose_user_request(
            "1. Trích xuất PDF 2. Lập bảng Excel 3. Tạo báo cáo Word",
            None,
            &cfg,
        );
        assert_eq!(numbered.mode, RequestMode::MultiStep);
        assert_eq!(numbered.steps.len(), 3);
        assert_eq!(numbered.steps[0].servers, vec!["pdf".to_string()]);
        assert_eq!(numbered.steps[1].servers, vec!["grid".to_string()]);
        assert_eq!(numbered.steps[2].servers, vec!["word".to_string()]);
    }

    #[test]
    fn decompose_three_modes_poem_photo_and_zero_mcp_oob() {
        let all = configured_all();
        let empty: BTreeMap<String, McpServerConfig> = BTreeMap::new();

        // 1. Live prompt: poem + PhotoCraft image must route ONLY to ["photo"] (NOT ["photo", "word"]).
        let live_prompt = "soạn một bài thơ thất ngôn bát cú đúng niêm luật để chúc mừng năm mới âm lịch 2027, thể hiện bài thơ trên một file ảnh (photocraft) full hd lấy cảm hứng từ câu đối ngày tết.";
        let live_plan = decompose_user_request(live_prompt, None, &all);
        assert_eq!(live_plan.mode, RequestMode::SingleStep);
        assert_eq!(live_plan.required_servers, vec!["photo".to_string()]);
        assert_eq!(live_plan.steps.len(), 1);
        assert_eq!(live_plan.steps[0].servers, vec!["photo".to_string()]);

        // 2. Compound "soạn một bài thơ và tạo file ảnh" merges into 1 photo step when photo configured.
        let poem_img = decompose_user_request("soạn một bài thơ và tạo file ảnh", None, &all);
        assert_eq!(poem_img.mode, RequestMode::SingleStep);
        assert_eq!(poem_img.required_servers, vec!["photo".to_string()]);
        assert_eq!(poem_img.steps.len(), 1);

        // 3. Same prompt with ZERO MCP servers configured -> WorkspaceBuiltin (NOT DirectText!).
        let oob_img = decompose_user_request("soạn một bài thơ và tạo file ảnh", None, &empty);
        assert_eq!(oob_img.mode, RequestMode::WorkspaceBuiltin);
        assert_eq!(oob_img.required_servers, vec!["builtin".to_string()]);
        assert_eq!(oob_img.steps.len(), 1);

        // 4. Plain text / HTML / JSON / SVG file output with ZERO MCP -> WorkspaceBuiltin.
        let save_txt = decompose_user_request("soạn bài thơ rồi lưu file txt", None, &all);
        assert_eq!(save_txt.mode, RequestMode::WorkspaceBuiltin);
        assert_eq!(save_txt.required_servers, vec!["builtin".to_string()]);

        let html_page = decompose_user_request("tạo file html giới thiệu công ty", None, &empty);
        assert_eq!(html_page.mode, RequestMode::WorkspaceBuiltin);

        // 5. Attached file without matching MCP server -> WorkspaceBuiltin (never DirectText!).
        let attached_txt = decompose_user_request(
            "tóm tắt file đính kèm giúp tôi",
            Some(Path::new("D:/tmp/notes.txt")),
            &all,
        );
        assert_eq!(attached_txt.mode, RequestMode::WorkspaceBuiltin);
        assert_eq!(attached_txt.required_servers, vec!["builtin".to_string()]);

        let attached_docx_oob = decompose_user_request(
            "tóm tắt tài liệu này",
            Some(Path::new("D:/tmp/report.docx")),
            &empty,
        );
        assert_eq!(attached_docx_oob.mode, RequestMode::WorkspaceBuiltin);

        // 6. Pure chat / brainstorm / translate / poem without file -> DirectText with 0 servers.
        for pure in [
            "write a short poem about spring",
            "brainstorm 5 marketing slogans",
            "dịch đoạn này sang tiếng Anh giúp tôi",
            "lên ý tưởng tổ chức sự kiện cuối năm",
        ] {
            let p = decompose_user_request(pure, None, &all);
            assert_eq!(p.mode, RequestMode::DirectText, "expected DirectText for `{pure}`");
            assert!(p.required_servers.is_empty());
        }

        // 7. Standalone & multi-step web research queries route to `research` (not DirectText).
        let web_only = decompose_user_request("Tìm kiếm trên mạng giá vàng hôm nay", None, &all);
        assert_eq!(web_only.mode, RequestMode::SingleStep);
        assert_eq!(web_only.required_servers, vec!["research".to_string()]);

        let web_then_word = decompose_user_request(
            "Tra cứu online tin tức mới nhất về AI rồi xuất báo cáo Word",
            None,
            &all,
        );
        assert_eq!(web_then_word.mode, RequestMode::MultiStep);
        assert_eq!(
            web_then_word.required_servers,
            vec!["research".to_string(), "word".to_string()]
        );

        // 8. Natural search / synthesis / claim-verification prompts route to `research`
        // even with zero configured MCP servers or search API keys.
        for research_prompt in [
            "Search for information about Rust async runtimes, synthesize findings, and verify claims",
            "Research Rust async runtimes",
            "Nghiên cứu AI agent",
            "Run research on quantum computing",
            "Tìm kiếm thông tin về thị trường bán dẫn và kiểm chứng số liệu",
            "Fact-check whether global renewable capacity doubled since 2020",
            "Tổng hợp thông tin và xác minh nguồn về giá dầu thế giới",
        ] {
            let p = decompose_user_request(research_prompt, None, &empty);
            assert_ne!(
                p.mode,
                RequestMode::DirectText,
                "expected research routing for `{research_prompt}`"
            );
            assert!(
                p.required_servers.contains(&"research".to_string()),
                "expected `research` in required_servers for `{research_prompt}`, got {:?}",
                p.required_servers
            );
        }

        // Local codebase/file searches must NOT route to web research.
        let local_search = decompose_user_request(
            "Tìm kiếm thông tin hàm main trong codebase",
            None,
            &empty,
        );
        assert!(!local_search.required_servers.contains(&"research".to_string()));
    }

    #[test]
    fn film_and_effect_routing_single_dual_and_slide_photo_negatives() {
        let mut all = BTreeMap::new();
        for s in ["word", "grid", "deck", "pdf", "cad", "photo", "vector", "fig", "film", "effect"] {
            all.insert(s.to_string(), McpServerConfig::stdio(s, vec![]));
        }

        // Single-app FilmCraft requests
        for prompt in [
            "chỉnh sửa film và xuất mp4",
            "ghép các video intro và thêm chuyển cảnh",
            "chỉnh màu video bằng lumetri và thêm phụ đề srt",
        ] {
            let p = decompose_user_request(prompt, None, &all);
            assert!(
                p.required_servers.contains(&"film".to_string()),
                "expected `film` for `{prompt}`, got {:?}",
                p.required_servers
            );
            assert!(
                !p.required_servers.contains(&"effect".to_string()),
                "did not expect `effect` for film-only `{prompt}`, got {:?}",
                p.required_servers
            );
        }

        // Single-app EffectCraft requests
        for prompt in [
            "Add glow and particle VFX compositing in comp.ecproj",
            "Tạo đồ họa chuyển động intro chuyển động với keyframe và track matte",
            "Xóa phông green screen và ổn định khung hình",
        ] {
            let p = decompose_user_request(prompt, None, &all);
            assert!(
                p.required_servers.contains(&"effect".to_string()),
                "expected `effect` for `{prompt}`, got {:?}",
                p.required_servers
            );
        }

        // Dual-app combined FilmCraft + EffectCraft request
        let combined = decompose_user_request(
            "chỉnh sửa film, thêm hiệu ứng VFX, bổ sung chi tiết, ghép các video",
            None,
            &all,
        );
        assert!(
            combined.required_servers.contains(&"film".to_string())
                && combined.required_servers.contains(&"effect".to_string()),
            "expected BOTH `film` and `effect`, got {:?}",
            combined.required_servers
        );

        // Video chroma key should route to `effect` (not stolen by `photo`)
        let bg_video = decompose_user_request("tách nền video xanh lá", None, &all);
        assert!(bg_video.required_servers.contains(&"effect".to_string()));
        assert!(!bg_video.required_servers.contains(&"photo".to_string()));

        // Negative: bare Vietnamese "hiệu ứng" on slide / photo must NOT activate `effect`
        let slide_fx = decompose_user_request("Tạo slide thuyết trình có hiệu ứng slide mượt mà", None, &all);
        assert!(slide_fx.required_servers.contains(&"deck".to_string()));
        assert!(
            !slide_fx.required_servers.contains(&"effect".to_string()),
            "slide effect must NOT activate EffectCraft: {:?}",
            slide_fx.required_servers
        );

        let photo_fx = decompose_user_request("Chỉnh ảnh png thêm hiệu ứng làm mờ nhẹ", None, &all);
        assert!(photo_fx.required_servers.contains(&"photo".to_string()));
        assert!(
            !photo_fx.required_servers.contains(&"effect".to_string()),
            "photo effect must NOT activate EffectCraft: {:?}",
            photo_fx.required_servers
        );
    }

    #[test]
    fn architectural_vi_house_prompt_routes_to_cad_and_budgets() {
        let cfg = configured_all();
        let prompt = "vẽ 1 ngôi nhà 2 tầng trên mảnh đất 8x24m, sau đó chia các phòng khách, phòng bếp, 2 phòng ngủ ở tầng 2, có cầu thang lên tầng";
        let servers = route_chat_servers(prompt, &[Role::Office], &cfg);
        assert!(
            servers.contains(&"cad".to_string()),
            "expected `cad` for Vietnamese house prompt, got {servers:?}"
        );
        assert!(
            !servers.contains(&"effect".to_string()) && !servers.contains(&"fig".to_string()),
            "unexpected misroute servers: {servers:?}"
        );

        let plan = decompose_user_request(prompt, None, &cfg);
        assert_ne!(plan.mode, RequestMode::DirectText);
        assert!(plan.required_servers.contains(&"cad".to_string()));
        assert_eq!(
            classify_cad_intent_scope(prompt, None, &plan.required_servers),
            CadIntentScope::Draft
        );
        assert_eq!(
            effective_max_steps_for_intent(25, prompt, None, &plan.required_servers),
            45
        );
        assert_eq!(
            effective_tool_cap_for_intent(12, prompt, None, &plan.required_servers),
            16
        );
    }

    #[test]
    fn cad_qto_3d_cross_domain_and_unmapped_creation_verb_guards() {
        let cfg = configured_all();

        let qto_prompt = "đếm cửa và tính diện tích tường trần từ file mat_bang.dxf";
        let qto_plan = decompose_user_request(qto_prompt, Some(Path::new("mat_bang.dxf")), &cfg);
        assert!(qto_plan.required_servers.contains(&"cad".to_string()));
        assert_eq!(
            classify_cad_intent_scope(
                qto_prompt,
                Some(Path::new("mat_bang.dxf")),
                &qto_plan.required_servers
            ),
            CadIntentScope::Qto
        );
        assert_eq!(
            effective_max_steps_for_intent(
                25,
                qto_prompt,
                Some(Path::new("mat_bang.dxf")),
                &qto_plan.required_servers
            ),
            35
        );

        let p3d = "dựng mô hình 3D ngôi nhà 2 tầng 8x24m xuất STL";
        let plan3d = decompose_user_request(p3d, None, &cfg);
        assert!(plan3d.required_servers.contains(&"solid".to_string()));
        assert!(plan3d.required_servers.contains(&"cad".to_string()));
        assert_eq!(
            classify_cad_intent_scope(p3d, None, &plan3d.required_servers),
            CadIntentScope::CrossDomain2d3d
        );
        assert_eq!(
            effective_max_steps_for_intent(25, p3d, None, &plan3d.required_servers),
            60
        );
        assert_eq!(
            effective_tool_cap_for_intent(12, p3d, None, &plan3d.required_servers),
            20
        );

        // Vague creation verb without domain keywords must NOT silently load the office pack.
        let vague = route_chat_servers("thiết kế giúp tôi thứ gì đó đẹp", &[Role::Office], &cfg);
        assert!(
            !vague.contains(&"word".to_string())
                && !vague.contains(&"grid".to_string())
                && !vague.contains(&"mail".to_string()),
            "vague creation prompt must not silently fall back to office pack: {vague:?}"
        );
    }

    #[test]
    fn pid_prompts_vi_and_en_route_to_cad_draft() {
        let cfg = configured_all();
        for prompt in [
            "Vẽ P&ID hệ thống bơm hóa chất có FIC, FCV và van an toàn PSV",
            "Lap luu do cong nghe duong ong cong nghe chuan ISA-5.1",
            "Thiết kế sơ đồ công nghệ piping cho bồn chứa",
            "Create a piping PID diagram for cooling water loop",
        ] {
            let servers = route_chat_servers(prompt, &[Role::Office], &cfg);
            assert!(
                servers.contains(&"cad".to_string()),
                "expected `cad` for P&ID prompt `{prompt}`, got {servers:?}"
            );
            assert!(
                !servers.contains(&"solid".to_string()),
                "did not expect `solid` for 2D P&ID prompt `{prompt}`, got {servers:?}"
            );
            assert_eq!(
                classify_cad_intent_scope(prompt, None, &servers),
                CadIntentScope::Draft,
                "expected Draft scope for `{prompt}`"
            );
            let plan = decompose_user_request(prompt, None, &cfg);
            assert_ne!(plan.mode, RequestMode::DirectText);
            assert!(plan.required_servers.contains(&"cad".to_string()));
        }
    }

    #[test]
    fn electrical_sld_and_control_prompts_route_to_cad_draft() {
        let cfg = configured_all();
        for prompt in [
            "Vẽ sơ đồ điện đơn tuyến tủ phân phối MSB 400A gồm MCCB, RCBO và SPD",
            "Thiet ke tu dien MDB so do mot soi co MCB va RCCB",
            "Vẽ mạch động lực và mạch điều khiển khởi động từ chuẩn IEC 60617",
            "Draft a single line diagram (SLD) electrical schematic for MDB",
            "Create a motor starter wiring diagram",
        ] {
            let servers = route_chat_servers(prompt, &[Role::Office], &cfg);
            assert!(
                servers.contains(&"cad".to_string()),
                "expected `cad` for electrical prompt `{prompt}`, got {servers:?}"
            );
            assert!(
                !servers.contains(&"solid".to_string()),
                "did not expect `solid` for electrical prompt `{prompt}`, got {servers:?}"
            );
            assert_eq!(
                classify_cad_intent_scope(prompt, None, &servers),
                CadIntentScope::Draft,
                "expected Draft scope for `{prompt}`"
            );
            let plan = decompose_user_request(prompt, None, &cfg);
            assert_ne!(plan.mode, RequestMode::DirectText);
            assert!(plan.required_servers.contains(&"cad".to_string()));
        }

        // Diacritic trap: "từ điển" (dictionary) must NOT trigger CAD electrical.
        let dict_prompt = "Tra cứu từ điển tiếng Anh chuyên ngành là gì?";
        assert!(!has_electrical_signal(&dict_prompt.to_lowercase()));
        let dict_servers = route_chat_servers(dict_prompt, &[Role::Office], &cfg);
        assert!(
            !dict_servers.contains(&"cad".to_string()),
            "`từ điển` must not route to `cad`: {dict_servers:?}"
        );
    }

    #[test]
    fn mep_hvac_plumbing_lighting_and_elv_prompts_route_to_cad() {
        let cfg = configured_all();
        for prompt in [
            "Bóc tách khối lượng MEP ống gió HVAC SMACNA và AHU chiller",
            "Tính cấp thoát nước PPR PVC và hệ sprinkler NFPA 13 PCCC",
            "Calculate lighting lumen lux grid and cable sizing voltage drop",
            "Kiểm tra cân bằng pha, tiếp địa earthing, chống sét LPS và báo cháy fire alarm",
            "Bóc tách điện nhẹ ICT Cat6A và public address",
        ] {
            let servers = route_chat_servers(prompt, &[], &cfg);
            assert!(
                servers.contains(&"cad".to_string()),
                "expected `cad` for MEP prompt `{prompt}`, got {servers:?}"
            );
        }
    }

    #[test]
    fn mechanical_2d_routes_to_cad_only_and_2d_plus_3d_routes_to_both() {
        let cfg = configured_all();

        for pure_2d in [
            "vẽ bản vẽ cơ khí 2D mặt bích DN100 PCD 180",
            "Ve ban ve co khi truc bac va mat cat A-A",
            "Vẽ hình chiếu giá đỡ chữ L chuẩn ISO 128",
            "Vẽ bản vẽ chi tiết cơ khí bánh răng trụ spur gear",
            "Create a 2D mechanical drawing of a flange and bracket",
            "Draft a stepped shaft drawing with section A-A",
        ] {
            let servers = route_chat_servers(pure_2d, &[Role::Office], &cfg);
            assert!(
                servers.contains(&"cad".to_string()),
                "expected `cad` for `{pure_2d}`, got {servers:?}"
            );
            assert!(
                !servers.contains(&"solid".to_string()),
                "pure 2D prompt `{pure_2d}` must NOT spawn `solid`, got {servers:?}"
            );
            assert_eq!(
                classify_cad_intent_scope(pure_2d, None, &servers),
                CadIntentScope::Draft,
                "expected Draft scope for pure 2D `{pure_2d}`"
            );
            let plan = decompose_user_request(pure_2d, None, &cfg);
            assert!(plan.required_servers.contains(&"cad".to_string()));
            assert!(
                !plan.required_servers.contains(&"solid".to_string()),
                "decompose must NOT spawn `solid` for pure 2D `{pure_2d}`: {:?}",
                plan.required_servers
            );
        }

        for dual_2d_3d in [
            "vẽ bản vẽ cơ khí 2D mặt bích DN100 kèm mô hình 3D STEP",
            "Vẽ bản vẽ cơ khí 2D trục bậc và xuất STL 3D",
            "Vẽ chi tiết cơ khí giá đỡ kèm file GLB",
            "Create a 2D mechanical flange drawing with an isometric 3D model",
        ] {
            let servers = route_chat_servers(dual_2d_3d, &[Role::Office], &cfg);
            assert!(
                servers.contains(&"cad".to_string()) && servers.contains(&"solid".to_string()),
                "expected BOTH `cad` and `solid` for `{dual_2d_3d}`, got {servers:?}"
            );
            assert_eq!(
                classify_cad_intent_scope(dual_2d_3d, None, &servers),
                CadIntentScope::CrossDomain2d3d,
                "expected CrossDomain2d3d scope for `{dual_2d_3d}`"
            );
            let plan = decompose_user_request(dual_2d_3d, None, &cfg);
            assert!(
                plan.required_servers.contains(&"cad".to_string())
                    && plan.required_servers.contains(&"solid".to_string()),
                "expected BOTH `cad` and `solid` in plan for `{dual_2d_3d}`: {:?}",
                plan.required_servers
            );
        }
    }
}
