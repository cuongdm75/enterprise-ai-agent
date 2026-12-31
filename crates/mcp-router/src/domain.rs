//! Application domain classification, bidirectional server alias mapping,
//! and file extension inference.

use std::fmt;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Canonical application domains supported by the Craft & Business MCP router.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AppDomain {
    /// Word processing and rich documents (`.docx`, `.doc`, `.rtf`).
    Word,
    /// Spreadsheets and tabular calculations (`.xlsx`, `.xls`, `.csv`; server alias `grid`).
    Excel,
    /// Slide decks and presentations (`.pptx`, `.ppt`; server alias `deck`).
    #[serde(rename = "powerpoint")]
    PowerPoint,
    /// 2D/3D CAD drafting and technical drawings (`.dwg`, `.dxf`; server alias `cad`).
    #[serde(rename = "autocad")]
    AutoCad,
    /// Portable Document Format inspection, extraction, redaction, and export (`.pdf`).
    Pdf,
    /// UI/UX design canvases and Figma-compatible specs (`.fig`).
    Fig,
    /// Raster photo editing, retouching, and layer compositing (`.psd`, `.png`, `.jpg`).
    Photo,
    /// Scalable vector illustration and path editing (`.svg`, `.ai`, `.eps`).
    Vector,
    /// Video timeline editing, cuts, audio tracks, and rendering (`.mp4`, `.mov`).
    Film,
    /// Parametric 3D solid modeling, assemblies, and BOMs (`.step`, `.stl`, `.sldprt`).
    Solid,
    /// Enterprise email messaging, drafts, and attachments (`.eml`, `.msg`).
    Mail,
    /// Structured notes, markdown knowledge bases, and checklists (`.md`, `.txt`).
    Note,
    /// Web search, SSRF-safe URL reading, and deep research synthesis (`research`).
    #[serde(rename = "research")]
    WebResearch,
    /// Motion graphics, VFX compositing, keyframes, and alpha overlays (`.ecproj`, `.aep`).
    ///
    /// **MUST remain immediately after `WebResearch`** so existing `subtool_index.rs` binary
    /// shard wire codes (`1..=13`) remain backwards-compatible and `Effect` encodes as `14`.
    Effect,
    /// Zalo / ctdozlite personal & group messaging, unread triage, and scheduling (`zalo`).
    ///
    /// **MUST remain at the end of `AppDomain` and `AppDomain::all()`** so existing
    /// `subtool_index.rs` binary shard wire codes (`1..=14`) remain backwards-compatible
    /// and `Zalo` encodes as `15`.
    Zalo,
}

