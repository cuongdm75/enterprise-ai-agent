//! Functional sub-domain taxonomy (`SubtoolSubdomain`) and deterministic classifier
//! partitioning all Tier-2 Craft commands, compact tools, and formula functions
//! into clean, focused intra-app buckets instead of 1,000+ noisy raw UI ribbon paths.

use serde::{Deserialize, Serialize};

use crate::domain::AppDomain;
use crate::subtool_index::SubtoolKind;

/// Universal fallback sub-domain for unknown or runtime-discovered custom MCP servers.
pub const GENERAL_SUBDOMAIN: &str = "general";

/// Static specification of a canonical functional sub-domain within an [`AppDomain`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct SubtoolSubdomain {
    /// Owning application domain (`None` only for the universal [`GENERAL_SUBDOMAIN`]).
    pub domain: Option<AppDomain>,
    /// Canonical `snake_case` sub-domain identifier.
    pub id: &'static str,
    /// Human-readable bilingual label.
    pub label: &'static str,
    /// Searchable English & Vietnamese keywords associated with this sub-domain.
    pub keywords: &'static [&'static str],
}

/// Compact summary of a functional sub-domain returned in discovery responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubdomainSummary {
    /// Canonical `snake_case` sub-domain identifier.
    pub subdomain: String,
    /// Number of subtools in this sub-domain (within the queried domain/servers).
    pub count: usize,
    /// Up to 5 representative `subtool_id` examples.
    #[serde(default)]
    pub sample_ids: Vec<String>,
}

const WORD_SUBDOMAINS: &[SubtoolSubdomain] = &[
    SubtoolSubdomain {
        domain: Some(AppDomain::Word),
        id: "text_editing",
        label: "Text Editing, Clipboard & Navigation",
        keywords: &["text", "edit", "paragraph", "clipboard", "find", "replace", "caret", "select", "soan thao", "van ban"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Word),
        id: "formatting_styles",
        label: "Font, Paragraph Formatting & Styles",
        keywords: &["font", "style", "format", "bullet", "numbering", "spacing", "theme", "dinh dang", "kieu chu"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Word),
        id: "tables_insert",
        label: "Tables, Equations, Shapes & Media Insert",
        keywords: &["table", "insert", "picture", "shape", "chart", "equation", "symbol", "smartart", "chen bang", "hinh"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Word),
        id: "page_layout",
        label: "Page Setup, Margins, Headers & Views",
        keywords: &["page", "margin", "layout", "header", "footer", "view", "zoom", "outline", "can le", "kho giay"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Word),
        id: "review_references",
        label: "Review, Comments, Citations & Mailings",
        keywords: &["review", "comment", "track", "citation", "footnote", "toc", "bibliography", "mailings", "nhan xet", "muc luc"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Word),
        id: "file_export",
        label: "Document Lifecycle, Templates, Macros & Export",
        keywords: &["file", "save", "export", "print", "template", "macro", "xuat file", "luu"],
    },
];

const EXCEL_SUBDOMAINS: &[SubtoolSubdomain] = &[
    SubtoolSubdomain {
        domain: Some(AppDomain::Excel),
        id: "cells_ranges",
        label: "Cells, Ranges, Selection & Formatting",
        keywords: &["cell", "range", "format", "alignment", "font", "border", "fill", "number", "o tinh", "vung du lieu"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Excel),
        id: "formulas_math_trig",
        label: "Math & Trigonometry Formula Functions",
        keywords: &["math", "trig", "sum", "round", "abs", "sin", "cos", "matrix", "ham toan", "tinh tong"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Excel),
        id: "formulas_stats_financial",
        label: "Statistical & Financial Formula Functions",
        keywords: &["statistical", "financial", "average", "stdev", "npv", "irr", "pmt", "forecast", "thong ke", "tai chinh"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Excel),
        id: "formulas_lookup_text_logic",
        label: "Lookup, Text, Logical & Date/Time Functions",
        keywords: &["lookup", "vlookup", "xlookup", "index", "match", "text", "logical", "if", "date", "time", "tra cuu"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Excel),
        id: "formulas_eng_info_compat",
        label: "Engineering, Information, Web & Compatibility Functions",
        keywords: &["engineering", "information", "compatibility", "cube", "web", "iserror", "type", "ky thuat"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Excel),
        id: "tables_pivot_data",
        label: "Tables, PivotTables, Sort, Filter & Data",
        keywords: &["table", "pivot", "data", "sort", "filter", "slicer", "validation", "query", "bang", "loc du lieu"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Excel),
        id: "charts_insert",
        label: "Charts, Sparklines & Visual Insert",
        keywords: &["chart", "sparkline", "graph", "plot", "series", "bieu do"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Excel),
        id: "layout_view_review",
        label: "Sheet Layout, Views, Auditing & Protection",
        keywords: &["layout", "view", "review", "freeze", "protect", "comment", "auditing", "page", "bao ve"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Excel),
        id: "file_workbook",
        label: "Workbook Lifecycle, Macros & Export",
        keywords: &["file", "workbook", "save", "export", "print", "macro", "automate", "xuat file"],
    },
];

const POWERPOINT_SUBDOMAINS: &[SubtoolSubdomain] = &[
    SubtoolSubdomain {
        domain: Some(AppDomain::PowerPoint),
        id: "slides_sections",
        label: "Slides, Sections & Slide Layouts",
        keywords: &["slide", "section", "layout", "duplicate", "reorder", "trang chieu"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::PowerPoint),
        id: "shapes_text",
        label: "Shapes, Text Formatting & Arrange",
        keywords: &["shape", "text", "font", "paragraph", "arrange", "align", "group", "hinh khoi", "van ban"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::PowerPoint),
        id: "tables_media",
        label: "Tables, Charts, SmartArt & Media",
        keywords: &["table", "chart", "smartart", "diagram", "picture", "image", "media", "video", "audio", "bang", "bieu do"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::PowerPoint),
        id: "animations_transitions",
        label: "Animations, Transitions & Playback Timing",
        keywords: &["animation", "transition", "timing", "playback", "effect", "hieu ung", "chuyen canh"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::PowerPoint),
        id: "design_theme",
        label: "Themes, Variants, Slide Master & Background",
        keywords: &["design", "theme", "variant", "master", "background", "giao dien", "mau slide"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::PowerPoint),
        id: "review_file",
        label: "Review, Comments, Slide Show & File Export",
        keywords: &["review", "comment", "compare", "file", "export", "slideshow", "view", "trinh chieu", "xuat"],
    },
];

const PDF_SUBDOMAINS: &[SubtoolSubdomain] = &[
    SubtoolSubdomain {
        domain: Some(AppDomain::Pdf),
        id: "document_lifecycle",
        label: "Document Open/Save, Export, Print & Content",
        keywords: &["doc", "file", "open", "save", "export", "print", "view", "vector", "tai lieu", "xuat"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Pdf),
        id: "pages_bookmarks",
        label: "Pages, Split/Merge, Rotate & Bookmarks",
        keywords: &["page", "bookmark", "split", "merge", "rotate", "crop", "tach trang", "gop trang"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Pdf),
        id: "text_ocr",
        label: "Text Extraction, Search & OCR",
        keywords: &["text", "ocr", "extract", "recognize", "search", "trich xuat", "nhan dang"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Pdf),
        id: "forms_annotations",
        label: "Forms, Comments, Stamps & Links",
        keywords: &["form", "comment", "annotation", "stamp", "fill", "link", "bieu mau", "chu thich"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Pdf),
        id: "security_redaction",
        label: "Signatures, Redaction, Watermarks & Protection",
        keywords: &["sign", "redact", "watermark", "protect", "encrypt", "password", "che mo", "chu ky"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Pdf),
        id: "accessibility_measure",
        label: "Accessibility, Tags, Measure & Standards",
        keywords: &["accessibility", "a11y", "measure", "tag", "prepress", "pdfa", "do dac"],
    },
];

