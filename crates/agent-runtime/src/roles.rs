use agent_types::Role;
use serde::{Deserialize, Serialize};

pub const CRAFT_APPS: &[&str] = &[
    "pdf", "grid", "word", "mail", "deck", "note", "cad", "solid", "photo", "vector", "fig",
    "film", "effect", "skylark", "zalo",
];

pub const HEAVY_APPS: &[&str] = &["cad", "solid", "photo", "vector", "fig", "film", "effect"];

pub fn is_heavy_app(app: &str) -> bool {
    HEAVY_APPS.contains(&app)
}

pub fn app_call_timeout_secs(app: &str) -> Option<u64> {
    if is_heavy_app(app) || matches!(app, "pdf" | "word" | "deck" | "grid" | "mail" | "note") {
        Some(120)
    } else if app == "zalo" {
        Some(60)
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RolePack {
    pub role: Role,
    pub name_vi: String,
    pub description_vi: String,
    pub apps: Vec<String>,
    pub flows: Vec<String>,
    pub knowledge_templates: Vec<String>,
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
                "zalo".to_string(),
                "note".to_string(),
            ],
            flows: vec![
                "pdf-grid-word".to_string(),
                "mail-triage".to_string(),
                "zalo-task-triage".to_string(),
            ],
            knowledge_templates: vec![
                "sop_quote.md".to_string(),
                "quy_trinh_xu_ly_email.md".to_string(),
                "ma_tran_phan_cong.md".to_string(),
            ],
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
                "word".to_string(),
                "mail".to_string(),
            ],
            flows: vec!["cad-qto".to_string(), "pdf-grid-word".to_string()],
            knowledge_templates: vec![
                "tieu_chuan_ban_ve.md".to_string(),
                "don_gia_vat_tu.md".to_string(),
                "quy_trinh_kiem_tra_ban_ve.md".to_string(),
            ],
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
                "effect".to_string(),
                "deck".to_string(),
                "mail".to_string(),
            ],
            flows: vec!["media-brief-review".to_string()],
            knowledge_templates: vec![
                "brand_guideline.md".to_string(),
                "quy_trinh_duyet_thiet_ke.md".to_string(),
                "quy_chuan_phu_de_video.md".to_string(),
            ],
        },
        RolePack {
            role: Role::Manager,
            name_vi: "Quản lý / Điều phối".to_string(),
            description_vi:
                "Tiếp nhận email, giao việc trên Control Board và duyệt hành động nhạy cảm."
                    .to_string(),
            apps: vec![
                "mail".to_string(),
                "zalo".to_string(),
                "word".to_string(),
                "grid".to_string(),
                "pdf".to_string(),
            ],
            flows: vec![
                "mail-triage".to_string(),
                "zalo-task-triage".to_string(),
                "pdf-grid-word".to_string(),
            ],
            knowledge_templates: vec![
                "ma_tran_phan_cong.md".to_string(),
                "quy_trinh_xu_ly_email.md".to_string(),
                "sop_quote.md".to_string(),
            ],
        },
    ]
}

pub fn is_craft_app(app: &str) -> bool {
    CRAFT_APPS.contains(&app)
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
        "effect" => "EffectCraft",
        "light" => "LightCraft",
        "ani" => "AniCraft",
        "design" => "DesignCraft",
        "sound" => "SoundCraft",
        "texture" => "TextureCraft",
        "material" => "MaterialCraft",
        "craft-anything" => "Craft Anything",
        "stencil" => "StencilCraft",
        "loop" => "LoopCraft",
        "skylark" => "Skylark",
        "zalo" => "Zalo Lite",
        _ => "Craft App",
    }
}