impl AppDomain {
    /// Returns all supported [`AppDomain`] variants in canonical order.
    pub const fn all() -> &'static [AppDomain] {
        &[
            Self::Word,
            Self::Excel,
            Self::PowerPoint,
            Self::AutoCad,
            Self::Pdf,
            Self::Fig,
            Self::Photo,
            Self::Vector,
            Self::Film,
            Self::Solid,
            Self::Mail,
            Self::Note,
            Self::WebResearch,
            Self::Effect,
            Self::Zalo,
        ]
    }

    /// Two-tier hierarchical domain scope identifier (`<category>.<app>`).
    ///
    /// Covers Office (`office.document`, `office.spreadsheet`, `office.presentation`, `office.pdf`)
    /// and installed Craft apps (`cad.drawing`, `cad.solid`, `design.ui`, `design.vector`,
    /// `media.photo`, `media.video`, `comm.mail`, `knowledge.note`).
    pub const fn domain_scope(&self) -> &'static str {
        match self {
            Self::Word => "office.document",
            Self::Excel => "office.spreadsheet",
            Self::PowerPoint => "office.presentation",
            Self::Pdf => "office.pdf",
            Self::AutoCad => "cad.drawing",
            Self::Solid => "cad.solid",
            Self::Fig => "design.ui",
            Self::Vector => "design.vector",
            Self::Photo => "media.photo",
            Self::Film => "media.video",
            Self::Effect => "media.effect",
            Self::Mail => "comm.mail",
            Self::Zalo => "comm.zalo",
            Self::Note => "knowledge.note",
            Self::WebResearch => "research.web",
        }
    }

    /// Top-level (Tier-1) category prefix of [`Self::domain_scope`].
    pub const fn domain_category(&self) -> &'static str {
        match self {
            Self::Word | Self::Excel | Self::PowerPoint | Self::Pdf => "office",
            Self::AutoCad | Self::Solid => "cad",
            Self::Fig | Self::Vector => "design",
            Self::Photo | Self::Film | Self::Effect => "media",
            Self::Mail | Self::Zalo => "comm",
            Self::Note => "knowledge",
            Self::WebResearch => "research",
        }
    }

    /// Parses an [`AppDomain`] from a 2-tier hierarchical domain scope string
    /// (e.g. `"office.spreadsheet"`, `"cad.drawing"`, `"design.ui"`).
    pub fn from_domain_scope(scope: &str) -> Option<Self> {
        let norm = normalize_identifier(scope);
        match norm.as_str() {
            "office.document" | "office.word" | "office.doc" => Some(Self::Word),
            "office.spreadsheet" | "office.excel" | "office.grid" => Some(Self::Excel),
            "office.presentation" | "office.powerpoint" | "office.deck" => Some(Self::PowerPoint),
            "office.pdf" => Some(Self::Pdf),
            "cad.drawing" | "cad.autocad" | "cad.2d" => Some(Self::AutoCad),
            "cad.solid" | "cad.3d" => Some(Self::Solid),
            "design.ui" | "design.fig" | "design.figma" => Some(Self::Fig),
            "design.vector" | "design.svg" => Some(Self::Vector),
            "media.photo" | "media.image" => Some(Self::Photo),
            "media.video" | "media.film" => Some(Self::Film),
            "media.effect" | "media.vfx" | "media.motion" => Some(Self::Effect),
            "comm.mail" | "comm.email" => Some(Self::Mail),
            "comm.zalo" | "comm.ctdozlite" => Some(Self::Zalo),
            "knowledge.note" | "knowledge.notes" => Some(Self::Note),
            "research.web" | "research" => Some(Self::WebResearch),
            _ => None,
        }
    }

    /// Canonical lowercase domain identifier used in schemas and filters.
    pub const fn canonical_name(self) -> &'static str {
        match self {
            Self::Word => "word",
            Self::Excel => "excel",
            Self::PowerPoint => "powerpoint",
            Self::AutoCad => "autocad",
            Self::Pdf => "pdf",
            Self::Fig => "fig",
            Self::Photo => "photo",
            Self::Vector => "vector",
            Self::Film => "film",
            Self::Solid => "solid",
            Self::Mail => "mail",
            Self::Note => "note",
            Self::WebResearch => "research",
            Self::Effect => "effect",
            Self::Zalo => "zalo",
        }
    }

    /// Primary MCP server ID used by Craft / mock-craft-mcp for this domain.
    pub const fn canonical_server_id(self) -> &'static str {
        match self {
            Self::Word => "word",
            Self::Excel => "grid",
            Self::PowerPoint => "deck",
            Self::AutoCad => "cad",
            Self::Pdf => "pdf",
            Self::Fig => "fig",
            Self::Photo => "photo",
            Self::Vector => "vector",
            Self::Film => "film",
            Self::Solid => "solid",
            Self::Mail => "mail",
            Self::Note => "note",
            Self::WebResearch => "research",
            Self::Effect => "effect",
            Self::Zalo => "zalo",
        }
    }

    /// All known server IDs and aliases that map to this domain.
    pub const fn server_aliases(self) -> &'static [&'static str] {
        match self {
            Self::Word => &[
                "word",
                "docx",
                "doc",
                "writer",
                "docs",
                "craft-word",
                "wordcraft",
            ],
            Self::Excel => &[
                "excel",
                "grid",
                "xlsx",
                "xls",
                "csv",
                "spreadsheet",
                "spreadsheets",
                "sheets",
                "calc",
                "craft-grid",
                "gridcraft",
            ],
            Self::PowerPoint => &[
                "powerpoint",
                "deck",
                "pptx",
                "ppt",
                "slides",
                "presentation",
                "presentations",
                "impress",
                "craft-deck",
                "deckcraft",
            ],
            Self::AutoCad => &[
                "autocad",
                "cad",
                "dwg",
                "dxf",
                "dwf",
                "drafting",
                "craft-cad",
                "cadcraft",
            ],
            Self::Pdf => &["pdf", "acrobat", "pdf-tools", "craft-pdf", "pdfcraft"],
            Self::Fig => &[
                "fig",
                "figma",
                "ui-design",
                "ui design",
                "craft-fig",
                "figcraft",
            ],
            Self::Photo => &[
                "photo",
                "photoshop",
                "psd",
                "raster",
                "image",
                "craft-photo",
                "photocraft",
            ],
            Self::Vector => &[
                "vector",
                "illustrator",
                "svg",
                "inkscape",
                "craft-vector",
                "vectorcraft",
            ],
            Self::Film => &[
                "film",
                "video",
                "premiere",
                "mp4",
                "timeline",
                "craft-film",
                "filmcraft",
            ],
            Self::Solid => &[
                "solid",
                "solidworks",
                "step",
                "stl",
                "3d",
                "parametric",
                "craft-solid",
                "solidcraft",
            ],
            Self::Mail => &[
                "mail",
                "email",
                "outlook",
                "imap",
                "smtp",
                "craft-mail",
                "mailcraft",
            ],
            Self::Note => &[
                "note",
                "notes",
                "markdown",
                "notion",
                "craft-note",
                "notecraft",
            ],
            Self::WebResearch => &[
                "research",
                "research-web",
                "web-research",
                "deep-research",
            ],
            Self::Effect => &[
                "effect",
                "effectcraft",
                "aftereffects",
                "after-effects",
                "vfx",
                "compositing",
                "motion-graphics",
                "craft-effect",
            ],
            Self::Zalo => &["zalo", "ctdozlite", "zalo-lite", "zalolite"],
        }
    }

    /// Bilingual English + Vietnamese synonyms and technical keywords for embedding
    /// enrichment and tag extraction.
    pub const fn domain_synonyms(self) -> &'static [&'static str] {
        match self {
            Self::Word => &[
                "word",
                "document",
                "docx",
                "paragraph",
                "heading",
                "contract",
                "report",
                "van ban",
                "hop dong",
                "bao cao",
                "soan thao",
            ],
            Self::Excel => &[
                "excel",
                "grid",
                "spreadsheet",
                "workbook",
                "worksheet",
                "sheet",
                "cell",
                "range",
                "formula",
                "pivot",
                "excel chart",
                "spreadsheet chart",
                "bieu do du lieu",
                "budget",
                "totals",
                "averages",
                "columns",
                "csv",
                "xlsx",
                "bang tinh",
                "trang tinh",
                "o tinh",
                "cong thuc",
                "du lieu bang",
                "chi phi",
                "tong tien",
                "loc",
            ],
            Self::PowerPoint => &[
                "powerpoint",
                "deck",
                "slide",
                "presentation",
                "pptx",
                "speaker notes",
                "layout",
                "thuyet trinh",
                "trinh chieu",
                "trang chieu",
            ],
            Self::AutoCad => &[
                "autocad",
                "cad",
                "drawing",
                "dwg",
                "dxf",
                "layer",
                "polyline",
                "block",
                "dimension",
                "title block",
                "xref",
                "hatch",
                "ban ve",
                "ky thuat",
                "mat bang",
                "lop ban ve",
                "lop cad",
                "kich thuoc ban ve",
                "ghi kich thuoc",
                "dimlinear",
                "ngoi nha",
                "nha pho",
                "nha ong",
                "biet thu",
                "nha 1 tang",
                "nha 2 tang",
                "nha 3 tang",
                "tang 1",
                "tang 2",
                "tang 3",
                "tang tret",
                "len tang",
                "phong khach",
                "phong bep",
                "phong ngu",
                "phong tam",
                "nha ve sinh",
                "wc",
                "cau thang",
                "hanh lang",
                "ban cong",
                "san thuong",
                "manh dat",
                "khu dat",
                "lo dat",
                "mat tien",
                "chieu rong",
                "chieu dai",
                "kien truc",
                "quy hoach",
                "thiet ke nha",
                "ve nha",
                "cua di",
                "cua so",
                "dien tich tuong",
                "dien tich tran",
                "dien tich san",
                "tran nha",
                "san nha",
                "boc tach",
                "khoi luong",
                "dem cua",
                "qto",
                "takeoff",
                "floorplan",
                "floor plan",
                "blueprint",
                "room layout",
                "stair",
                "stairs",
                "wall",
                "walls",
                "door",
                "doors",
                "window",
                "windows",
            ],
            Self::Pdf => &[
                "pdf",
                "pdf page",
                "extract page",
                "split pages",
                "redact",
                "watermark",
                "merge",
                "split",
                "ocr",
                "extract",
                "form",
                "signature",
                "trich xuat",
                "che mo",
                "gop trang",
                "tach trang",
                "trang pdf",
                "noi pdf",
                "tai lieu pdf",
            ],
            Self::Fig => &[
                "fig",
                "figma",
                "figma frame",
                "ui frame",
                "component",
                "artboard",
                "prototype",
                "token",
                "design token",
                "design tokens",
                "auto layout",
                "wireframe",
                "mockup",
                "giao dien",
                "thiet ke ui",
                "khung giao dien",
            ],
            Self::Photo => &[
                "photo",
                "photocraft",
                "photoshop",
                "image",
                "picture",
                "illustration",
                "raster",
                "pixel",
                "filter",
                "crop",
                "resize",
                "mask",
                "color grade",
                "png",
                "jpg",
                "jpeg",
                "webp",
                "poster",
                "infographic",
                "file anh",
                "tao anh",
                "xuat anh",
                "luu anh",
                "tep anh",
                "chinh anh",
                "chinh sua anh",
                "sua anh",
                "xu ly anh",
                "cat anh",
                "kich thuoc anh",
                "thay doi kich thuoc",
                "hinh anh",
                "buc anh",
                "tam anh",
                "anh nen",
                "anh bia",
                "anh tet",
                "cau doi",
                "thiep",
                "tranh",
            ],
            Self::Vector => &[
                "vector",
                "svg",
                "bezier",
                "path",
                "anchor",
                "stroke",
                "fill",
                "artboard",
                "do hoa vector",
                "duong ve",
                "ban ve svg",
                "so do svg",
                "mat bang svg",
                "ve vector",
                "illustration",
                "diagram",
            ],
            Self::Film => &[
                "film",
                "filmcraft",
                "video",
                "timeline",
                "clip",
                "trim",
                "audio",
                "subtitle",
                "subtitles",
                "caption",
                "captions",
                "srt",
                "vtt",
                "transition",
                "lumetri",
                "render",
                "render video",
                "dung phim",
                "chinh sua film",
                "chinh sua video",
                "ghep video",
                "noi video",
                "cat ghep",
                "cat ghep video",
                "phu de",
                "chuyen canh",
                "chinh mau",
                "chinh mau video",
                "xuat mp4",
                "xuat video",
            ],
            Self::Solid => &[
                "solid",
                "3d",
                "extrude",
                "revolve",
                "assembly",
                "mate",
                "interference",
                "mass properties",
                "step",
                "stl",
                "mo hinh 3d",
                "khoi dac",
                "dung 3d",
                "phoi canh 3d",
                "phoi canh",
                "nha 3d",
                "solidcraft",
                "3mf",
                "obj",
                "glb",
                "usd",
                "usdz",
                "tuong 3d",
                "khoi 3d",
            ],
            Self::Mail => &[
                "mail",
                "email",
                "mailbox",
                "inbox",
                "send",
                "reply",
                "forward",
                "attachment",
                "email draft",
                "mail draft",
                "draft message",
                "calendar",
                "contacts",
                "thu dien tu",
                "gui mail",
                "hop thu",
                "hop thu den",
                "ban nhap email",
            ],
            Self::Note => &[
                "note",
                "notebook",
                "markdown",
                "checklist",
                "memo",
                "wiki",
                "tag",
                "ghi chu",
                "bien ban",
                "so tay",
            ],
            Self::WebResearch => &[
                "web search",
                "deep research",
                "online search",
                "search online",
                "search the web",
                "google search",
                "look up online",
                "tim kiem web",
                "tim kiem tren mang",
                "tra cuu mang",
                "tra cuu online",
                "tim tren mang",
                "nghien cuu sau",
                "so sanh thi truong",
                "tin tuc moi nhat",
                "tim hieu tren mang",
                "gia vang",
                "ty gia",
                "thoi tiet",
                "chung khoan",
                "latest news",
                "current price",
            ],
            Self::Effect => &[
                "effectcraft",
                "after effects",
                "aftereffects",
                "vfx",
                "motion graphics",
                "motion graphic",
                "keyframe",
                "keyframes",
                "compositing",
                "composite",
                "chroma key",
                "green screen",
                "glow",
                "particle",
                "particles",
                "track matte",
                "precomp",
                "precompose",
                "rotoscope",
                "roto",
                "roto brush",
                "stabilize",
                "warp stabilizer",
                "motion track",
                "expression",
                "expressions",
                "lottie",
                "ecproj",
                "aep",
                "ky xao",
                "do hoa chuyen dong",
                "xoa phong",
                "tach nen",
                "chuyen dong",
                "hieu ung vfx",
                "intro chuyen dong",
                "chinh sua vfx",
                "effect mcp",
            ],
            Self::Zalo => &[
                "zalo",
                "ctdozlite",
                "zalo lite",
                "tin nhan zalo",
                "nhan tin zalo",
                "doc zalo",
                "doc tin nhan",
                "tin chua doc",
                "chua doc",
                "hoi thoai zalo",
                "nhom zalo",
                "gui zalo",
                "giao viec zalo",
                "phan cong zalo",
                "hen gio gui",
                "tu dong tra loi",
                "tong hop viec zalo",
            ],
        }
    }

    /// Maps a server ID (or alias such as `"grid"`, `"deck"`, `"cad"`, `"mock-grid"`)
    /// to its [`AppDomain`].
    pub fn from_server_id(server_id: &str) -> Option<Self> {
        let norm = normalize_identifier(server_id);
        if norm.is_empty() {
            return None;
        }
        // Exact alias match first.
        for &domain in Self::all() {
            for &alias in domain.server_aliases() {
                if norm == alias {
                    return Some(domain);
                }
            }
        }
        // Token/prefix/suffix match (e.g. "mock-grid", "artcraft_cad", "server-word").
        for &domain in Self::all() {
            for &alias in domain.server_aliases() {
                if norm
                    .split(['-', '_', '.', ' '])
                    .any(|part| !part.is_empty() && part == alias)
                {
                    return Some(domain);
                }
            }
        }
        None
    }

    /// Returns `true` if `server_id` belongs to this domain (including bidirectional aliases).
    pub fn matches_server(self, server_id: &str) -> bool {
        Self::from_server_id(server_id) == Some(self)
    }

    /// Infers an [`AppDomain`] from a file extension or file path.
    pub fn from_extension(ext_or_path: &str) -> Option<Self> {
        let trimmed = ext_or_path.trim().to_ascii_lowercase();
        if trimmed.is_empty() {
            return None;
        }
        let ext = if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains('.') {
            Path::new(&trimmed)
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_string)
                .unwrap_or_else(|| trimmed.trim_start_matches('.').to_string())
        } else {
            trimmed
        };

        match ext.as_str() {
            "doc" | "docx" | "docm" | "dotx" | "rtf" | "odt" | "wordcraft" => Some(Self::Word),
            "xls" | "xlsx" | "xlsm" | "xlsb" | "csv" | "tsv" | "ods" | "gridcraft" => {
                Some(Self::Excel)
            }
            "ppt" | "pptx" | "pptm" | "ppsx" | "odp" | "key" | "deckcraft" => {
                Some(Self::PowerPoint)
            }
            "dwg" | "dxf" | "dwf" | "dwt" | "cadcraft" => Some(Self::AutoCad),
            "pdf" | "pdfcraft" => Some(Self::Pdf),
            "fig" => Some(Self::Fig),
            "psd" | "psb" | "png" | "jpg" | "jpeg" | "webp" | "tif" | "tiff" | "bmp" => {
                Some(Self::Photo)
            }
            "svg" | "ai" | "eps" => Some(Self::Vector),
            "mp4" | "mov" | "mkv" | "avi" | "webm" | "m4v" | "fcproj" | "fcgt" => {
                Some(Self::Film)
            }
            "ecproj" | "ecprojx" | "ectemplate" | "aep" | "aepx" | "lottie" => {
                Some(Self::Effect)
            }
            "step" | "stp" | "iges" | "igs" | "stl" | "obj" | "sldprt" | "sldasm" => {
                Some(Self::Solid)
            }
            "eml" | "msg" | "mbox" => Some(Self::Mail),
            "md" | "markdown" | "txt" | "note" => Some(Self::Note),
            _ => None,
        }
    }

    /// Infers candidate [`AppDomain`]s mentioned in a free-form user query via
    /// file extensions or domain/alias keywords.
    pub fn infer_from_query(query: &str) -> Vec<Self> {
        let raw_lower = query.to_lowercase();
        let lower = crate::embedder::fold_vietnamese_ascii(query).to_ascii_lowercase();
        let mut out = Vec::new();

        // 1. Check file extensions embedded in the query (e.g. "report.xlsx").
        for token in lower.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '"' | '\'' | '(' | ')')) {
            let clean = token.trim_end_matches(['.', ':', '?', '!']);
            if let Some((_, ext)) = clean.rsplit_once('.')
                && let Some(domain) = Self::from_extension(ext)
                && !out.contains(&domain)
            {
                out.push(domain);
            }
        }

        // 2. Check alias/keyword matches.
        for &domain in Self::all() {
            let mut matched = false;
            for &alias in domain.server_aliases() {
                // Avoid matching Vietnamese "đọc" (folded to "doc") as Word's "doc" alias,
                // and avoid bare "effect" colliding with DeckCraft/PhotoCraft/CSS prompts.
                let matched_alias = if alias == "doc" {
                    contains_phrase(&raw_lower, alias)
                } else if alias == "effect" {
                    false
                } else {
                    contains_phrase(&lower, alias)
                };
                if matched_alias {
                    matched = true;
                    break;
                }
            }
            if !matched {
                for &syn in domain.domain_synonyms() {
                    if contains_phrase(&lower, syn) {
                        matched = true;
                        break;
                    }
                }
            }
            // Match accented Vietnamese "ảnh" (photo/image) without false-positiving on
            // the pronoun "anh" ("chào anh", "anh ấy") in unaccented/folded text.
            if !matched && domain == Self::Photo && contains_unicode_phrase(&raw_lower, "ảnh") {
                matched = true;
            }
            if matched && !out.contains(&domain) {
                out.push(domain);
            }
        }

        // Architectural dimension pair (e.g. "8x24m", "8 x 24 m", "8000×24000mm")
        // paired with an architectural noun infers AutoCad.
        if !out.contains(&Self::AutoCad) && Self::has_arch_dimension_with_noun(&lower) {
            out.push(Self::AutoCad);
        }

        // Visual diagram/chart terms ("biểu đồ", "sơ đồ") map to Photo only when no
        // dedicated chart/diagram domain (Excel, PowerPoint, AutoCad, Vector, Fig) matched,
        // avoiding crosstalk on prompts like "tạo bảng tính Excel và vẽ biểu đồ".
        let has_chart_owner = out.iter().any(|d| {
            matches!(
                d,
                Self::Excel | Self::PowerPoint | Self::AutoCad | Self::Vector | Self::Fig
            )
        });
        if !has_chart_owner
            && !out.contains(&Self::Photo)
            && (contains_phrase(&lower, "bieu do")
                || contains_phrase(&lower, "so do")
                || contains_phrase(&lower, "svg"))
        {
            out.push(Self::Photo);
        }

        out
    }

    fn has_arch_dimension_with_noun(lower: &str) -> bool {
    const ARCH_NOUNS: &[&str] = &[
        "nha",
        "dat",
        "phong",
        "tang",
        "mat bang",
        "lo dat",
        "manh dat",
        "khu dat",
        "kien truc",
        "floor",
        "room",
        "plot",
        "house",
        "building",
    ];
    if !ARCH_NOUNS.iter().any(|n| contains_phrase(lower, n)) {
        return false;
    }
    Self::contains_dimension_pair(lower)
}