const AUTOCAD_SUBDOMAINS: &[SubtoolSubdomain] = &[
    SubtoolSubdomain {
        domain: Some(AppDomain::AutoCad),
        id: "drawing_geometry",
        label: "2D/3D Drawing Entities & Geometry",
        keywords: &["draw", "line", "polyline", "circle", "arc", "rect", "spline", "hatch", "ve", "duong thang"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::AutoCad),
        id: "modify_edit",
        label: "Modify, Transform, Trim, Array & Constraints",
        keywords: &["modify", "move", "copy", "rotate", "scale", "trim", "extend", "fillet", "offset", "array", "chinh sua"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::AutoCad),
        id: "layers_blocks_styles",
        label: "Layers, Blocks, Xrefs, Groups & Styles",
        keywords: &["layer", "block", "xref", "group", "linetype", "attribute", "purge", "lop ban ve", "khoi"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::AutoCad),
        id: "annotation_dimension",
        label: "Dimensions, Leaders, Text & Tables",
        keywords: &["dimension", "dim", "leader", "text", "table", "annotation", "kich thuoc", "ghi chu"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::AutoCad),
        id: "viewport_layout",
        label: "Viewports, Layouts, Zoom, UCS & Drafting Aids",
        keywords: &["view", "viewport", "layout", "zoom", "pan", "ucs", "snap", "grid", "ortho", "khung nhin"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::AutoCad),
        id: "file_inspect",
        label: "File I/O, Plot, Audit, Measure & Scripts",
        keywords: &["file", "plot", "export", "dxf", "audit", "measure", "compare", "script", "sysvar", "xuat"],
    },
];

const FIG_SUBDOMAINS: &[SubtoolSubdomain] = &[
    SubtoolSubdomain {
        domain: Some(AppDomain::Fig),
        id: "frames_boards_layout",
        label: "Frames, Boards, Auto Layout & Alignment",
        keywords: &["frame", "board", "layout", "arrange", "transform", "page", "group", "khung"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Fig),
        id: "vectors_shapes",
        label: "Vector Paths, Shapes, Fills & Strokes",
        keywords: &["vector", "shape", "boolean", "stroke", "fill", "node", "image", "duong ve"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Fig),
        id: "text_styles",
        label: "Typography, Text & Visual Styles/Effects",
        keywords: &["text", "font", "style", "effect", "shadow", "blur", "chu"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Fig),
        id: "components_variables",
        label: "Components, Variants, Variables & Libraries",
        keywords: &["component", "variable", "library", "instance", "token", "widget", "thanh phan"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Fig),
        id: "prototype_collab",
        label: "Prototyping, Motion, Dev Inspect & Collaboration",
        keywords: &["prototype", "collab", "comment", "branch", "version", "dev", "inspect", "motion"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Fig),
        id: "file_view_tools",
        label: "File Export, View Panels, Selection & Plugins",
        keywords: &["file", "view", "pref", "tool", "plugin", "export", "select", "xuat"],
    },
];

const PHOTO_SUBDOMAINS: &[SubtoolSubdomain] = &[
    SubtoolSubdomain {
        domain: Some(AppDomain::Photo),
        id: "layers_masks",
        label: "Layers, Masks, Channels & Smart Objects",
        keywords: &["layer", "mask", "channel", "smart object", "layercomp", "lop", "mat na"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Photo),
        id: "filters_effects",
        label: "Filters, Blur, Sharpen & Layer Styles",
        keywords: &["filter", "blur", "gaussian", "sharpen", "effect", "style", "shadow", "lam mo"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Photo),
        id: "color_adjustments",
        label: "Color Adjustments, Curves, Gradients & Swatches",
        keywords: &["color", "adjustment", "curves", "levels", "hue", "gradient", "swatches", "mau sac"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Photo),
        id: "typography",
        label: "Type, Fonts & OpenType Features",
        keywords: &["type", "font", "text", "opentype", "glyph", "chu"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Photo),
        id: "canvas_transform",
        label: "Canvas, Crop, Resize, Transform & Selections",
        keywords: &["image", "canvas", "crop", "resize", "rotate", "transform", "select", "align", "cat anh", "kich thuoc"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Photo),
        id: "paint_retouch",
        label: "Paint, Brushes, Paths, Shapes & Retouching",
        keywords: &["paint", "brush", "clone", "retouch", "path", "shape", "pattern", "co ve"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Photo),
        id: "file_document_view",
        label: "File I/O, Document, History, Actions & View",
        keywords: &["file", "document", "export", "history", "actions", "view", "prefs", "xuat anh"],
    },
];

const FILM_SUBDOMAINS: &[SubtoolSubdomain] = &[
    SubtoolSubdomain {
        domain: Some(AppDomain::Film),
        id: "timeline_clips",
        label: "Timeline, Sequences, Clips, Trim & Playhead",
        keywords: &["timeline", "sequence", "clip", "trim", "cut", "playhead", "edit", "dong thoi gian"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Film),
        id: "graphics_masks",
        label: "Graphics, Titles, Masks & Labels",
        keywords: &["graphics", "mask", "title", "label", "shape", "do hoa"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Film),
        id: "captions_audio",
        label: "Captions, Transcripts, Audio Mixer & TTS",
        keywords: &["caption", "subtitle", "audio", "mixer", "sound", "transcript", "tts", "phu de", "am thanh"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Film),
        id: "effects_transitions",
        label: "Effects, Transitions, Lumetri Color & LUTs",
        keywords: &["effect", "transition", "lumetri", "lut", "color", "preset", "hieu ung", "mau"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Film),
        id: "project_media",
        label: "Project Bins, Media Browser, Multicam & Markers",
        keywords: &["project", "media", "multicam", "source", "marker", "script", "du an"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Film),
        id: "file_export",
        label: "File I/O, Export, Render & Preferences",
        keywords: &["file", "export", "render", "prefs", "shortcut", "history", "xuat video"],
    },
];

const EFFECT_SUBDOMAINS: &[SubtoolSubdomain] = &[
    SubtoolSubdomain {
        domain: Some(AppDomain::Effect),
        id: "comp_layers_3d",
        label: "Compositions, Layers, Text, Shapes, Cameras & Lights",
        keywords: &[
            "comp", "composition", "layer", "text", "shape", "path", "camera", "light", "3d",
            "solid", "null", "precomp", "blend", "parent",
        ],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Effect),
        id: "effects_masks_roto",
        label: "Visual Effects, Masks, Roto, Paint, Tracking & Puppet",
        keywords: &[
            "effect", "glow", "blur", "mask", "matte", "roto", "paint", "track", "warp", "puppet",
            "face", "liquify", "material", "keying", "ky xao",
        ],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Effect),
        id: "animation_keyframes",
        label: "Keyframes, Properties, Expressions, Time & Playback",
        keywords: &[
            "keyframe", "keys", "prop", "property", "anim", "expression", "time", "playback",
            "motion", "marker", "chuyen dong",
        ],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Effect),
        id: "file_render_io",
        label: "File I/O, Render Queue, Footage, Templates & Essential Graphics",
        keywords: &[
            "file", "import", "export", "render", "renderqueue", "footage", "project", "template",
            "essential", "library", "lottie", "aep", "ecproj", "prores", "alpha",
        ],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Effect),
        id: "view_app_edit",
        label: "Edit, View, Window, Scripts, Shortcuts & Preferences",
        keywords: &[
            "edit", "view", "window", "help", "app", "prefs", "shortcut", "script", "scriptui",
            "history", "engine",
        ],
    },
];

