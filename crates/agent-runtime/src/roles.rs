use agent_types::Role;
use serde::{Deserialize, Serialize};

pub const MOCK_SUPPORTED_APPS: &[&str] = &["pdf", "grid", "word", "mail"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RolePack {
    pub role: Role,
    pub name_vi: String,
    pub description_vi: String,
    pub apps: Vec<String>,
    pub flows: Vec<String>,
}

pub fn role_packs() -> Vec<RolePack> {
    vec![
        RolePack {
            role: Role::Office,
            name_vi: "Văn phòng / Hành chính / Tài chính".to_string(),
            description_vi: "Tự động hóa báo giá, bảng tính, báo cáo Word và phân loại email."
                .to_string(),
            apps: vec![
                "word".to_string(),
                "grid".to_string(),
                "deck".to_string(),
                "pdf".to_string(),
                "mail".to_string(),
                "note".to_string(),
            ],
            flows: vec!["pdf-grid-word".to_string(), "mail-triage".to_string()],
        },
        RolePack {
            role: Role::Engineer,
            name_vi: "Kỹ sư thiết kế (CAD / 3D)".to_string(),
            description_vi: "Kiểm tra bản vẽ kỹ thuật, bóc tách khối lượng sang bảng tính."
                .to_string(),
            apps: vec![
                "cad".to_string(),
                "solid".to_string(),
                "pdf".to_string(),
                "grid".to_string(),
                "mail".to_string(),
            ],
            flows: vec!["pdf-grid-word".to_string()],
        },
        RolePack {
            role: Role::Designer,
            name_vi: "Designer / Media / Marketing".to_string(),
            description_vi: "Nhận brief, xử lý tài nguyên hình ảnh/vector/video và trình duyệt."
                .to_string(),
            apps: vec![
                "photo".to_string(),
                "vector".to_string(),
                "fig".to_string(),
                "film".to_string(),
                "deck".to_string(),
                "mail".to_string(),
            ],
            flows: Vec::new(),
        },
        RolePack {
            role: Role::Manager,
            name_vi: "Quản lý / Điều phối".to_string(),
            description_vi: "Tiếp nhận email, giao việc trên Control Board và duyệt hành động nhạy cảm."
                .to_string(),
            apps: vec![
                "mail".to_string(),
                "word".to_string(),
                "grid".to_string(),
                "pdf".to_string(),
            ],
            flows: vec!["mail-triage".to_string(), "pdf-grid-word".to_string()],
        },
    ]
}

pub fn is_mock_supported(app: &str) -> bool {
    MOCK_SUPPORTED_APPS.contains(&app)
}

pub fn app_display_name(app: &str) -> &'static str {
    match app {
        "pdf" => "PdfCraft",
        "grid" => "GridCraft",
        "word" => "WordCraft",
        "mail" => "MailCraft",
        "deck" => "DeckCraft",
        "note" => "NoteCraft",
        "cad" => "CADCraft",
        "solid" => "SolidCraft",
        "photo" => "PhotoCraft",
        "vector" => "VectorCraft",
        "fig" => "FigCraft",
        "film" => "FilmCraft",
        _ => "Craft App",
    }
}
