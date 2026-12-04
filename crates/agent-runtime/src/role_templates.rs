use agent_types::Role;

#[derive(Debug, Clone, Copy)]
pub struct KbTemplate {
    pub role: Role,
    pub tag: &'static str,
    pub file: &'static str,
    pub content: &'static str,
}

const ALL_TEMPLATES: &[KbTemplate] = &[
    // Engineer
    KbTemplate {
        role: Role::Engineer,
        tag: "Technical Standard",
        file: "tieu_chuan_ban_ve.md",
        content: include_str!("../templates/kb/engineer/tieu_chuan_ban_ve.md"),
    },
    KbTemplate {
        role: Role::Engineer,
        tag: "Pricing",
        file: "don_gia_vat_tu.md",
        content: include_str!("../templates/kb/engineer/don_gia_vat_tu.md"),
    },
    KbTemplate {
        role: Role::Engineer,
        tag: "SOP",
        file: "quy_trinh_kiem_tra_ban_ve.md",
        content: include_str!("../templates/kb/engineer/quy_trinh_kiem_tra_ban_ve.md"),
    },
    // Designer
    KbTemplate {
        role: Role::Designer,
        tag: "Policy",
        file: "brand_guideline.md",
        content: include_str!("../templates/kb/designer/brand_guideline.md"),
    },
    KbTemplate {
        role: Role::Designer,
        tag: "SOP",
        file: "quy_trinh_duyet_thiet_ke.md",
        content: include_str!("../templates/kb/designer/quy_trinh_duyet_thiet_ke.md"),
    },
    KbTemplate {
        role: Role::Designer,
        tag: "Technical Standard",
        file: "quy_chuan_phu_de_video.md",
        content: include_str!("../templates/kb/designer/quy_chuan_phu_de_video.md"),
    },
    // Office
    KbTemplate {
        role: Role::Office,
        tag: "SOP",
        file: "sop_quote.md",
        content: include_str!("../../../samples/kb/sop_quote.md"),
    },
    KbTemplate {
        role: Role::Office,
        tag: "SOP",
        file: "quy_trinh_xu_ly_email.md",
        content: include_str!("../../../samples/kb/quy_trinh_xu_ly_email.md"),
    },
    KbTemplate {
        role: Role::Office,
        tag: "Policy",
        file: "ma_tran_phan_cong.md",
        content: include_str!("../../../samples/kb/ma_tran_phan_cong.md"),
    },
    // Manager
    KbTemplate {
        role: Role::Manager,
        tag: "Policy",
        file: "ma_tran_phan_cong.md",
        content: include_str!("../../../samples/kb/ma_tran_phan_cong.md"),
    },
    KbTemplate {
        role: Role::Manager,
        tag: "SOP",
        file: "quy_trinh_xu_ly_email.md",
        content: include_str!("../../../samples/kb/quy_trinh_xu_ly_email.md"),
    },
    KbTemplate {
        role: Role::Manager,
        tag: "SOP",
        file: "sop_quote.md",
        content: include_str!("../../../samples/kb/sop_quote.md"),
    },
];

pub fn templates_for_role(role: Role) -> Vec<KbTemplate> {
    ALL_TEMPLATES
        .iter()
        .copied()
        .filter(|t| t.role == role)
        .collect()
}

pub fn role_slug(role: Role) -> &'static str {
    match role {
        Role::Office => "office",
        Role::Engineer => "engineer",
        Role::Designer => "designer",
        Role::Manager => "manager",
    }
}

pub fn tag_slug(tag: &str) -> String {
    tag.trim().to_ascii_lowercase().replace(' ', "_")
}