const MAIL_SUBDOMAINS: &[SubtoolSubdomain] = &[
    SubtoolSubdomain {
        domain: Some(AppDomain::Mail),
        id: "mailbox_messages",
        label: "Mailbox, Folders, Tags & Message Actions",
        keywords: &["mailbox", "inbox", "folder", "tag", "delete", "move", "hop thu"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Mail),
        id: "compose_send",
        label: "Compose, Reply, Attachments & Signatures",
        keywords: &["compose", "send", "reply", "forward", "attachment", "signature", "soan mail", "gui mail"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Mail),
        id: "calendar_tasks",
        label: "Calendar, Meetings, Tasks & Reminders",
        keywords: &["calendar", "meeting", "appointment", "task", "reminder", "lich", "cuoc hop"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Mail),
        id: "contacts_people",
        label: "Contacts, People & Address Book",
        keywords: &["people", "contact", "address", "danh ba"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Mail),
        id: "sync_rules_account",
        label: "Send/Receive, Sync, Rules, Junk & Account",
        keywords: &["sync", "send/receive", "rule", "account", "junk", "options", "dong bo"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Mail),
        id: "view_file",
        label: "Views, Search, Reading Pane & File Export",
        keywords: &["view", "pane", "search", "find", "file", "export", "tim kiem"],
    },
];

const NOTE_SUBDOMAINS: &[SubtoolSubdomain] = &[
    SubtoolSubdomain {
        domain: Some(AppDomain::Note),
        id: "notebooks_pages",
        label: "Notebooks, Sections, Pages & Nodes",
        keywords: &["notebook", "section", "page", "node", "so tay", "ghi chu"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Note),
        id: "search_tags_tasks",
        label: "Search, Tags, Tasks, Tree & OCR",
        keywords: &["search", "tag", "task", "tree", "ocr", "tim kiem"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Note),
        id: "media_ink",
        label: "Voice Notes & Ink Drawing",
        keywords: &["voice", "ink", "audio", "draw", "giong noi"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Note),
        id: "export_backup_settings",
        label: "Export, Backup, Cloud & Settings",
        keywords: &["export", "backup", "settings", "cloud", "recycle", "sao luu", "xuat"],
    },
];

const SOLID_SUBDOMAINS: &[SubtoolSubdomain] = &[
    SubtoolSubdomain {
        domain: Some(AppDomain::Solid),
        id: "model_assembly",
        label: "3D Features, Bodies, Joints & Assemblies",
        keywords: &["extrude", "revolve", "solid", "assembly", "joint", "mate", "part", "khoi 3d"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Solid),
        id: "sketching_constraints",
        label: "2D Sketches, Profiles & Geometric Constraints",
        keywords: &["sketch", "profile", "constraint", "dimension", "phac thao", "rang buoc"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Solid),
        id: "surface_sheet_frame",
        label: "Surfaces, Freeform, Sheet Metal, Weldments & Frames",
        keywords: &["surface", "form", "sheet", "weld", "frame", "plastic", "route", "be mat"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Solid),
        id: "timeline_parameters",
        label: "Parametric Timeline, Expressions & Configurations",
        keywords: &["timeline", "parameter", "expr", "config", "tham so", "lich su"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Solid),
        id: "drawing_annotation",
        label: "2D Engineering Drawings, Annotations & Markups",
        keywords: &["drawing", "annotation", "markup", "note", "bend", "ban ve ky thuat"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Solid),
        id: "inspection_bom",
        label: "Interference, Mass Properties & BOM",
        keywords: &["interference", "mass", "bom", "measure", "inspect", "diagnostics", "kiem tra"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Solid),
        id: "rendering_appearance",
        label: "Rendering, Materials, Appearances & Lighting",
        keywords: &["render", "appearance", "material", "canvas", "light", "camera", "decal", "vat lieu"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Solid),
        id: "export_mesh",
        label: "STEP/STL Export, Mesh, File & Document I/O",
        keywords: &["step", "stl", "iges", "mesh", "export", "file", "document", "xuat"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Solid),
        id: "workspace_view_ui",
        label: "Views, Panels, Selection, Libraries & Plugins",
        keywords: &["view", "tab", "panel", "browser", "library", "plugin", "settings", "select"],
    },
];

const VECTOR_SUBDOMAINS: &[SubtoolSubdomain] = &[
    SubtoolSubdomain {
        domain: Some(AppDomain::Vector),
        id: "vector_paths",
        label: "Bezier Paths, Shapes, Objects & Boolean Ops",
        keywords: &["path", "bezier", "anchor", "shape", "object", "boolean", "curve", "duong ve"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Vector),
        id: "styling_brand",
        label: "Stroke, Fill, Paint, Brushes & Brand Swatches",
        keywords: &["stroke", "fill", "color", "gradient", "paint", "brush", "swatch", "mau"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Vector),
        id: "typography_text",
        label: "Typography, Text Frames, Fonts & Styles",
        keywords: &["type", "text", "font", "glyph", "charstyle", "parastyle", "chu"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Vector),
        id: "effects_symbols_3d",
        label: "Effects, Symbols, Graphs, Perspective & Trace",
        keywords: &["effect", "symbol", "graph", "perspective", "3d", "trace", "variable", "hieu ung"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Vector),
        id: "layers_selection",
        label: "Layers, Selection, Alignment, Guides & Grids",
        keywords: &["layer", "select", "align", "guide", "grid", "ruler", "snap", "lop"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Vector),
        id: "export_raster",
        label: "SVG/EPS/PDF Export, Print, Artboards & File I/O",
        keywords: &["svg", "eps", "export", "raster", "png", "artboard", "file", "print", "xuat"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Vector),
        id: "window_view_panels",
        label: "Workspace Windows, Views & Inspector Panels",
        keywords: &["window", "view", "panel", "zoom", "workspace", "cua so"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Vector),
        id: "ui_tools_prefs",
        label: "UI Controls, Toolbars, Shortcuts & Preferences",
        keywords: &["ui", "tool", "toolbar", "shortcut", "pref", "help", "learn"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Vector),
        id: "addons_edit_automation",
        label: "Add-ons, Plugins, Libraries, Scripts & Edit History",
        keywords: &["addon", "plugin", "library", "script", "action", "edit", "clipboard", "batch"],
    },
];

const RESEARCH_SUBDOMAINS: &[SubtoolSubdomain] = &[
    SubtoolSubdomain {
        domain: Some(AppDomain::WebResearch),
        id: "web_search",
        label: "Multi-Engine Web Search & Deduplication",
        keywords: &["search", "query", "tavily", "exa", "brave", "searxng", "ddg"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::WebResearch),
        id: "url_extraction",
        label: "SSRF-Safe URL Fetch & Markdown Extraction",
        keywords: &["fetch", "read", "url", "html", "markdown", "extract"],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::WebResearch),
        id: "deep_synthesis",
        label: "Deep Research Orchestration & Cross-Verification",
        keywords: &["deep", "research", "synthesize", "citations", "report"],
    },
];