/// Zero-dependency matcher equivalent to `\d+(\.\d+)?\s*[x×]\s*\d+(\.\d+)?\s*(m|mm|cm)?`
/// bounded away from leading/trailing alphanumeric characters (ignoring valid unit suffix).
fn contains_dimension_pair(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut i = 0usize;
    while i < len {
        if chars[i].is_ascii_digit()
            && (i == 0 || !chars[i - 1].is_ascii_alphanumeric())
        {
            let mut j = i;
            while j < len && chars[j].is_ascii_digit() {
                j += 1;
            }
            if j < len && chars[j] == '.' && j + 1 < len && chars[j + 1].is_ascii_digit() {
                j += 1;
                while j < len && chars[j].is_ascii_digit() {
                    j += 1;
                }
            }
            while j < len && chars[j].is_whitespace() {
                j += 1;
            }
            if j < len && matches!(chars[j], 'x' | '×') {
                j += 1;
                while j < len && chars[j].is_whitespace() {
                    j += 1;
                }
                if j < len && chars[j].is_ascii_digit() {
                    while j < len && chars[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j < len && chars[j] == '.' && j + 1 < len && chars[j + 1].is_ascii_digit() {
                        j += 1;
                        while j < len && chars[j].is_ascii_digit() {
                            j += 1;
                        }
                    }
                    let mut u = j;
                    while u < len && chars[u].is_whitespace() {
                        u += 1;
                    }
                    let rest = &chars[u..];
                    let unit_len = if rest.len() >= 2
                        && rest[0] == 'm'
                        && rest[1] == 'm'
                    {
                        2
                    } else if rest.len() >= 2 && rest[0] == 'c' && rest[1] == 'm' {
                        2
                    } else if !rest.is_empty() && rest[0] == 'm' {
                        1
                    } else {
                        0
                    };
                    if unit_len > 0 {
                        let end = u + unit_len;
                        if end == len || !chars[end].is_ascii_alphanumeric() {
                            return true;
                        }
                    } else if j == len || !chars[j].is_ascii_alphanumeric() {
                        return true;
                    }
                }
            }
            i = j.max(i + 1);
        } else {
            i += 1;
        }
    }
    false
}

/// Parses a domain from either canonical name, hierarchical domain scope, or any server alias.
    pub fn parse_alias(value: &str) -> Option<Self> {
        Self::from_domain_scope(value)
            .or_else(|| Self::from_server_id(value))
            .or_else(|| Self::from_extension(value))
    }
}