const ZALO_SUBDOMAINS: &[SubtoolSubdomain] = &[
    SubtoolSubdomain {
        domain: Some(AppDomain::Zalo),
        id: "threads_messages",
        label: "Threads, Unread Triage, History & Message Search",
        keywords: &[
            "status", "thread", "unread", "message", "search", "history", "hoi thoai", "chua doc",
            "doc tin nhan", "tim tin nhan",
        ],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Zalo),
        id: "send_schedule",
        label: "Send Messages, Files, Scheduling & Read Receipts",
        keywords: &[
            "send", "file", "schedule", "cancel", "mark_read", "gui", "hen gio", "huy lich",
            "da doc", "giao viec",
        ],
    },
    SubtoolSubdomain {
        domain: Some(AppDomain::Zalo),
        id: "config_privacy_autoreply",
        label: "Privacy Consent & Keyword Auto-Reply Rules",
        keywords: &[
            "privacy", "consent", "autoreply", "auto_reply", "rule", "quyen rieng tu",
            "tu dong tra loi",
        ],
    },
];

/// Returns all canonical functional sub-domains defined for `domain`.
pub fn subdomains_for_domain(domain: AppDomain) -> &'static [SubtoolSubdomain] {
    match domain {
        AppDomain::Word => WORD_SUBDOMAINS,
        AppDomain::Excel => EXCEL_SUBDOMAINS,
        AppDomain::PowerPoint => POWERPOINT_SUBDOMAINS,
        AppDomain::Pdf => PDF_SUBDOMAINS,
        AppDomain::AutoCad => AUTOCAD_SUBDOMAINS,
        AppDomain::Fig => FIG_SUBDOMAINS,
        AppDomain::Photo => PHOTO_SUBDOMAINS,
        AppDomain::Film => FILM_SUBDOMAINS,
        AppDomain::Effect => EFFECT_SUBDOMAINS,
        AppDomain::Mail => MAIL_SUBDOMAINS,
        AppDomain::Note => NOTE_SUBDOMAINS,
        AppDomain::Solid => SOLID_SUBDOMAINS,
        AppDomain::Vector => VECTOR_SUBDOMAINS,
        AppDomain::WebResearch => RESEARCH_SUBDOMAINS,
        AppDomain::Zalo => ZALO_SUBDOMAINS,
    }
}

/// Iterates over every canonical sub-domain across all 12 [`AppDomain`]s.
pub fn all_subdomains() -> impl Iterator<Item = &'static SubtoolSubdomain> {
    AppDomain::all()
        .iter()
        .flat_map(|&d| subdomains_for_domain(d).iter())
}

/// Looks up a canonical sub-domain specification within `domain` (case-insensitive,
/// tolerating hyphens/spaces instead of underscores).
pub fn find_subdomain(domain: AppDomain, raw_id: &str) -> Option<&'static SubtoolSubdomain> {
    let norm = normalize_key(raw_id);
    if norm.is_empty() {
        return None;
    }
    subdomains_for_domain(domain)
        .iter()
        .find(|s| s.id == norm)
}

/// Normalizes a user/LLM-supplied `subdomain` filter string. When `domain` is `Some(dom)`
/// and matches a canonical sub-domain (or one of its keywords/label tokens), returns the
/// canonical `id`; otherwise returns the normalized `snake_case` identifier.
pub fn normalize_subdomain_filter(domain: Option<AppDomain>, raw: &str) -> Option<String> {
    let norm = normalize_key(raw);
    if norm.is_empty() {
        return None;
    }
    if let Some(dom) = domain {
        if let Some(exact) = find_subdomain(dom, &norm) {
            return Some(exact.id.to_string());
        }
        // Fallback: match if all tokens in `norm` appear in `id` or `keywords`.
        let mut best: Option<(&'static str, usize)> = None;
        for spec in subdomains_for_domain(dom) {
            if spec.id.contains(&norm)
                || spec
                    .keywords
                    .iter()
                    .any(|kw| normalize_key(kw) == norm)
            {
                let score = spec.id.len();
                if best.is_none_or(|(_, b)| score < b) {
                    best = Some((spec.id, score));
                }
            }
        }
        if let Some((id, _)) = best {
            return Some(id.to_string());
        }
    }
    Some(norm)
}

/// Deterministically classifies a Tier-2 subtool `(domain, server_id, subtool_id, category, kind)`
/// into a canonical functional sub-domain identifier.
///
/// Covers 100% of all 9,638 bundled Craft subtools across all 13 Tier-2 bundled Craft apps,
/// falling back to [`GENERAL_SUBDOMAIN`] (`"general"`) only for unknown/custom external servers.
pub fn classify_subdomain(
    domain: Option<AppDomain>,
    server_id: &str,
    subtool_id: &str,
    category: &str,
    kind: SubtoolKind,
) -> &'static str {
    let resolved_domain = domain.or_else(|| AppDomain::from_server_id(server_id));
    let Some(dom) = resolved_domain else {
        return GENERAL_SUBDOMAIN;
    };

    let sid_owned = subtool_id.trim().to_ascii_lowercase();
    let sid = sid_owned.trim_start_matches('-');
    let cat = category.trim().to_ascii_lowercase();

    match dom {
        AppDomain::Word => classify_word(sid, &cat),
        AppDomain::Excel => classify_excel(sid, &cat, kind),
        AppDomain::PowerPoint => classify_powerpoint(sid, &cat),
        AppDomain::Pdf => classify_pdf(sid, &cat),
        AppDomain::AutoCad => classify_autocad(sid, &cat),
        AppDomain::Fig => classify_fig(sid, &cat),
        AppDomain::Photo => classify_photo(sid, &cat),
        AppDomain::Film => classify_film(sid, &cat),
        AppDomain::Effect => classify_effect(sid, &cat),
        AppDomain::Mail => classify_mail(sid, &cat),
        AppDomain::Note => classify_note(sid, &cat),
        AppDomain::Solid => classify_solid(sid, &cat),
        AppDomain::Vector => classify_vector(sid, &cat),
        AppDomain::WebResearch => classify_research(sid, &cat),
        AppDomain::Zalo => classify_zalo(sid, &cat),
    }
}

fn classify_zalo(sid: &str, cat: &str) -> &'static str {
    if contains_any(cat, &["privacy", "consent", "autoreply", "auto_reply", "rule"])
        || contains_any(sid, &["privacy", "autoreply", "auto_reply"])
    {
        return "config_privacy_autoreply";
    }
    if contains_any(cat, &["send", "file", "schedule", "cancel", "outbound", "receipt"])
        || contains_any(sid, &["send", "schedule", "cancel", "mark_read"])
    {
        if sid.contains("list_scheduled") {
            return "threads_messages";
        }
        return "send_schedule";
    }
    "threads_messages"
}

fn classify_research(sid: &str, cat: &str) -> &'static str {
    if contains_any(cat, &["deep", "synthesis", "report"]) || sid.contains("deep") {
        return "deep_synthesis";
    }
    if contains_any(cat, &["fetch", "read", "url", "extract"]) || sid.contains("read") || sid.contains("url") {
        return "url_extraction";
    }
    "web_search"
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn starts_with_any(haystack: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|p| haystack.starts_with(p))
}

fn normalize_key(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut prev_underscore = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_underscore = false;
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

fn classify_word(sid: &str, cat: &str) -> &'static str {
    if contains_any(
        cat,
        &[
            "table",
            "insert",
            "illustration",
            "picture",
            "shape",
            "smartart",
            "chart",
            "equation",
            "symbol",
            "link",
            "draw",
            "media",
        ],
    ) || starts_with_any(
        sid,
        &[
            "table.",
            "insert.",
            "equation.",
            "draw.",
            "picture.",
            "shape.",
            "smartart.",
            "chart.",
        ],
    ) {
        return "tables_insert";
    }
    if contains_any(
        cat,
        &[
            "review",
            "reference",
            "citation",
            "footnote",
            "endnote",
            "bibliography",
            "comment",
            "tracking",
            "changes",
            "proofing",
            "speech",
            "accessibility",
            "mailings",
            "index",
            "table of contents",
            "table of authorities",
            "caption",
            "compare",
            "developer",
            "agent",
        ],
    ) || starts_with_any(
        sid,
        &[
            "review.",
            "references.",
            "mailings.",
            "developer.",
            "agents.",
            "citations.",
        ],
    ) {
        return "review_references";
    }
    if contains_any(
        cat,
        &[
            "file",
            "export",
            "print",
            "options",
            "info",
            "save",
            "new",
            "open",
            "share",
            "account",
            "templates",
            "macros",
            "organizer",
            "quick access",
        ],
    ) || starts_with_any(sid, &["file.", "print.", "macros.", "qat."])
    {
        return "file_export";
    }
    if contains_any(
        cat,
        &[
            "page",
            "layout",
            "header",
            "footer",
            "view",
            "zoom",
            "window",
            "navigation",
            "outlin",
            "reading",
            "margin",
            "arrange",
            "dark mode",
            "immersive",
            "status bar",
            "title bar",
            "display",
            "show",
        ],
    ) || starts_with_any(
        sid,
        &[
            "layout.",
            "page.",
            "view.",
            "outline.",
            "navigation.",
            "header",
            "footer",
            "arrange.",
            "reading.",
            "window.",
        ],
    ) {
        return "page_layout";
    }
    if contains_any(
        cat,
        &[
            "font",
            "style",
            "design",
            "formatting",
            "theme",
            "color",
            "background",
            "underline",
            "text effects",
            "bullet",
            "numbering",
            "multilevel",
            "spacing",
            "border",
        ],
    ) || starts_with_any(sid, &["styles.", "format.", "design.", "font."])
    {
        return "formatting_styles";
    }
    "text_editing"
}

fn classify_excel(sid: &str, cat: &str, kind: SubtoolKind) -> &'static str {
    if kind == SubtoolKind::Function {
        if contains_any(cat, &["mathtrig", "math", "trig"]) || matches!(sid, "sum" | "average") {
            return "formulas_math_trig";
        }
        if contains_any(cat, &["statistical", "financial"]) {
            return "formulas_stats_financial";
        }
        if contains_any(cat, &["lookup", "text", "logical", "datetime", "database"]) {
            return "formulas_lookup_text_logic";
        }
        return "formulas_eng_info_compat";
    }
    if cat.contains("chart") || starts_with_any(sid, &["chart.", "insert.chart", "sparkline"]) {
        return "charts_insert";
    }
    if contains_any(
        cat,
        &[
            "pivot",
            "data",
            "table",
            "sort",
            "filter",
            "slicer",
            "query",
            "cube",
            "outline",
            "subtotal",
            "group",
            "what-if",
            "validation",
            "forecast",
        ],
    ) || starts_with_any(sid, &["data.", "pivot", "table.", "slicer.", "query."])
    {
        return "tables_pivot_data";
    }
    if contains_any(
        cat,
        &[
            "file",
            "workbook",
            "print",
            "export",
            "save",
            "open",
            "new",
            "macro",
            "automate",
            "script",
            "share",
            "info",
            "options",
        ],
    ) || starts_with_any(sid, &["file.", "workbook.", "macro.", "automate.", "print."])
    {
        return "file_workbook";
    }
    if contains_any(
        cat,
        &[
            "layout",
            "page",
            "view",
            "review",
            "window",
            "zoom",
            "freeze",
            "split",
            "protect",
            "comment",
            "note",
            "sheet",
            "draw",
            "formula",
            "auditing",
            "calculate",
        ],
    ) || starts_with_any(
        sid,
        &[
            "view.",
            "page",
            "review.",
            "formulas.",
            "sheet.",
            "window.",
            "draw.",
        ],
    ) {
        return "layout_view_review";
    }
    "cells_ranges"
}

fn classify_powerpoint(sid: &str, cat: &str) -> &'static str {
    if contains_any(cat, &["animation", "transition", "timing", "playback"])
        || starts_with_any(sid, &["animation.", "transition.", "playback.", "timing."])
    {
        return "animations_transitions";
    }
    if contains_any(
        cat,
        &[
            "design",
            "theme",
            "variant",
            "master",
            "background",
            "customize",
        ],
    ) || starts_with_any(sid, &["design.", "master.", "theme."])
    {
        return "design_theme";
    }
    if contains_any(
        cat,
        &[
            "table",
            "media",
            "picture",
            "image",
            "video",
            "audio",
            "chart",
            "diagram",
            "smartart",
            "insert",
            "illustration",
            "link",
        ],
    ) || starts_with_any(
        sid,
        &[
            "table.",
            "media.",
            "picture.",
            "chart.",
            "smartart.",
            "insert.",
        ],
    ) {
        return "tables_media";
    }
    if contains_any(
        cat,
        &[
            "review",
            "comment",
            "compare",
            "proofing",
            "language",
            "file",
            "export",
            "print",
            "save",
            "open",
            "view",
            "show",
            "window",
            "guide",
            "slide show",
        ],
    ) || starts_with_any(
        sid,
        &[
            "file.",
            "review.",
            "comment.",
            "view.",
            "slideshow.",
            "guide.",
        ],
    ) {
        return "review_file";
    }
    if contains_any(cat, &["slide", "section", "outline", "layout", "sorter"])
        || starts_with_any(sid, &["slide.", "section."])
    {
        return "slides_sections";
    }
    "shapes_text"
}

fn classify_pdf(sid: &str, cat: &str) -> &'static str {
    if contains_any(cat, &["ocr", "text", "font", "content", "type"])
        || starts_with_any(sid, &["ocr", "text", "doc_extract_text"])
    {
        return "text_ocr";
    }
    if contains_any(
        cat,
        &["form", "comment", "annot", "markup", "stamp", "fill", "link", "widget"],
    ) || starts_with_any(sid, &["form", "comment", "annot", "stamp", "link", "fill"])
    {
        return "forms_annotations";
    }
    if contains_any(
        cat,
        &[
            "sign",
            "redact",
            "protect",
            "security",
            "encrypt",
            "cert",
            "watermark",
            "password",
            "sanitize",
        ],
    ) || starts_with_any(sid, &["sign", "redact", "protect", "security", "watermark"])
    {
        return "security_redaction";
    }
    if contains_any(
        cat,
        &[
            "accessibility",
            "a11y",
            "measure",
            "tag",
            "prepress",
            "pdfa",
            "standards",
            "compare",
            "preflight",
        ],
    ) || starts_with_any(
        sid,
        &["a11y", "accessibility", "measure", "tag", "prepress", "pdfa"],
    ) {
        return "accessibility_measure";
    }
    if contains_any(
        cat,
        &[
            "page",
            "bookmark",
            "outline",
            "thumbnail",
            "header",
            "footer",
            "split",
            "merge",
            "rotate",
            "crop",
        ],
    ) || starts_with_any(sid, &["page", "bookmark"])
    {
        return "pages_bookmarks";
    }
    "document_lifecycle"
}