/// Resolves a 2-tier hierarchical domain scope for any server or app identifier,
/// including specialized Craft apps outside [`AppDomain`] (such as `"re.craft_anything"`).
pub fn domain_scope_for_server(server_or_app: &str) -> Option<&'static str> {
    let norm = normalize_identifier(server_or_app);
    if norm.is_empty() {
        return None;
    }
    if let Some(domain) = AppDomain::from_domain_scope(&norm) {
        return Some(domain.domain_scope());
    }
    if let Some(domain) = AppDomain::from_server_id(&norm) {
        return Some(domain.domain_scope());
    }
    if matches!(
        norm.as_str(),
        "re.craft_anything"
            | "craft-anything"
            | "craft_anything"
            | "craftanything"
            | "re"
            | "reverse-engineering"
            | "reverse_engineering"
    ) || norm
        .split(['-', '_', '.', ' '])
        .any(|part| matches!(part, "craftanything"))
    {
        return Some("re.craft_anything");
    }
    None
}

/// High-level functional action group for scoping tools within an application domain.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ActionGroup {
    /// Read, inspect, list, query, search, extract, or check status/metadata.
    #[default]
    Inspect,
    /// Create, write, insert, update, delete, or mutate document/app data.
    WriteData,
    /// Style, format, layout, align, resize, filter, or arrange visual properties.
    StyleLayout,
    /// Convert, export, import, render, print, or transcode between formats.
    ConvertExport,
}