fn classify_autocad(sid: &str, cat: &str) -> &'static str {
    if contains_any(
        cat,
        &[
            "dimension",
            "dimstyle",
            "dimoverride",
            "annovisible",
            "text",
            "leader",
            "table",
            "annot",
        ],
    ) || starts_with_any(
        sid,
        &[
            "dim",
            "mleader",
            "leader",
            "qleader",
            "table",
            "text",
            "mtext",
            "anno",
            "tolerance",
            "style",
            "counttable",
            "pastetable",
            "eattext",
        ],
    ) {
        return "annotation_dimension";
    }
    if contains_any(
        cat,
        &[
            "layer",
            "block",
            "grip",
            "style",
            "linetype",
            "xref",
            "group",
            "properties",
            "attr",
        ],
    ) || starts_with_any(
        sid,
        &[
            "lay",
            "layer",
            "block",
            "wblock",
            "minsert",
            "bclose",
            "bsave",
            "xref",
            "group",
            "grip",
            "ltscale",
            "linetype",
            "att",
            "chprop",
            "change",
            "purge",
        ],
    ) {
        return "layers_blocks_styles";
    }
    if contains_any(
        cat,
        &[
            "view",
            "layout",
            "viewport",
            "vports",
            "window",
            "zoom",
            "pan",
            "ucs",
            "grid",
            "snap",
            "ortho",
            "polar",
            "isodraft",
            "isoplane",
            "osnap",
            "otrack",
            "3dorbit",
        ],
    ) || starts_with_any(
        sid,
        &[
            "view",
            "vport",
            "layout",
            "zoom",
            "pan",
            "dview",
            "ucs",
            "mspace",
            "pspace",
            "mview",
            "grid",
            "snap",
            "ortho",
            "polar",
            "iso",
            "osnap",
            "otrack",
            "3dorbit",
            "vplayer",
            "menubar",
            "toolbar",
            "dynmode",
            "qpmode",
        ],
    ) {
        return "viewport_layout";
    }
    if contains_any(
        cat,
        &[
            "file",
            "document",
            "compare",
            "audit",
            "recover",
            "plot",
            "publish",
            "export",
            "import",
            "tools",
            "script",
            "lisp",
            "sysvar",
            "measure",
            "usage",
            "share",
            "getvar",
            "units",
            "ai",
            "count",
        ],
    ) || starts_with_any(
        sid,
        &[
            "file",
            "open",
            "save",
            "new",
            "close",
            "plot",
            "audit",
            "recover",
            "compare",
            "measure",
            "getvar",
            "setvar",
            "sysvar",
            "lisp",
            "script",
            "units",
            "usage",
            "share",
            "reinit",
            "attach",
            "image",
            "datalink",
            "xclip",
            "countlist",
            "transparencydisplay",
            "lwdisplay",
            "pickstyle",
            "selectioncycling",
        ],
    ) {
        return "file_inspect";
    }
    if contains_any(cat, &["modify", "edit", "constraints", "qselect"])
        || starts_with_any(
            sid,
            &[
                "erase",
                "copy",
                "move",
                "rotate",
                "scale",
                "mirror",
                "offset",
                "trim",
                "extend",
                "fillet",
                "chamfer",
                "array",
                "stretch",
                "break",
                "join",
                "explode",
                "pedit",
                "splinedit",
                "hatch",
                "undo",
                "redo",
                "mredo",
                "oops",
                "select",
                "draworder",
                "reverse",
                "geomconstraint",
                "dimconstraint",
                "constraint",
                "dclinear",
            ],
        )
    {
        return "modify_edit";
    }
    "drawing_geometry"
}

fn classify_fig(sid: &str, cat: &str) -> &'static str {
    if contains_any(
        cat,
        &["vector", "shape", "pen", "path", "boolean", "stroke", "fill", "node", "image", "paint"],
    ) || starts_with_any(
        sid,
        &[
            "vector.",
            "shape.",
            "stroke.",
            "fill.",
            "node.",
            "image.",
            "draw.",
            "boolean.",
        ],
    ) {
        return "vectors_shapes";
    }
    if contains_any(cat, &["text", "font", "style", "effect"])
        || starts_with_any(sid, &["text.", "style.", "effect.", "font."])
    {
        return "text_styles";
    }
    if contains_any(
        cat,
        &[
            "component",
            "variable",
            "library",
            "instance",
            "variant",
            "token",
            "codeconnect",
            "widget",
        ],
    ) || starts_with_any(
        sid,
        &[
            "component.",
            "variable.",
            "library.",
            "instance.",
            "token.",
            "widget.",
            "codeconnect.",
        ],
    ) {
        return "components_variables";
    }
    if contains_any(
        cat,
        &[
            "proto",
            "collab",
            "comment",
            "branch",
            "version",
            "motion",
            "inspect",
            "dev",
            "annotation",
            "share",
        ],
    ) || starts_with_any(
        sid,
        &[
            "proto.",
            "collab.",
            "comment.",
            "branch.",
            "version.",
            "motion.",
            "inspect.",
            "dev.",
            "annotation.",
        ],
    ) {
        return "prototype_collab";
    }
    if contains_any(
        cat,
        &[
            "file",
            "view",
            "pref",
            "tool",
            "plugin",
            "help",
            "doc",
            "export",
            "edit",
            "select",
            "zoom",
            "panel",
            "guide",
        ],
    ) || starts_with_any(
        sid,
        &[
            "file.",
            "view.",
            "pref.",
            "tool.",
            "plugin.",
            "help.",
            "doc.",
            "select.",
            "edit.",
            "zoom.",
        ],
    ) {
        return "file_view_tools";
    }
    "frames_boards_layout"
}

fn classify_photo(sid: &str, cat: &str) -> &'static str {
    // Specific Layer sub-menus first so `layers_masks` stays focused & balanced.
    if contains_any(cat, &["layer style", "smart filter"]) {
        return "filters_effects";
    }
    if contains_any(cat, &["new adjustment layer", "new fill layer"]) {
        return "color_adjustments";
    }
    if contains_any(cat, &["layer > align", "layer > distribute"]) {
        return "canvas_transform";
    }
    if contains_any(
        cat,
        &["layer", "mask", "channel", "matting", "smart object", "layercomp"],
    ) || starts_with_any(sid, &["layer.", "mask.", "channel.", "layercomp.", "select.mask"])
    {
        return "layers_masks";
    }
    if contains_any(
        cat,
        &[
            "filter",
            "effect",
            "style",
            "blur",
            "sharpen",
            "noise",
            "distort",
            "render",
            "stylize",
        ],
    ) || starts_with_any(sid, &["filter.", "effect.", "style.", "blur."])
    {
        return "filters_effects";
    }
    if contains_any(
        cat,
        &[
            "adjustment",
            "color",
            "curves",
            "levels",
            "hue",
            "saturation",
            "lut",
            "gradient",
            "swatches",
            "tone",
            "exposure",
            "vibrance",
            "balance",
        ],
    ) || starts_with_any(
        sid,
        &[
            "adjust.",
            "color.",
            "curves.",
            "gradient.",
            "swatches.",
            "image.adjust",
        ],
    ) {
        return "color_adjustments";
    }
    if contains_any(cat, &["type", "font", "text", "opentype", "glyph", "paragraph"])
        || starts_with_any(sid, &["type.", "text.", "font."])
    {
        return "typography";
    }
    if contains_any(
        cat,
        &[
            "paint",
            "brush",
            "clone",
            "retouch",
            "heal",
            "eraser",
            "stamp",
            "pen",
            "path",
            "shape",
            "tool",
            "pattern",
        ],
    ) || starts_with_any(
        sid,
        &[
            "paint.",
            "brush.",
            "clonesource.",
            "path.",
            "shape.",
            "pattern.",
            "tool.",
            "tools.",
        ],
    ) {
        return "paint_retouch";
    }
    if contains_any(
        cat,
        &[
            "image",
            "canvas",
            "transform",
            "crop",
            "rotate",
            "resize",
            "flip",
            "trim",
            "slice",
            "move",
            "align",
            "select",
        ],
    ) || starts_with_any(
        sid,
        &[
            "image.",
            "canvas.",
            "transform.",
            "select.",
            "slice.",
            "move.",
        ],
    ) {
        return "canvas_transform";
    }
    "file_document_view"
}

fn classify_film(sid: &str, cat: &str) -> &'static str {
    if contains_any(cat, &["graphic", "mask", "title", "label", "shape", "text"])
        || starts_with_any(sid, &["graphics.", "masks.", "labels.", "title."])
    {
        return "graphics_masks";
    }
    if contains_any(
        cat,
        &[
            "caption",
            "audio",
            "mixer",
            "sound",
            "transcript",
            "tts",
            "speech",
            "voice",
            "volume",
            "mute",
        ],
    ) || starts_with_any(
        sid,
        &[
            "captions.",
            "audio.",
            "mixer.",
            "clipmixer.",
            "essentialsound.",
            "transcript.",
            "tts.",
        ],
    ) {
        return "captions_audio";
    }
    if contains_any(
        cat,
        &[
            "effect",
            "transition",
            "lumetri",
            "lut",
            "color",
            "preset",
            "keyframe",
            "speed",
            "motion",
        ],
    ) || starts_with_any(
        sid,
        &[
            "effects.",
            "transition.",
            "lumetri.",
            "lut.",
            "colors.",
            "presets.",
        ],
    ) {
        return "effects_transitions";
    }
    if contains_any(
        cat,
        &[
            "project",
            "media",
            "bin",
            "multicam",
            "source",
            "marker",
            "script",
        ],
    ) || starts_with_any(
        sid,
        &[
            "project.",
            "media.",
            "mediabrowser.",
            "multicam.",
            "source.",
            "markers.",
            "script.",
        ],
    ) {
        return "project_media";
    }
    if contains_any(
        cat,
        &[
            "file",
            "export",
            "render",
            "pref",
            "shortcut",
            "history",
            "job",
            "window",
            "view",
        ],
    ) || starts_with_any(
        sid,
        &[
            "file.",
            "export.",
            "prefs.",
            "shortcuts.",
            "history.",
            "jobs.",
        ],
    ) {
        return "file_export";
    }
    "timeline_clips"
}

fn classify_effect(sid: &str, cat: &str) -> &'static str {
    if starts_with_any(
        sid,
        &[
            "effect.",
            "effects.",
            "mask.",
            "roto.",
            "objectmatte.",
            "paint.",
            "liquify.",
            "contentfill.",
            "scopes.",
            "material.",
            "warp.",
            "puppet.",
            "face.",
            "track.",
        ],
    ) || contains_any(
        cat,
        &["effect", "mask", "layer style", "roto", "paint", "track", "matte"],
    ) {
        return "effects_masks_roto";
    }
    if starts_with_any(
        sid,
        &[
            "keys.",
            "prop.",
            "anim.",
            "expr.",
            "time.",
            "playback.",
            "motion.",
            "markers.",
            "timeline.",
        ],
    ) || contains_any(cat, &["animation", "keyframe", "expression", "time"])
    {
        return "animation_keyframes";
    }
    if starts_with_any(
        sid,
        &[
            "file.",
            "renderqueue.",
            "render.",
            "footage.",
            "project.",
            "mediabrowser.",
            "templates.",
            "essential.",
            "library.",
            "item.",
            "jobs.",
            "storage.",
            "cache.",
        ],
    ) || contains_any(
        cat,
        &[
            "file",
            "import",
            "export",
            "render",
            "footage",
            "template",
            "essential",
        ],
    ) {
        return "file_render_io";
    }
    if starts_with_any(
        sid,
        &[
            "view.",
            "window.",
            "help.",
            "app.",
            "prefs.",
            "shortcuts.",
            "script.",
            "scriptui.",
            "learn.",
            "command.",
            "engine.",
            "editor.",
            "journal.",
            "paths.",
            "edit.",
        ],
    ) || contains_any(
        cat,
        &["view", "window", "help", "preference", "shortcut", "script"],
    ) {
        return "view_app_edit";
    }
    "comp_layers_3d"
}

fn classify_mail(sid: &str, cat: &str) -> &'static str {
    if contains_any(
        cat,
        &[
            "compose",
            "message",
            "reply",
            "forward",
            "signature",
            "attachment",
            "basic text",
            "format text",
            "insert",
            "picture",
            "respond",
        ],
    ) || starts_with_any(sid, &["compose.", "signature.", "format.", "insert."])
    {
        return "compose_send";
    }
    if contains_any(
        cat,
        &[
            "calendar",
            "meeting",
            "appointment",
            "task",
            "reminder",
            "journal",
            "note",
        ],
    ) || starts_with_any(
        sid,
        &[
            "calendar.",
            "tasks.",
            "meeting.",
            "appointment.",
            "reminder.",
        ],
    ) {
        return "calendar_tasks";
    }
    if contains_any(cat, &["people", "contact", "address"])
        || starts_with_any(sid, &["people.", "contact."])
    {
        return "contacts_people";
    }
    if contains_any(
        cat,
        &[
            "send / receive",
            "sync",
            "rule",
            "account",
            "info",
            "options",
            "junk",
            "clean up",
            "quick access",
        ],
    ) || starts_with_any(sid, &["sync.", "rules.", "account.", "junk."])
    {
        return "sync_rules_account";
    }
    if contains_any(
        cat,
        &[
            "view",
            "pane",
            "file",
            "open & export",
            "help",
            "navigation",
            "search",
            "find",
        ],
    ) || starts_with_any(sid, &["view.", "file.", "help.", "search.", "edit."])
    {
        return "view_file";
    }
    "mailbox_messages"
}

fn classify_note(sid: &str, cat: &str) -> &'static str {
    if contains_any(
        cat,
        &["search", "tag", "task", "tree", "authors", "calendar", "ocr"],
    ) || starts_with_any(
        sid,
        &[
            "search.",
            "tags.",
            "task.",
            "tree.",
            "authors.",
            "calendar.",
            "ocr.",
        ],
    ) {
        return "search_tags_tasks";
    }
    if contains_any(cat, &["voice", "ink", "audio", "media", "draw"])
        || starts_with_any(sid, &["voice.", "ink."])
    {
        return "media_ink";
    }
    if contains_any(
        cat,
        &[
            "export",
            "backup",
            "settings",
            "cloud",
            "recycle",
            "window",
            "ribbon",
            "alt",
            "open",
        ],
    ) || starts_with_any(
        sid,
        &[
            "export.",
            "backup.",
            "settings.",
            "cloud.",
            "recycle.",
            "window.",
            "ribbon.",
            "alt.",
            "open.",
        ],
    ) {
        return "export_backup_settings";
    }
    "notebooks_pages"
}