impl ActionGroup {
    /// Returns all supported [`ActionGroup`] variants in canonical order.
    pub const fn all() -> &'static [ActionGroup] {
        &[
            Self::Inspect,
            Self::WriteData,
            Self::StyleLayout,
            Self::ConvertExport,
        ]
    }

    /// Canonical lowercase snake_case name.
    pub const fn canonical_name(self) -> &'static str {
        match self {
            Self::Inspect => "inspect",
            Self::WriteData => "write_data",
            Self::StyleLayout => "style_layout",
            Self::ConvertExport => "convert_export",
        }
    }

    /// Parses an [`ActionGroup`] from a string identifier or alias.
    pub fn parse(value: &str) -> Option<Self> {
        match normalize_identifier(value).as_str() {
            "inspect" | "read" | "query" | "list" => Some(Self::Inspect),
            "write_data" | "write" | "mutate" | "edit" => Some(Self::WriteData),
            "style_layout" | "style" | "layout" | "format" => Some(Self::StyleLayout),
            "convert_export" | "convert" | "export" | "render" => Some(Self::ConvertExport),
            _ => None,
        }
    }

    /// Infers the [`ActionGroup`] from a tool/command name and its description.
    ///
    /// Tool/command name signals take precedence over description keywords.
    pub fn infer(tool_name: &str, description: &str) -> Self {
        let name_folded = crate::embedder::fold_vietnamese_ascii(tool_name).to_ascii_lowercase();
        let name_norm = name_folded.replace(['-', '.', '/'], "_");

        if let Some(group) = classify_action_text(&name_norm, true) {
            return group;
        }

        let desc_folded = crate::embedder::fold_vietnamese_ascii(description).to_ascii_lowercase();
        classify_action_text(&desc_folded, false).unwrap_or(Self::Inspect)
    }

    /// Infers an optional [`ActionGroup`] intent from a user query.
    pub fn infer_from_query(query: &str) -> Option<Self> {
        let folded = crate::embedder::fold_vietnamese_ascii(query).to_ascii_lowercase();
        classify_action_text(&folded, false)
    }
}

impl fmt::Display for ActionGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.canonical_name())
    }
}

/// Execution backend mode advertised or resolved for an indexed tool.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    /// Direct single-shot CLI process invocation.
    CliDirect,
    /// Batch CLI execution (e.g. JSON/JSONL operations over stdin).
    CliBatch,
    /// Stateful MCP JSON-RPC server session.
    #[default]
    McpStateful,
    /// Supports both CLI and MCP execution backends.
    Hybrid,
}

impl ExecutionMode {
    /// Canonical lowercase snake_case name.
    pub const fn canonical_name(self) -> &'static str {
        match self {
            Self::CliDirect => "cli_direct",
            Self::CliBatch => "cli_batch",
            Self::McpStateful => "mcp_stateful",
            Self::Hybrid => "hybrid",
        }
    }

    /// Parses an [`ExecutionMode`] from a string identifier.
    pub fn parse(value: &str) -> Option<Self> {
        match normalize_identifier(value).as_str() {
            "cli_direct" | "cli" => Some(Self::CliDirect),
            "cli_batch" | "batch" => Some(Self::CliBatch),
            "mcp_stateful" | "mcp" => Some(Self::McpStateful),
            "hybrid" => Some(Self::Hybrid),
            _ => None,
        }
    }
}

impl fmt::Display for ExecutionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.canonical_name())
    }
}

fn classify_action_text(text: &str, is_identifier: bool) -> Option<ActionGroup> {
    const CONVERT_EXPORT_TOKENS: &[&str] = &[
        "export",
        "convert",
        "render",
        "print",
        "save_as",
        "saveas",
        "to_pdf",
        "to_png",
        "to_svg",
        "to_csv",
        "to_dxf",
        "to_docx",
        "to_xlsx",
        "import",
        "transcode",
        "publish",
        "xuat",
        "chuyen doi",
    ];
    const STYLE_LAYOUT_TOKENS: &[&str] = &[
        "style",
        "format",
        "layout",
        "align",
        "theme",
        "font",
        "color",
        "colour",
        "border",
        "margin",
        "resize",
        "crop",
        "rotate",
        "filter",
        "blur",
        "mask",
        "arrange",
        "page_setup",
        "auto_layout",
        "transition",
        "watermark",
        "dinh dang",
        "can le",
        "kich thuoc",
        "lam mo",
    ];
    const WRITE_DATA_TOKENS: &[&str] = &[
        "write",
        "set",
        "create",
        "new",
        "add",
        "insert",
        "append",
        "update",
        "edit",
        "modify",
        "replace",
        "delete",
        "remove",
        "clear",
        "draw",
        "fill",
        "merge",
        "split",
        "redact",
        "send",
        "reply",
        "forward",
        "draft",
        "formula",
        "calculate",
        "trim",
        "cut",
        "extrude",
        "revolve",
        "mate",
        "rename",
        "move",
        "copy",
        "ghi",
        "tao",
        "them",
        "chen",
        "xoa",
        "sua",
        "gui",
    ];
    const INSPECT_TOKENS: &[&str] = &[
        "get",
        "read",
        "list",
        "search",
        "find",
        "inspect",
        "info",
        "status",
        "describe",
        "count",
        "check",
        "verify",
        "validate",
        "stats",
        "summary",
        "query",
        "extract",
        "ocr",
        "preview",
        "diff",
        "audit",
        "analyze",
        "analyse",
        "decompile",
        "disassemble",
        "kiem tra",
        "liet ke",
        "tim kiem",
        "trich xuat",
    ];

    let matches_any = |tokens: &[&str]| -> bool {
        if is_identifier {
            let parts: Vec<&str> = text.split('_').filter(|p| !p.is_empty()).collect();
            tokens.iter().any(|tok| {
                if tok.contains('_') {
                    text.contains(tok)
                } else {
                    parts.contains(tok)
                }
            })
        } else {
            tokens.iter().any(|tok| contains_phrase(text, tok))
        }
    };

    if matches_any(CONVERT_EXPORT_TOKENS) {
        return Some(ActionGroup::ConvertExport);
    }
    if matches_any(STYLE_LAYOUT_TOKENS) {
        return Some(ActionGroup::StyleLayout);
    }
    if matches_any(WRITE_DATA_TOKENS) {
        return Some(ActionGroup::WriteData);
    }
    if matches_any(INSPECT_TOKENS) {
        return Some(ActionGroup::Inspect);
    }
    None
}

impl fmt::Display for AppDomain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.canonical_name())
    }
}