fn classify_solid(sid: &str, cat: &str) -> &'static str {
    if starts_with_any(sid, &["sketch.", "profile.", "constraint."]) || contains_any(cat, &["sketch"]) {
        return "sketching_constraints";
    }
    if starts_with_any(
        sid,
        &["drawing.", "annotation.", "bend_note.", "design_notes.", "note.", "markup."],
    ) || contains_any(cat, &["drawing", "annotation"])
    {
        return "drawing_annotation";
    }
    if starts_with_any(
        sid,
        &[
            "export.",
            "mesh.",
            "step.",
            "stl.",
            "file.",
            "document.",
            "doc.",
            "storage.",
            "pointcloud.",
            "scan.",
        ],
    ) || contains_any(cat, &["export", "mesh", "step", "stl", "iges"])
    {
        return "export_mesh";
    }
    if starts_with_any(
        sid,
        &[
            "inspect.",
            "inspect_",
            "bom.",
            "bom_",
            "mass.",
            "mass_",
            "interference.",
            "interference_",
            "measure.",
            "measure_",
            "diagnostics.",
            "generator.",
        ],
    ) || contains_any(cat, &["inspect", "bom", "mass", "interference", "measure"])
    {
        return "inspection_bom";
    }
    if starts_with_any(
        sid,
        &["form.", "surface.", "sheet.", "weld.", "frame.", "plastic.", "route.", "gear."],
    ) || contains_any(cat, &["surface", "sheet metal", "weldment", "frame", "form"])
    {
        return "surface_sheet_frame";
    }
    if starts_with_any(
        sid,
        &["render.", "appearance.", "material.", "canvas.", "light.", "camera.", "decal.", "environment."],
    ) || contains_any(cat, &["render", "appearance", "material"])
    {
        return "rendering_appearance";
    }
    if starts_with_any(sid, &["parameters.", "timeline.", "config.", "expr."])
        || contains_any(cat, &["timeline", "parameter", "configuration"])
    {
        return "timeline_parameters";
    }
    if starts_with_any(
        sid,
        &[
            "view.",
            "tab.",
            "panel.",
            "browser.",
            "library.",
            "plugin.",
            "settings.",
            "ui.",
            "select.",
            "selection.",
            "named_selection.",
            "layout.",
            "edit.",
            "engine.",
            "help.",
            "app.",
            "pref.",
            "window.",
        ],
    ) || contains_any(cat, &["view", "panel", "tab", "browser", "settings"])
    {
        return "workspace_view_ui";
    }
    "model_assembly"
}

fn classify_vector(sid: &str, cat: &str) -> &'static str {
    if starts_with_any(
        sid,
        &[
            "export.",
            "webexport.",
            "svginteractivity.",
            "file.",
            "document.",
            "artboard.",
            "print.",
            "pdf.",
            "css.",
            "assets.",
            "links.",
            "dataset.",
            "raster.",
            "slice.",
        ],
    ) || contains_any(
        cat,
        &["export", "raster", "svg", "eps", "print", "document setup", "artboard"],
    ) {
        return "export_raster";
    }
    if starts_with_any(sid, &["type.", "text.", "charstyle.", "parastyle.", "font.", "glyph."])
        || contains_any(cat, &["type", "text", "font", "character", "paragraph"])
    {
        return "typography_text";
    }
    if starts_with_any(
        sid,
        &[
            "paint.",
            "swatch.",
            "brush.",
            "stroke.",
            "graphicstyle.",
            "transparency.",
            "appearance.",
            "color.",
            "recolor.",
            "gradient.",
            "livepaint.",
            "pattern.",
            "fill.",
        ],
    ) || contains_any(
        cat,
        &[
            "style",
            "brand",
            "color",
            "stroke",
            "fill",
            "swatch",
            "gradient",
            "appearance",
            "brush",
            "transparency",
        ],
    ) {
        return "styling_brand";
    }
    if starts_with_any(
        sid,
        &[
            "effect.",
            "svgfilter.",
            "imagetrace.",
            "symbol.",
            "graph.",
            "perspective.",
            "threed.",
            "variable.",
            "flattener.",
            "warp.",
            "envelope.",
        ],
    ) || contains_any(cat, &["effect", "symbol", "graph", "perspective", "trace", "variables"])
    {
        return "effects_symbols_3d";
    }
    if starts_with_any(sid, &["select.", "layer.", "align.", "guide.", "grid.", "ruler.", "snap."])
        || contains_any(cat, &["select", "layers"])
    {
        return "layers_selection";
    }
    if starts_with_any(
        sid,
        &["ui.", "toolbar.", "tool.", "shortcuts.", "shortcutset.", "prefs.", "help.", "learn."],
    ) || sid == "ui"
    {
        return "ui_tools_prefs";
    }
    if starts_with_any(sid, &["window.", "view.", "panel."])
        || contains_any(cat, &["window", "view"])
    {
        return "window_view_panels";
    }
    if starts_with_any(
        sid,
        &[
            "addon.",
            "plugin.",
            "library.",
            "script.",
            "edit.",
            "clipboard.",
            "action.",
            "actionset.",
            "history.",
            "batch.",
            "macro.",
            "app.",
            "command.",
            "engine.",
        ],
    ) || contains_any(cat, &["addon", "plugin", "script", "edit"])
    {
        return "addons_edit_automation";
    }
    "vector_paths"
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use super::*;
    use crate::subtool_index::bundled_craft_seeds;

    #[test]
    fn classify_subdomain_covers_100_percent_of_bundled_subtools_with_balanced_buckets() {
        let seeds = bundled_craft_seeds().unwrap();
        assert_eq!(seeds.len(), 9638);

        let mut per_app_counts: BTreeMap<String, HashMap<&'static str, usize>> = BTreeMap::new();
        for seed in &seeds {
            let dom = AppDomain::from_server_id(&seed.server_id);
            assert!(
                dom.is_some(),
                "expected bundled seed server `{}` to resolve to an AppDomain",
                seed.server_id
            );
            let dom = dom.unwrap();
            let sub = classify_subdomain(
                Some(dom),
                &seed.server_id,
                &seed.subtool_id,
                &seed.category,
                seed.kind,
            );
            assert_ne!(
                sub, GENERAL_SUBDOMAIN,
                "bundled subtool `{}:{}` fell back to general",
                seed.server_id, seed.subtool_id
            );
            assert!(
                find_subdomain(dom, sub).is_some(),
                "classified subdomain `{sub}` missing from canonical taxonomy for {dom}"
            );
            *per_app_counts
                .entry(seed.server_id.clone())
                .or_default()
                .entry(sub)
                .or_insert(0) += 1;
        }

        assert_eq!(per_app_counts.len(), 13);
        for (app, buckets) in &per_app_counts {
            assert!(
                buckets.len() >= 4,
                "expected >= 4 functional subdomains for `{app}`, got {}",
                buckets.len()
            );
            let max_bucket = buckets.values().copied().max().unwrap_or(0);
            assert!(
                max_bucket <= 250,
                "expected max subdomain bucket <= 250 for `{app}`, got {max_bucket} ({buckets:?})"
            );
        }
    }

    #[test]
    fn unknown_custom_server_maps_to_general_subdomain_and_all_12_domains_have_specs() {
        for &dom in AppDomain::all() {
            let specs = subdomains_for_domain(dom);
            assert!(
                specs.len() >= 3,
                "domain {dom} should have at least 3 canonical subdomains"
            );
            for spec in specs {
                assert_eq!(spec.domain, Some(dom));
                assert!(!spec.id.is_empty());
                assert!(!spec.label.is_empty());
                assert!(!spec.keywords.is_empty());
            }
        }
        assert_eq!(
            classify_subdomain(None, "jira", "issue.create", "issues", SubtoolKind::Command),
            GENERAL_SUBDOMAIN
        );
        assert_eq!(
            classify_subdomain(
                Some(AppDomain::Solid),
                "solid",
                "solid.extrude",
                "features",
                SubtoolKind::Command
            ),
            "model_assembly"
        );
        assert_eq!(
            classify_subdomain(
                Some(AppDomain::Vector),
                "vector",
                "path.bezier",
                "draw",
                SubtoolKind::Command
            ),
            "vector_paths"
        );
    }
}