fn normalize_identifier(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

fn contains_phrase(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut start = 0usize;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let before_ok = abs == 0
            || !haystack[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        let after = abs + needle.len();
        let after_ok = after >= haystack.len()
            || !haystack[after..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        start = abs + needle.len();
    }
    false
}

fn contains_unicode_phrase(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut start = 0usize;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let before_ok = abs == 0
            || !haystack[..abs]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric());
        let after = abs + needle.len();
        let after_ok = after >= haystack.len()
            || !haystack[after..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        start = abs + needle.len();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bidirectional_server_alias_mapping() {
        assert_eq!(AppDomain::from_server_id("grid"), Some(AppDomain::Excel));
        assert_eq!(AppDomain::from_server_id("excel"), Some(AppDomain::Excel));
        assert_eq!(AppDomain::from_server_id("mock-grid"), Some(AppDomain::Excel));
        assert!(AppDomain::Excel.matches_server("grid"));
        assert!(AppDomain::Excel.matches_server("excel"));
        assert!(!AppDomain::Excel.matches_server("deck"));

        assert_eq!(
            AppDomain::from_server_id("deck"),
            Some(AppDomain::PowerPoint)
        );
        assert_eq!(
            AppDomain::from_server_id("powerpoint"),
            Some(AppDomain::PowerPoint)
        );
        assert_eq!(AppDomain::from_server_id("cad"), Some(AppDomain::AutoCad));
        assert_eq!(
            AppDomain::from_server_id("autocad"),
            Some(AppDomain::AutoCad)
        );
        assert_eq!(AppDomain::Excel.canonical_server_id(), "grid");
        assert_eq!(AppDomain::PowerPoint.canonical_server_id(), "deck");
        assert_eq!(AppDomain::AutoCad.canonical_server_id(), "cad");
    }

    #[test]
    fn file_extension_and_query_inference() {
        assert_eq!(AppDomain::from_extension(".docx"), Some(AppDomain::Word));
        assert_eq!(
            AppDomain::from_extension("C:\\work\\budget.xlsx"),
            Some(AppDomain::Excel)
        );
        assert_eq!(
            AppDomain::from_extension("floorplan.dwg"),
            Some(AppDomain::AutoCad)
        );
        assert_eq!(
            AppDomain::from_extension("slides.pptx"),
            Some(AppDomain::PowerPoint)
        );
        assert_eq!(AppDomain::from_extension("spec.pdf"), Some(AppDomain::Pdf));
        assert_eq!(AppDomain::from_extension("unknown.xyz"), None);

        let inferred = AppDomain::infer_from_query("Tính tổng cột doanh thu trong file report.xlsx");
        assert!(inferred.contains(&AppDomain::Excel));

        let cad_inferred = AppDomain::infer_from_query("Kiểm tra bản vẽ mặt bằng và layer");
        assert!(cad_inferred.contains(&AppDomain::AutoCad));
    }

    #[test]
    fn app_domain_serde_names() {
        let json = serde_json::to_string(&AppDomain::AutoCad).unwrap();
        assert_eq!(json, "\"autocad\"");
        let parsed: AppDomain = serde_json::from_str("\"powerpoint\"").unwrap();
        assert_eq!(parsed, AppDomain::PowerPoint);
    }

    #[test]
    fn e2e_en_vi_domain_inference_disambiguation() {
        // Photo "kích thước" / "PhotoCraft" must infer Photo, never AutoCad or empty.
        assert_eq!(
            AppDomain::infer_from_query("Thay đổi kích thước ảnh trong banner tiếp theo"),
            vec![AppDomain::Photo]
        );
        assert_eq!(
            AppDomain::infer_from_query("Chỉnh sửa ảnh trong PhotoCraft và xuất PNG"),
            vec![AppDomain::Photo]
        );

        // Compound CAD dimension terms still infer AutoCad.
        assert_eq!(
            AppDomain::infer_from_query("Ghi kích thước bản vẽ bằng dimlinear"),
            vec![AppDomain::AutoCad]
        );

        // Implicit EN & VI Grid/Excel budget prompts infer Excel.
        assert_eq!(
            AppDomain::infer_from_query(
                "Build a monthly budget table calculating totals and averages across columns"
            ),
            vec![AppDomain::Excel]
        );
        assert_eq!(
            AppDomain::infer_from_query(
                "Lập bảng kê chi phí tháng 12 tính tổng tiền và lọc các dòng giá trị cao"
            ),
            vec![AppDomain::Excel]
        );

        // Cross-app false positives eliminated on E2E prompts:
        // "Draft" in Word prompt must not infer Mail.
        assert_eq!(
            AppDomain::infer_from_query(
                "Draft a formal business contract letter with headings and export to docx"
            ),
            vec![AppDomain::Word]
        );
        // "chart" in PowerPoint prompt must not infer Excel.
        assert_eq!(
            AppDomain::infer_from_query(
                "Create a PowerPoint presentation slide deck with a title slide and bar chart"
            ),
            vec![AppDomain::PowerPoint]
        );
        // "page" in NoteCraft prompt must not infer Pdf.
        assert_eq!(
            AppDomain::infer_from_query(
                "Create a new notebook page in NoteCraft and search notes for meeting action items"
            ),
            vec![AppDomain::Note]
        );
        // Vietnamese "Đọc" in Mail prompt must not infer Word ("doc").
        assert_eq!(
            AppDomain::infer_from_query("Đọc hộp thư trong MailCraft và liệt kê tin nhắn mới"),
            vec![AppDomain::Mail]
        );
        // "frame" in Film prompt must not infer Fig.
        assert_eq!(
            AppDomain::infer_from_query(
                "Import video clip, add transition, and render a preview frame"
            ),
            vec![AppDomain::Film]
        );
    }

    #[test]
    fn vietnamese_and_english_photo_and_mixed_domain_inference() {
        // Poem + image file prompts (accented & unaccented) must infer Photo.
        assert_eq!(
            AppDomain::infer_from_query("soạn một bài thơ và tạo file ảnh"),
            vec![AppDomain::Photo]
        );
        assert_eq!(
            AppDomain::infer_from_query("soan bai tho va tao file anh full hd"),
            vec![AppDomain::Photo]
        );
        assert_eq!(
            AppDomain::infer_from_query(
                "soạn một bài thơ thất ngôn bát cú chúc mừng năm mới 2027, thể hiện trên file ảnh câu đối ngày tết"
            ),
            vec![AppDomain::Photo]
        );
        // Mixed docx + image prompt must infer BOTH Word and Photo so neither is starved.
        let mixed = AppDomain::infer_from_query("soạn bài thơ lưu file docx và tạo file ảnh");
        assert!(mixed.contains(&AppDomain::Word), "missing Word: {mixed:?}");
        assert!(mixed.contains(&AppDomain::Photo), "missing Photo: {mixed:?}");
        // Vietnamese pronoun "anh" ("chào anh") must NOT falsely infer Photo.
        let greeting = AppDomain::infer_from_query("Chào anh, lập bảng tính Excel tháng 12");
        assert_eq!(greeting, vec![AppDomain::Excel]);
    }

    #[test]
    fn hierarchical_domain_scope_roundtrip_and_craft_anything() {
        for &domain in AppDomain::all() {
            let scope = domain.domain_scope();
            assert!(
                scope.contains('.'),
                "expected 2-tier scope for {domain:?}, got {scope}"
            );
            assert_eq!(AppDomain::from_domain_scope(scope), Some(domain));
            assert_eq!(AppDomain::parse_alias(scope), Some(domain));
            assert!(scope.starts_with(domain.domain_category()));
        }

        assert_eq!(AppDomain::Word.domain_scope(), "office.document");
        assert_eq!(AppDomain::Excel.domain_scope(), "office.spreadsheet");
        assert_eq!(AppDomain::PowerPoint.domain_scope(), "office.presentation");
        assert_eq!(AppDomain::Pdf.domain_scope(), "office.pdf");
        assert_eq!(AppDomain::AutoCad.domain_scope(), "cad.drawing");
        assert_eq!(AppDomain::Solid.domain_scope(), "cad.solid");
        assert_eq!(AppDomain::Fig.domain_scope(), "design.ui");
        assert_eq!(AppDomain::Vector.domain_scope(), "design.vector");
        assert_eq!(AppDomain::Photo.domain_scope(), "media.photo");
        assert_eq!(AppDomain::Film.domain_scope(), "media.video");
        assert_eq!(AppDomain::Mail.domain_scope(), "comm.mail");
        assert_eq!(AppDomain::Note.domain_scope(), "knowledge.note");

        assert_eq!(
            domain_scope_for_server("craft-anything"),
            Some("re.craft_anything")
        );
        assert_eq!(
            domain_scope_for_server("re.craft_anything"),
            Some("re.craft_anything")
        );
        assert_eq!(
            domain_scope_for_server("grid"),
            Some("office.spreadsheet")
        );
        assert_eq!(domain_scope_for_server("unknown_srv"), None);
    }

    #[test]
    fn action_group_and_execution_mode_inference_and_parsing() {
        assert_eq!(
            ActionGroup::infer("read_range", "Read values from spreadsheet cells"),
            ActionGroup::Inspect
        );
        assert_eq!(
            ActionGroup::infer("write_range", "Write formulas into A1:D10"),
            ActionGroup::WriteData
        );
        assert_eq!(
            ActionGroup::infer("format_cells", "Apply font, border, and alignment"),
            ActionGroup::StyleLayout
        );
        assert_eq!(
            ActionGroup::infer("export_pdf", "Export workbook to PDF document"),
            ActionGroup::ConvertExport
        );
        assert_eq!(
            ActionGroup::infer("custom_op", "Chuyển đổi và xuất bản vẽ sang PDF"),
            ActionGroup::ConvertExport
        );
        assert_eq!(
            ActionGroup::infer("opaque_cmd", "Unknown operation"),
            ActionGroup::Inspect
        );
        assert_eq!(
            ActionGroup::infer_from_query("Export this sheet to CSV"),
            Some(ActionGroup::ConvertExport)
        );
        assert_eq!(
            ActionGroup::parse("style_layout"),
            Some(ActionGroup::StyleLayout)
        );

        assert_eq!(
            ExecutionMode::parse("cli_direct"),
            Some(ExecutionMode::CliDirect)
        );
        assert_eq!(
            ExecutionMode::parse("cli_batch"),
            Some(ExecutionMode::CliBatch)
        );
        assert_eq!(
            ExecutionMode::parse("mcp_stateful"),
            Some(ExecutionMode::McpStateful)
        );
        assert_eq!(ExecutionMode::parse("hybrid"), Some(ExecutionMode::Hybrid));
        assert_eq!(ExecutionMode::CliBatch.canonical_name(), "cli_batch");
        assert_eq!(
            serde_json::to_string(&ExecutionMode::Hybrid).unwrap(),
            "\"hybrid\""
        );
    }

    #[test]
    fn web_research_domain_mappings_and_isolation() {
        assert_eq!(AppDomain::WebResearch.domain_scope(), "research.web");
        assert_eq!(AppDomain::WebResearch.domain_category(), "research");
        assert_eq!(AppDomain::WebResearch.canonical_server_id(), "research");
        assert_eq!(AppDomain::WebResearch.canonical_name(), "research");
        assert_eq!(
            AppDomain::from_domain_scope("research.web"),
            Some(AppDomain::WebResearch)
        );
        assert_eq!(
            AppDomain::from_domain_scope("research"),
            Some(AppDomain::WebResearch)
        );
        assert_eq!(
            domain_scope_for_server("research"),
            Some("research.web")
        );
        assert_eq!(
            domain_scope_for_server("research.web"),
            Some("research.web")
        );
        assert_eq!(
            serde_json::to_string(&AppDomain::WebResearch).unwrap(),
            "\"research\""
        );
        assert_eq!(
            serde_json::from_str::<AppDomain>("\"research\"").unwrap(),
            AppDomain::WebResearch
        );
        assert_eq!(
            AppDomain::infer_from_query("Hãy nghiên cứu sâu xu hướng AI agent 2026"),
            vec![AppDomain::WebResearch]
        );
    }

    #[test]
    fn effect_domain_appended_at_end_and_disambiguated() {
        // Wire-code backwards compatibility: Effect stays at index 13 (code 14),
        // Zalo is appended at the END (index 14, code 15).
        assert_eq!(AppDomain::all().get(13), Some(&AppDomain::Effect));
        assert_eq!(AppDomain::all().last(), Some(&AppDomain::Zalo));
        assert_eq!(AppDomain::all().len(), 15);
        assert_eq!(AppDomain::Effect.domain_scope(), "media.effect");
        assert_eq!(AppDomain::Effect.domain_category(), "media");
        assert_eq!(AppDomain::Effect.canonical_name(), "effect");
        assert_eq!(AppDomain::Effect.canonical_server_id(), "effect");
        assert_eq!(AppDomain::from_server_id("effect"), Some(AppDomain::Effect));
        assert_eq!(
            AppDomain::from_server_id("effectcraft"),
            Some(AppDomain::Effect)
        );
        assert_eq!(
            AppDomain::from_domain_scope("media.vfx"),
            Some(AppDomain::Effect)
        );
        assert_eq!(
            AppDomain::from_domain_scope("media.motion"),
            Some(AppDomain::Effect)
        );
        assert_eq!(
            AppDomain::from_extension("intro.ecproj"),
            Some(AppDomain::Effect)
        );
        assert_eq!(
            AppDomain::from_extension("comp.aep"),
            Some(AppDomain::Effect)
        );
        assert_eq!(
            AppDomain::from_extension("anim.lottie"),
            Some(AppDomain::Effect)
        );
        assert_eq!(AppDomain::from_extension("data.json"), None);
        assert_eq!(
            AppDomain::from_extension("edit.fcproj"),
            Some(AppDomain::Film)
        );
        assert_eq!(
            AppDomain::from_extension("lower_third.fcgt"),
            Some(AppDomain::Film)
        );

        // Bare "effect" / "hiệu ứng" must NOT hijack PhotoCraft / DeckCraft prompts.
        assert_eq!(
            AppDomain::infer_from_query("Add a drop shadow effect in PhotoCraft"),
            vec![AppDomain::Photo]
        );
        assert_eq!(
            AppDomain::infer_from_query("Thêm hiệu ứng cho slide PowerPoint"),
            vec![AppDomain::PowerPoint]
        );
        // Specific VFX / motion graphics prompts route to Effect.
        assert_eq!(
            AppDomain::infer_from_query("Tạo intro chuyển động VFX và xóa phông trong EffectCraft"),
            vec![AppDomain::Effect]
        );
        assert_eq!(
            AppDomain::infer_from_query("Chỉnh sửa video, ghép video và thêm phụ đề srt"),
            vec![AppDomain::Film]
        );
    }

    #[test]
    fn architectural_qto_and_3d_queries_infer_expected_domains() {
        let house = "vẽ 1 ngôi nhà 2 tầng trên mảnh đất 8x24m, sau đó chia các phòng khách, phòng bếp, 2 phòng ngủ ở tầng 2, có cầu thang lên tầng";
        let inferred_house = AppDomain::infer_from_query(house);
        assert!(
            inferred_house.contains(&AppDomain::AutoCad),
            "expected AutoCad for house prompt, got {inferred_house:?}"
        );
        assert!(!inferred_house.contains(&AppDomain::Effect));
        assert!(!inferred_house.contains(&AppDomain::Word));
        assert!(!inferred_house.contains(&AppDomain::Fig));

        let dim_only = AppDomain::infer_from_query("khu dat 10 × 20 m");
        assert!(dim_only.contains(&AppDomain::AutoCad));

        // Non-architectural dimension must NOT trigger AutoCad.
        assert!(!AppDomain::infer_from_query("ảnh kích thước 8x24m").contains(&AppDomain::AutoCad));

        // QTO query.
        let qto = AppDomain::infer_from_query("đếm cửa và tính diện tích tường trần từ file mat_bang.dxf");
        assert!(qto.contains(&AppDomain::AutoCad));

        // 3D cross-domain query.
        let house_3d = AppDomain::infer_from_query("dựng mô hình 3D ngôi nhà 2 tầng 8x24m xuất STL");
        assert!(house_3d.contains(&AppDomain::Solid));
        assert!(house_3d.contains(&AppDomain::AutoCad));

        // Low-confidence / ambiguous prompt without domain terms.
        assert!(AppDomain::infer_from_query("thiết kế giúp tôi thứ gì đó đẹp").is_empty());
    }

    #[test]
    fn zalo_domain_appended_at_end_preserving_wire_codes() {
        assert_eq!(AppDomain::all().get(13), Some(&AppDomain::Effect));
        assert_eq!(AppDomain::all().get(14), Some(&AppDomain::Zalo));
        assert_eq!(AppDomain::all().last(), Some(&AppDomain::Zalo));
        assert_eq!(AppDomain::Zalo.domain_scope(), "comm.zalo");
        assert_eq!(AppDomain::Zalo.domain_category(), "comm");
        assert_eq!(AppDomain::Zalo.canonical_name(), "zalo");
        assert_eq!(AppDomain::Zalo.canonical_server_id(), "zalo");
        for alias in ["zalo", "ctdozlite", "zalo-lite", "zalolite"] {
            assert_eq!(AppDomain::from_server_id(alias), Some(AppDomain::Zalo));
            assert!(AppDomain::Zalo.matches_server(alias));
        }
        assert_eq!(AppDomain::from_domain_scope("comm.zalo"), Some(AppDomain::Zalo));
        assert_eq!(domain_scope_for_server("zalo"), Some("comm.zalo"));
        assert_eq!(domain_scope_for_server("ctdozlite"), Some("comm.zalo"));
        assert_eq!(
            serde_json::to_string(&AppDomain::Zalo).unwrap(),
            "\"zalo\""
        );
        assert_eq!(
            serde_json::from_str::<AppDomain>("\"zalo\"").unwrap(),
            AppDomain::Zalo
        );
        assert!(
            AppDomain::infer_from_query("Đọc tin nhắn chưa đọc trên Zalo và phân công việc")
                .contains(&AppDomain::Zalo)
        );
    }
}
