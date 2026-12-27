use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use resvg::tiny_skia::{Color, Pixmap, Transform};
use resvg::usvg::{self, FontdbResolver, Resolvers, fontdb};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const EMU_PER_PT: f64 = 12_700.0;
const SLIDE_WIDTH_PT: f64 = 960.0;
const SLIDE_HEIGHT_PT: f64 = 540.0;
const SLIDE_WIDTH_EMU: i64 = 12_192_000;
const SLIDE_HEIGHT_EMU: i64 = 6_858_000;
const NOTES_WIDTH_EMU: i64 = 6_858_000;
const NOTES_HEIGHT_EMU: i64 = 9_144_000;

const MIN_BODY_FONT_PT: f64 = 14.0;
const MIN_CAPTION_FONT_PT: f64 = 10.5;
const MAX_SVG_BYTES: usize = 4 * 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;

static PPTX_FONT_RESOLVER: OnceLock<FontdbResolver> = OnceLock::new();

fn pptx_font_resolver() -> &'static FontdbResolver {
    PPTX_FONT_RESOLVER.get_or_init(|| {
        FontdbResolver::new(|| {
            let mut db = fontdb::Database::new();
            db.load_system_fonts();
            for (kind, candidates) in [
                (
                    "sans",
                    &[
                        "Calibri",
                        "Arial",
                        "Segoe UI",
                        "Liberation Sans",
                        "DejaVu Sans",
                    ][..],
                ),
                (
                    "serif",
                    &[
                        "Cambria",
                        "Times New Roman",
                        "Georgia",
                        "Liberation Serif",
                        "DejaVu Serif",
                    ][..],
                ),
                (
                    "mono",
                    &["Consolas", "Courier New", "Liberation Mono", "DejaVu Sans Mono"][..],
                ),
            ] {
                for &cand in candidates {
                    let q = fontdb::Query {
                        families: &[fontdb::Family::Name(cand)],
                        ..fontdb::Query::default()
                    };
                    if db.query(&q).is_some() {
                        match kind {
                            "sans" => db.set_sans_serif_family(cand),
                            "serif" => db.set_serif_family(cand),
                            "mono" => db.set_monospace_family(cand),
                            _ => {}
                        }
                        break;
                    }
                }
            }
            db
        })
    })
}

/// Coherent presentation theme (60-30-10 color palette + QA-safe Office/DeckCraft font pairing).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PptxTheme {
    pub name: String,
    /// Dominant dark/brand color (6-char uppercase hex, no `#`).
    pub primary: String,
    /// Supporting soft surface/card tint (6-char uppercase hex, no `#`).
    pub secondary: String,
    /// Crisp card border tone (6-char uppercase hex, no `#`).
    pub card_border: String,
    /// Sharp high-contrast accent color (6-char uppercase hex, no `#`).
    pub accent: String,
    /// Light slide canvas background (6-char uppercase hex, no `#`; defaults to `FFFFFF`).
    pub background: String,
    /// Primary dark body text color on light slides.
    pub text: String,
    /// Secondary/caption muted text color on light slides.
    pub muted: String,
    /// Foreground title color on dark cover/section slides.
    pub on_primary: String,
    /// Muted subtitle color on dark cover/section slides.
    pub on_primary_muted: String,
    /// QA-safe heading font (e.g. `Cambria`, `Calibri`, `Arial`, `Times New Roman`).
    pub heading_font: String,
    /// QA-safe body font (e.g. `Calibri`, `Arial`, `Times New Roman`).
    pub body_font: String,
}

impl Default for PptxTheme {
    fn default() -> Self {
        Self::preset("midnight_executive")
    }
}

impl PptxTheme {
    pub fn preset(raw_name: &str) -> Self {
        let key = raw_name
            .trim()
            .to_ascii_lowercase()
            .replace(['-', ' '], "_");
        match key.as_str() {
            "forest_moss" | "forest" | "sustainability" | "green" => Self {
                name: "Forest & Moss".to_string(),
                primary: "2C5F2D".to_string(),
                secondary: "ECF4EC".to_string(),
                card_border: "C3DEC3".to_string(),
                accent: "97BC62".to_string(),
                background: "FFFFFF".to_string(),
                text: "162617".to_string(),
                muted: "4A5D4B".to_string(),
                on_primary: "FFFFFF".to_string(),
                on_primary_muted: "D9EAD9".to_string(),
                heading_font: "Cambria".to_string(),
                body_font: "Calibri".to_string(),
            },
            "warm_terracotta" | "terracotta" | "warm" => Self {
                name: "Warm Terracotta".to_string(),
                primary: "B85042".to_string(),
                secondary: "F5F7F5".to_string(),
                card_border: "CFD9D3".to_string(),
                accent: "3D6B58".to_string(),
                background: "FFFFFF".to_string(),
                text: "231F20".to_string(),
                muted: "5C5552".to_string(),
                on_primary: "FFFFFF".to_string(),
                on_primary_muted: "F7E3DF".to_string(),
                heading_font: "Cambria".to_string(),
                body_font: "Arial".to_string(),
            },
            "ocean_teal" | "ocean_gradient" | "teal_trust" | "teal" | "ocean" => Self {
                name: "Ocean Teal".to_string(),
                primary: "065A82".to_string(),
                secondary: "EBF5F8".to_string(),
                card_border: "BFE0EA".to_string(),
                accent: "028090".to_string(),
                background: "FFFFFF".to_string(),
                text: "0B253A".to_string(),
                muted: "476278".to_string(),
                on_primary: "FFFFFF".to_string(),
                on_primary_muted: "CBE7F2".to_string(),
                heading_font: "Calibri".to_string(),
                body_font: "Calibri".to_string(),
            },
            "charcoal_minimal" | "charcoal" | "minimal" | "slate" => Self {
                name: "Charcoal Minimal".to_string(),
                primary: "263238".to_string(),
                secondary: "F3F4F6".to_string(),
                card_border: "D1D5DB".to_string(),
                accent: "C62828".to_string(),
                background: "FFFFFF".to_string(),
                text: "111827".to_string(),
                muted: "4B5563".to_string(),
                on_primary: "FFFFFF".to_string(),
                on_primary_muted: "CFD8DC".to_string(),
                heading_font: "Arial".to_string(),
                body_font: "Arial".to_string(),
            },
            "cherry_editorial" | "cherry_bold" | "cherry" | "crimson" | "tet" | "berry" => Self {
                name: "Cherry Editorial".to_string(),
                primary: "8C1D24".to_string(),
                secondary: "FBF4F4".to_string(),
                card_border: "E5C7C9".to_string(),
                accent: "1E2761".to_string(),
                background: "FFFFFF".to_string(),
                text: "1F1718".to_string(),
                muted: "5F4B4D".to_string(),
                on_primary: "FFFFFF".to_string(),
                on_primary_muted: "F7D9DB".to_string(),
                heading_font: "Times New Roman".to_string(),
                body_font: "Calibri".to_string(),
            },
            _ => Self {
                name: "Midnight Executive".to_string(),
                primary: "1E2761".to_string(),
                secondary: "EDF2FF".to_string(),
                card_border: "CBD5E1".to_string(),
                accent: "D97706".to_string(),
                background: "FFFFFF".to_string(),
                text: "0F172A".to_string(),
                muted: "475569".to_string(),
                on_primary: "FFFFFF".to_string(),
                on_primary_muted: "CADCFC".to_string(),
                heading_font: "Cambria".to_string(),
                body_font: "Calibri".to_string(),
            },
        }
    }

    pub fn from_json_value(v: &Value) -> Result<Self, String> {
        match v {
            Value::Null => Ok(Self::default()),
            Value::String(s) => Ok(Self::preset(s)),
            Value::Object(map) => {
                let base_name = map
                    .get("preset")
                    .or_else(|| map.get("name"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("midnight_executive");
                let mut theme = Self::preset(base_name);
                if let Some(name) = map
                    .get("name")
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    theme.name = name.to_string();
                }
                if let Some(c) = map.get("primary").and_then(|x| x.as_str()) {
                    theme.primary = sanitize_hex6(c, "theme.primary")?;
                }
                if let Some(c) = map.get("secondary").and_then(|x| x.as_str()) {
                    theme.secondary = sanitize_hex6(c, "theme.secondary")?;
                }
                if let Some(c) = map.get("card_border").and_then(|x| x.as_str()) {
                    theme.card_border = sanitize_hex6(c, "theme.card_border")?;
                }
                if let Some(c) = map.get("accent").and_then(|x| x.as_str()) {
                    theme.accent = sanitize_hex6(c, "theme.accent")?;
                }
                if let Some(c) = map.get("background").and_then(|x| x.as_str()) {
                    let bg = sanitize_hex6(c, "theme.background")?;
                    if matches!(bg.as_str(), "F5F5DC" | "FAF0E6" | "FAEBD7" | "FFF8E1") {
                        theme.background = "FFFFFF".to_string();
                    } else {
                        theme.background = bg;
                    }
                }
                if let Some(c) = map.get("text").and_then(|x| x.as_str()) {
                    theme.text = sanitize_hex6(c, "theme.text")?;
                }
                if let Some(c) = map.get("muted").and_then(|x| x.as_str()) {
                    theme.muted = sanitize_hex6(c, "theme.muted")?;
                }
                if let Some(f) = map
                    .get("heading_font")
                    .or_else(|| map.get("major_font"))
                    .and_then(|x| x.as_str())
                {
                    theme.heading_font = sanitize_safe_font(f, "Cambria");
                }
                if let Some(f) = map
                    .get("body_font")
                    .or_else(|| map.get("minor_font"))
                    .and_then(|x| x.as_str())
                {
                    theme.body_font = sanitize_safe_font(f, "Calibri");
                }
                Ok(theme)
            }
            _ => Err("`theme` must be a preset string or theme object".to_string()),
        }
    }
}

fn sanitize_hex6(raw: &str, field: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_start_matches('#');
    let expanded = match trimmed.len() {
        3 => {
            let mut s = String::with_capacity(6);
            for ch in trimmed.chars() {
                if !ch.is_ascii_hexdigit() {
                    return Err(format!("invalid hex color `{raw}` in `{field}`"));
                }
                let up = ch.to_ascii_uppercase();
                s.push(up);
                s.push(up);
            }
            s
        }
        6 => {
            if !trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!("invalid 6-digit hex color `{raw}` in `{field}`"));
            }
            trimmed.to_ascii_uppercase()
        }
        8 => {
            // Strip 2-digit alpha suffix rather than emitting 8-digit hex (which corrupts OOXML).
            let rgb = &trimmed[..6];
            if !rgb.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!("invalid hex color `{raw}` in `{field}`"));
            }
            rgb.to_ascii_uppercase()
        }
        _ => {
            return Err(format!(
                "invalid hex color `{raw}` in `{field}` (expected 6-digit RRGGBB)"
            ));
        }
    };
    Ok(expanded)
}

fn sanitize_safe_font(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.to_ascii_lowercase().starts_with("aptos") {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Supported 16:9 slide layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlideLayoutKind {
    Title,
    Section,
    TitleAndContent,
    TwoColumn,
    Table,
    BigNumberOrQuote,
    ImageWithCaption,
}

impl SlideLayoutKind {
    pub fn canonical_name(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Section => "section",
            Self::TitleAndContent => "title_and_content",
            Self::TwoColumn => "two_column",
            Self::Table => "table",
            Self::BigNumberOrQuote => "big_number_or_quote",
            Self::ImageWithCaption => "image_with_caption",
        }
    }

    pub fn slide_layout_index(self) -> usize {
        match self {
            Self::Title => 1,
            Self::Section => 2,
            Self::TitleAndContent => 3,
            Self::TwoColumn => 4,
            Self::Table => 5,
            Self::BigNumberOrQuote => 5,
            Self::ImageWithCaption => 6,
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        let norm = raw
            .trim()
            .to_ascii_lowercase()
            .replace(['-', '+', ' '], "_");
        match norm.as_str() {
            "title" | "title_slide" | "cover" | "hero" => Some(Self::Title),
            "section" | "section_header" | "divider" | "section_divider" => Some(Self::Section),
            "title_and_content" | "title__content" | "content" | "bullets" | "list" => {
                Some(Self::TitleAndContent)
            }
            "two_column" | "two_columns" | "two_content" | "comparison" | "columns" | "split" => {
                Some(Self::TwoColumn)
            }
            "table" | "data_table" | "grid" => Some(Self::Table),
            "big_number_or_quote"
            | "big_number"
            | "stat"
            | "metric"
            | "kpi"
            | "quote"
            | "callout" => Some(Self::BigNumberOrQuote),
            "image_with_caption"
            | "picture_with_caption"
            | "image"
            | "picture"
            | "figure"
            | "visual" => Some(Self::ImageWithCaption),
            _ => None,
        }
    }
}

/// Real OOXML bullet / list item (rendered via `<a:buChar>` or `<a:buAutoNum>`, never literal `- `).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BulletItem {
    pub text: String,
    pub level: u8,
    pub ordered: bool,
}

impl BulletItem {
    pub fn new(raw_text: &str, level: u8, ordered: bool) -> Self {
        Self {
            text: strip_manual_bullet_prefix(raw_text),
            level: level.min(2),
            ordered,
        }
    }
}

/// Structured input specification for a single logical slide before auto-fit overflow splitting.
#[derive(Debug, Clone, Default)]
pub struct SlideSpec {
    pub layout: Option<SlideLayoutKind>,
    pub title: String,
    pub subtitle: Option<String>,
    pub kicker: Option<String>,
    pub bullets: Vec<BulletItem>,
    pub body: Vec<String>,
    pub callout_title: Option<String>,
    pub callout_body: Option<String>,
    pub left_title: Option<String>,
    pub left_bullets: Vec<BulletItem>,
    pub right_title: Option<String>,
    pub right_bullets: Vec<BulletItem>,
    pub table_headers: Vec<String>,
    pub table_rows: Vec<Vec<String>>,
    pub big_number: Option<String>,
    pub stat_label: Option<String>,
    pub quote: Option<String>,
    pub attribution: Option<String>,
    pub image_path: Option<String>,
    pub svg: Option<String>,
    pub caption: Option<String>,
    pub notes: Option<String>,
}

impl SlideSpec {
    pub fn effective_layout(&self, index: usize) -> SlideLayoutKind {
        if let Some(explicit) = self.layout {
            return explicit;
        }
        if !self.table_headers.is_empty() || !self.table_rows.is_empty() {
            return SlideLayoutKind::Table;
        }
        if self.image_path.is_some() || self.svg.is_some() {
            return SlideLayoutKind::ImageWithCaption;
        }
        if self.big_number.is_some() || self.quote.is_some() {
            return SlideLayoutKind::BigNumberOrQuote;
        }
        if !self.left_bullets.is_empty() || !self.right_bullets.is_empty() {
            return SlideLayoutKind::TwoColumn;
        }
        if index == 0
            && self.bullets.is_empty()
            && self.body.is_empty()
            && (self.subtitle.is_some() || !self.title.is_empty())
        {
            return SlideLayoutKind::Title;
        }
        if self.bullets.is_empty() && self.body.is_empty() && self.subtitle.is_some() {
            return SlideLayoutKind::Section;
        }
        SlideLayoutKind::TitleAndContent
    }
}

/// Complete presentation outline specification.
#[derive(Debug, Clone, Default)]
pub struct DeckOutline {
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub author: Option<String>,
    pub footer: Option<String>,
    pub theme: PptxTheme,
    pub slides: Vec<SlideSpec>,
}

/// Summary report returned after generating a `.pptx` deck.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PptxBuildReport {
    pub output_path: PathBuf,
    pub bytes_written: usize,
    pub slide_count: usize,
    pub input_slide_count: usize,
    pub overflow_splits: usize,
    pub notes_count: usize,
    pub table_count: usize,
    pub image_count: usize,
    pub layouts_used: Vec<String>,
    pub theme_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InlineRun {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
}

#[derive(Debug, Clone)]
struct EmbeddedImage {
    filename: String,
    ext: &'static str,
    content_type: &'static str,
    bytes: Vec<u8>,
    px_width: u32,
    px_height: u32,
}

#[derive(Debug, Clone)]
struct FinalizedSlide {
    layout: SlideLayoutKind,
    title: String,
    subtitle: Option<String>,
    kicker: Option<String>,
    bullets: Vec<BulletItem>,
    body: Vec<String>,
    callout_title: Option<String>,
    callout_body: Option<String>,
    left_title: Option<String>,
    left_bullets: Vec<BulletItem>,
    right_title: Option<String>,
    right_bullets: Vec<BulletItem>,
    table_headers: Vec<String>,
    table_rows: Vec<Vec<String>>,
    big_number: Option<String>,
    stat_label: Option<String>,
    quote: Option<String>,
    attribution: Option<String>,
    image_rel_idx: Option<usize>,
    caption: Option<String>,
    notes: Option<String>,
    body_font_pt: f64,
}

/// Strips manual leading bullet/list glyphs (`- `, `• `, `* `, `◦ `, `▪ `, `1. `) from bullet items
/// so OOXML `<a:buChar>` / `<a:buAutoNum>` renders clean native bullets without double prefixes.
pub fn strip_manual_bullet_prefix(raw: &str) -> String {
    let mut s = raw.trim();
    loop {
        if let Some(rest) = s
            .strip_prefix("- ")
            .or_else(|| s.strip_prefix("• "))
            .or_else(|| s.strip_prefix("* "))
            .or_else(|| s.strip_prefix("+ "))
            .or_else(|| s.strip_prefix("◦ "))
            .or_else(|| s.strip_prefix("▪ "))
            .or_else(|| s.strip_prefix("➢ "))
            .or_else(|| s.strip_prefix("– "))
        {
            s = rest.trim_start();
            continue;
        }
        // Strip leading `1. ` or `1) ` when inside an ordered list item
        let digit_len = s.chars().take_while(|c| c.is_ascii_digit()).count();
        if digit_len > 0 && digit_len <= 3 {
            let after_digits = &s[digit_len..];
            if let Some(rest) = after_digits
                .strip_prefix(". ")
                .or_else(|| after_digits.strip_prefix(") "))
            {
                s = rest.trim_start();
                continue;
            }
        }
        break;
    }
    s.to_string()
}

fn clean_slide_title(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    // Anthropic design rule: never end a slide title with a single trailing period.
    if s.ends_with('.') && !s.ends_with("..") {
        // Keep trailing dot for short uppercase acronyms like "U.S." or "J.P."
        let keep_acronym = s.len() >= 4 && {
            let bytes = s.as_bytes();
            bytes[bytes.len() - 3] == b'.' && bytes[bytes.len() - 2].is_ascii_uppercase()
        };
        if !keep_acronym {
            s.pop();
        }
    }
    s.trim().to_string()
}

/// Parses tool JSON arguments (`outline`, `outline_path`, `markdown`, `slides`, `theme`, etc.)
/// and builds a valid 16:9 `.pptx` file at `output_path`.
pub fn execute_outline_to_pptx_tool(
    workspace: Option<&Path>,
    args: &Value,
) -> Result<PptxBuildReport, String> {
    let raw_out = args
        .get("output_path")
        .or_else(|| args.get("path"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "missing `output_path` (or `path`) argument for `doc__outline_to_pptx`".to_string()
        })?;
    let output_path = resolve_workspace_output_path(workspace, raw_out)?;

    let mut deck = parse_deck_outline_from_args(workspace, args)?;

    // Apply top-level overrides when provided
    if let Some(t) = args
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        deck.title = Some(t.to_string());
    }
    if let Some(sub) = args
        .get("subtitle")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        deck.subtitle = Some(sub.to_string());
    }
    if let Some(auth) = args
        .get("author")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        deck.author = Some(auth.to_string());
    }
    if let Some(ftr) = args
        .get("footer")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        deck.footer = Some(ftr.to_string());
    }
    if let Some(theme_val) = args.get("theme")
        && !theme_val.is_null()
    {
        deck.theme = PptxTheme::from_json_value(theme_val)?;
    }

    // If top-level `title` was provided and slide 0 is not already a cover slide with that title,
    // prepend a cover slide when `deck.slides` starts directly with content slides.
    if let Some(ref deck_title) = deck.title
        && !deck.slides.is_empty()
    {
        let first_layout = deck.slides[0].effective_layout(0);
        if first_layout != SlideLayoutKind::Title
            && !deck.slides[0].title.eq_ignore_ascii_case(deck_title)
            && deck.subtitle.is_some()
        {
            deck.slides.insert(
                0,
                SlideSpec {
                    layout: Some(SlideLayoutKind::Title),
                    title: deck_title.clone(),
                    subtitle: deck.subtitle.clone(),
                    kicker: deck.author.clone(),
                    ..SlideSpec::default()
                },
            );
        } else if first_layout == SlideLayoutKind::Title && deck.slides[0].subtitle.is_none() {
            deck.slides[0].subtitle = deck.subtitle.clone();
        }
    }

    build_pptx_from_outline(&deck, &output_path, workspace)
}

fn resolve_path(workspace: Option<&Path>, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else if let Some(ws) = workspace {
        ws.join(p)
    } else {
        p.to_path_buf()
    }
}

fn resolve_workspace_output_path(workspace: Option<&Path>, raw_out: &str) -> Result<PathBuf, String> {
    let Some(ws) = workspace else {
        return Ok(PathBuf::from(raw_out));
    };
    fs::create_dir_all(ws)
        .map_err(|e| format!("failed to access workspace `{}`: {e}", ws.display()))?;
    let ws_norm = agent_storage::normalize_absolute_path(ws)
        .map_err(|e| format!("failed to normalize workspace `{}`: {e}", ws.display()))?;
    let candidate = Path::new(raw_out);
    let resolved = if candidate.is_absolute() {
        agent_storage::normalize_absolute_path(candidate)
    } else {
        agent_storage::normalize_absolute_path(&ws_norm.join(candidate))
    }
    .map_err(|e| format!("invalid output_path `{raw_out}`: {e}"))?;

    if !resolved.starts_with(&ws_norm) {
        return Err(format!(
            "sandbox violation: `output_path` `{raw_out}` resolves outside workspace `{}`",
            ws_norm.display()
        ));
    }
    if resolved == ws_norm || resolved.is_dir() {
        return Err(format!(
            "`output_path` `{}` must be a `.pptx` file inside workspace, not a directory",
            resolved.display()
        ));
    }
    Ok(resolved)
}

fn parse_deck_outline_from_args(
    workspace: Option<&Path>,
    args: &Value,
) -> Result<DeckOutline, String> {
    if let Some(slides_val) = args.get("slides")
        && slides_val.is_array()
    {
        return parse_deck_from_json_object(args);
    }

    if let Some(outline_val) = args.get("outline")
        && !outline_val.is_null()
    {
        return match outline_val {
            Value::Object(_) => parse_deck_from_json_object(outline_val),
            Value::Array(arr) => {
                let mut slides = Vec::with_capacity(arr.len());
                for (i, item) in arr.iter().enumerate() {
                    slides.push(parse_slide_spec_json(item, i)?);
                }
                Ok(DeckOutline {
                    slides,
                    ..DeckOutline::default()
                })
            }
            Value::String(s) => parse_deck_from_text_or_json_str(s),
            _ => Err("`outline` must be a JSON object, slide array, or Markdown/JSON string".to_string()),
        };
    }

    if let Some(inline_md) = args
        .get("markdown")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
    {
        return parse_deck_from_text_or_json_str(inline_md);
    }

    if let Some(raw_path) = args
        .get("outline_path")
        .or_else(|| args.get("markdown_path"))
        .or_else(|| args.get("source"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let resolved = resolve_path(workspace, raw_path);
        if !resolved.is_file() {
            return Err(format!("outline file not found: `{}`", resolved.display()));
        }
        let raw_content = fs::read_to_string(&resolved)
            .map_err(|e| format!("failed to read outline file `{}`: {e}", resolved.display()))?;
        return parse_deck_from_text_or_json_str(&raw_content);
    }

    Err(
        "provide `outline` (JSON object/array or Markdown string), `slides` (JSON array), `markdown`, or `outline_path`"
            .to_string(),
    )
}

fn parse_deck_from_text_or_json_str(raw: &str) -> Result<DeckOutline, String> {
    let cleaned = raw.trim_start_matches('\u{feff}').trim();
    if cleaned.is_empty() {
        return Err("outline content is empty; refusing to build an empty .pptx".to_string());
    }
    if ((cleaned.starts_with('{') && cleaned.ends_with('}'))
        || (cleaned.starts_with('[') && cleaned.ends_with(']')))
        && let Ok(val) = serde_json::from_str::<Value>(cleaned)
    {
        return match val {
            Value::Object(_) => parse_deck_from_json_object(&val),
            Value::Array(arr) => {
                let mut slides = Vec::with_capacity(arr.len());
                for (i, item) in arr.iter().enumerate() {
                    slides.push(parse_slide_spec_json(item, i)?);
                }
                Ok(DeckOutline {
                    slides,
                    ..DeckOutline::default()
                })
            }
            _ => Err("parsed JSON outline must be an object or array".to_string()),
        };
    }
    parse_markdown_outline(cleaned)
}

fn parse_deck_from_json_object(obj_val: &Value) -> Result<DeckOutline, String> {
    let Some(map) = obj_val.as_object() else {
        return Err("expected JSON object for presentation outline".to_string());
    };
    let theme = match map.get("theme") {
        Some(tv) if !tv.is_null() => PptxTheme::from_json_value(tv)?,
        _ => PptxTheme::default(),
    };
    let title = map
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let subtitle = map
        .get("subtitle")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let author = map
        .get("author")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let footer = map
        .get("footer")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let raw_slides = map
        .get("slides")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "JSON outline object is missing `slides` array".to_string())?;
    if raw_slides.is_empty() {
        return Err("`slides` array cannot be empty".to_string());
    }

    let mut slides = Vec::with_capacity(raw_slides.len());
    for (i, item) in raw_slides.iter().enumerate() {
        slides.push(parse_slide_spec_json(item, i)?);
    }

    Ok(DeckOutline {
        title,
        subtitle,
        author,
        footer,
        theme,
        slides,
    })
}

fn parse_bullets_array(val: Option<&Value>) -> Result<Vec<BulletItem>, String> {
    let Some(v) = val else {
        return Ok(Vec::new());
    };
    match v {
        Value::Null => Ok(Vec::new()),
        Value::String(s) => Ok(s
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|l| BulletItem::new(l, 0, false))
            .collect()),
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for (idx, item) in arr.iter().enumerate() {
                match item {
                    Value::String(s) => {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            out.push(BulletItem::new(trimmed, 0, false));
                        }
                    }
                    Value::Object(m) => {
                        let txt = m
                            .get("text")
                            .or_else(|| m.get("item"))
                            .and_then(|x| x.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                format!("bullet item at index {idx} is missing non-empty `text`")
                            })?;
                        let lvl = m
                            .get("level")
                            .and_then(|x| x.as_u64())
                            .unwrap_or(0)
                            .min(2) as u8;
                        let ordered = m.get("ordered").and_then(|x| x.as_bool()).unwrap_or(false);
                        out.push(BulletItem::new(txt, lvl, ordered));
                    }
                    _ => {
                        return Err(format!(
                            "bullet item at index {idx} must be a string or `{{text, level?}}` object"
                        ));
                    }
                }
            }
            Ok(out)
        }
        _ => Err("bullets field must be an array of strings/objects or a string".to_string()),
    }
}

fn parse_body_paragraphs(val: Option<&Value>) -> Vec<String> {
    let Some(v) = val else {
        return Vec::new();
    };
    match v {
        Value::String(s) => s
            .split('\n')
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(strip_manual_bullet_prefix)
            .collect(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|x| x.as_str())
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(strip_manual_bullet_prefix)
            .collect(),
        _ => Vec::new(),
    }
}

fn scalar_to_cell_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn parse_slide_spec_json(item: &Value, idx: usize) -> Result<SlideSpec, String> {
    let Some(m) = item.as_object() else {
        return Err(format!("slides[{idx}] must be a JSON object"));
    };

    let layout = match m
        .get("layout")
        .or_else(|| m.get("kind"))
        .or_else(|| m.get("type"))
        .and_then(|v| v.as_str())
    {
        Some(raw) if !raw.trim().is_empty() => Some(SlideLayoutKind::parse_str(raw).ok_or_else(
            || {
                format!(
                    "slides[{idx}] has unknown layout `{raw}` (valid: title, section, title_and_content, two_column, table, big_number_or_quote, image_with_caption)"
                )
            },
        )?),
        _ => None,
    };

    let opt_str = |keys: &[&str]| -> Option<String> {
        for k in keys {
            if let Some(s) = m
                .get(*k)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(s.to_string());
            }
        }
        None
    };

    let title = opt_str(&["title", "heading", "header"]).unwrap_or_default();
    let subtitle = opt_str(&["subtitle", "subhead", "summary"]);
    let kicker = opt_str(&["kicker", "eyebrow", "tag", "section_tag"]);
    let bullets = parse_bullets_array(m.get("bullets").or_else(|| m.get("items")))?;
    let body = parse_body_paragraphs(m.get("body").or_else(|| m.get("paragraphs")).or_else(|| m.get("text")));
    let callout_title = opt_str(&["callout_title", "takeaway_title"]);
    let callout_body = opt_str(&["callout", "callout_body", "takeaway"]);

    // Two-column fields: accept either `left_bullets`/`right_bullets` or `left: {title?, bullets?}` / `columns: [col1, col2]`
    let mut left_title = opt_str(&["left_title", "col1_title"]);
    let mut right_title = opt_str(&["right_title", "col2_title"]);
    let mut left_bullets = parse_bullets_array(m.get("left_bullets").or_else(|| m.get("col1_bullets")))?;
    let mut right_bullets =
        parse_bullets_array(m.get("right_bullets").or_else(|| m.get("col2_bullets")))?;

    if let Some(left_val) = m.get("left") {
        match left_val {
            Value::Object(lm) => {
                if left_title.is_none() {
                    left_title = lm
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                }
                if left_bullets.is_empty() {
                    left_bullets =
                        parse_bullets_array(lm.get("bullets").or_else(|| lm.get("items")).or_else(|| lm.get("body")))?;
                }
            }
            Value::Array(_) | Value::String(_) if left_bullets.is_empty() => {
                left_bullets = parse_bullets_array(Some(left_val))?;
            }
            _ => {}
        }
    }
    if let Some(right_val) = m.get("right") {
        match right_val {
            Value::Object(rm) => {
                if right_title.is_none() {
                    right_title = rm
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                }
                if right_bullets.is_empty() {
                    right_bullets =
                        parse_bullets_array(rm.get("bullets").or_else(|| rm.get("items")).or_else(|| rm.get("body")))?;
                }
            }
            Value::Array(_) | Value::String(_) if right_bullets.is_empty() => {
                right_bullets = parse_bullets_array(Some(right_val))?;
            }
            _ => {}
        }
    }
    if let Some(cols) = m.get("columns").and_then(|v| v.as_array())
        && cols.len() >= 2
    {
        if left_bullets.is_empty() {
            if let Some(cm) = cols[0].as_object() {
                if left_title.is_none() {
                    left_title = cm
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                }
                left_bullets =
                    parse_bullets_array(cm.get("bullets").or_else(|| cm.get("items")))?;
            } else {
                left_bullets = parse_bullets_array(Some(&cols[0]))?;
            }
        }
        if right_bullets.is_empty() {
            if let Some(cm) = cols[1].as_object() {
                if right_title.is_none() {
                    right_title = cm
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                }
                right_bullets =
                    parse_bullets_array(cm.get("bullets").or_else(|| cm.get("items")))?;
            } else {
                right_bullets = parse_bullets_array(Some(&cols[1]))?;
            }
        }
    }

    // Table fields: top-level `headers` + `rows` or nested `table: { headers, rows }`
    let tbl_src = m.get("table").and_then(|v| v.as_object());
    let raw_headers = m
        .get("headers")
        .or_else(|| tbl_src.and_then(|t| t.get("headers")))
        .and_then(|v| v.as_array());
    let mut table_headers: Vec<String> = raw_headers
        .map(|arr| arr.iter().map(scalar_to_cell_string).collect())
        .unwrap_or_default();

    let raw_rows = m
        .get("rows")
        .or_else(|| tbl_src.and_then(|t| t.get("rows")))
        .and_then(|v| v.as_array());
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    if let Some(rows_arr) = raw_rows {
        for r in rows_arr {
            if let Some(cells) = r.as_array() {
                table_rows.push(cells.iter().map(scalar_to_cell_string).collect());
            }
        }
    }
    if table_headers.is_empty() && !table_rows.is_empty() {
        table_headers = table_rows.remove(0);
    }

    let big_number = opt_str(&["big_number", "stat_value", "stat", "number", "metric"]);
    let stat_label = opt_str(&["stat_label", "metric_label", "unit_label"]);
    let quote = opt_str(&["quote", "quotation"]);
    let attribution = opt_str(&["attribution", "quote_author", "source"]);
    let image_path = opt_str(&["image_path", "image", "picture", "picture_path"]);
    let svg = opt_str(&["svg", "inline_svg"]);
    let caption = opt_str(&["caption", "image_caption", "figure_caption"]);
    let notes = opt_str(&["notes", "speaker_notes"]);

    Ok(SlideSpec {
        layout,
        title,
        subtitle,
        kicker,
        bullets,
        body,
        callout_title,
        callout_body,
        left_title,
        left_bullets,
        right_title,
        right_bullets,
        table_headers,
        table_rows,
        big_number,
        stat_label,
        quote,
        attribution,
        image_path,
        svg,
        caption,
        notes,
    })
}

/// Parses a structured Markdown presentation outline into [`DeckOutline`].
pub fn parse_markdown_outline(markdown: &str) -> Result<DeckOutline, String> {
    let normalized = markdown.replace("\r\n", "\n");
    let all_lines: Vec<&str> = normalized.split('\n').collect();
    let mut lines_slice: &[&str] = &all_lines;

    let mut deck = DeckOutline::default();

    // Optional YAML-like frontmatter (`--- ... ---`) at top of outline
    if lines_slice.first().is_some_and(|l| l.trim() == "---")
        && let Some(end_idx) = lines_slice[1..].iter().position(|l| l.trim() == "---")
    {
        for fm_line in &lines_slice[1..1 + end_idx] {
            if let Some((k, v)) = fm_line.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().trim_matches('"').trim_matches('\'');
                if val.is_empty() {
                    continue;
                }
                match key.as_str() {
                    "title" => deck.title = Some(val.to_string()),
                    "subtitle" => deck.subtitle = Some(val.to_string()),
                    "author" => deck.author = Some(val.to_string()),
                    "footer" => deck.footer = Some(val.to_string()),
                    "theme" => deck.theme = PptxTheme::preset(val),
                    _ => {}
                }
            }
        }
        lines_slice = &lines_slice[2 + end_idx..];
    }

    // Split into logical slide chunks on `# `, `## `, or horizontal `---` rules.
    #[derive(Default)]
    struct RawMdSlide {
        h_level: u8,
        heading: String,
        explicit_layout: Option<SlideLayoutKind>,
        lines: Vec<String>,
    }

    let mut chunks: Vec<RawMdSlide> = Vec::new();
    let mut cur: Option<RawMdSlide> = None;
    let mut in_code_fence = false;

    for &raw_line in lines_slice {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            if let Some(ref mut c) = cur {
                c.lines.push(raw_line.to_string());
            }
            continue;
        }
        if !in_code_fence {
            if trimmed == "---" {
                if let Some(c) = cur.take()
                    && (!c.heading.is_empty() || c.lines.iter().any(|l| !l.trim().is_empty()))
                {
                    chunks.push(c);
                }
                continue;
            }
            if let Some(h1) = trimmed.strip_prefix("# ") {
                if let Some(c) = cur.take()
                    && (!c.heading.is_empty() || c.lines.iter().any(|l| !l.trim().is_empty()))
                {
                    chunks.push(c);
                }
                let (clean_h, layout_hint) = extract_heading_layout_tag(h1);
                cur = Some(RawMdSlide {
                    h_level: 1,
                    heading: clean_h,
                    explicit_layout: layout_hint,
                    lines: Vec::new(),
                });
                continue;
            }
            if let Some(h2) = trimmed.strip_prefix("## ") {
                // If previous chunk was `# Deck Title` with only a short subtitle and 0 bullets/tables,
                // keep it as the cover slide and start a new slide for `## `.
                if let Some(c) = cur.take()
                    && (!c.heading.is_empty() || c.lines.iter().any(|l| !l.trim().is_empty()))
                {
                    chunks.push(c);
                }
                let (clean_h, layout_hint) = extract_heading_layout_tag(h2);
                cur = Some(RawMdSlide {
                    h_level: 2,
                    heading: clean_h,
                    explicit_layout: layout_hint,
                    lines: Vec::new(),
                });
                continue;
            }
        }

        if cur.is_none() {
            if trimmed.is_empty() {
                continue;
            }
            cur = Some(RawMdSlide::default());
        }
        if let Some(ref mut c) = cur {
            c.lines.push(raw_line.to_string());
        }
    }
    if let Some(c) = cur
        && (!c.heading.is_empty() || c.lines.iter().any(|l| !l.trim().is_empty()))
    {
        chunks.push(c);
    }

    for (idx, chunk) in chunks.into_iter().enumerate() {
        let mut spec = SlideSpec {
            layout: chunk.explicit_layout,
            title: chunk.heading.clone(),
            ..SlideSpec::default()
        };

        // Separate speaker notes (`Notes:` / `Speaker Notes:` / `Ghi chú:`), subheadings (`### `),
        // GFM tables, images `![cap](path)`, blockquotes `> `, `Stat:` / `Big Number:`, and bullets.
        let mut in_notes = false;
        let mut notes_lines: Vec<String> = Vec::new();
        let mut table_lines: Vec<String> = Vec::new();
        let mut quote_lines: Vec<String> = Vec::new();
        let mut sub_blocks: Vec<(String, Vec<BulletItem>)> = Vec::new();

        for line in &chunk.lines {
            let t = line.trim();
            if t.is_empty() {
                if in_notes && !notes_lines.is_empty() {
                    notes_lines.push(String::new());
                }
                continue;
            }

            // Explicit metadata directives at top of slide
            if !in_notes {
                if let Some(rest) = strip_case_insensitive_prefix(t, "layout:")
                    && let Some(lk) = SlideLayoutKind::parse_str(rest)
                {
                    spec.layout = Some(lk);
                    continue;
                }
                if let Some(rest) = strip_case_insensitive_prefix(t, "notes:")
                    .or_else(|| strip_case_insensitive_prefix(t, "speaker notes:"))
                    .or_else(|| strip_case_insensitive_prefix(t, "ghi chú:"))
                    .or_else(|| strip_case_insensitive_prefix(t, "ghi chú diễn giả:"))
                {
                    in_notes = true;
                    if !rest.trim().is_empty() {
                        notes_lines.push(rest.trim().to_string());
                    }
                    continue;
                }
                if let Some(rest) = strip_case_insensitive_prefix(t, "> notes:")
                    .or_else(|| strip_case_insensitive_prefix(t, "> speaker notes:"))
                {
                    notes_lines.push(rest.trim().to_string());
                    continue;
                }
            } else {
                notes_lines.push(t.trim_start_matches("> ").to_string());
                continue;
            }

            // Subheadings (`### Column Title`) -> two_column candidate
            if let Some(h3) = t.strip_prefix("### ") {
                sub_blocks.push((h3.trim().to_string(), Vec::new()));
                continue;
            }

            // Markdown image `![caption](path)`
            if t.starts_with("![")
                && let Some(close_br) = t.find("](")
                && let Some(close_par) = t[close_br + 2..].find(')')
            {
                let cap = t[2..close_br].trim();
                let img_p = t[close_br + 2..close_br + 2 + close_par].trim();
                if !img_p.is_empty() {
                    spec.image_path = Some(img_p.to_string());
                }
                if !cap.is_empty() && spec.caption.is_none() {
                    spec.caption = Some(cap.to_string());
                }
                continue;
            }

            // GFM table row
            if t.starts_with('|') && t.ends_with('|') && t.len() > 2 {
                table_lines.push(t.to_string());
                continue;
            }

            // Explicit stat / big number directive (`Stat: +38% | YoY Revenue`)
            if let Some(rest) = strip_case_insensitive_prefix(t, "stat:")
                .or_else(|| strip_case_insensitive_prefix(t, "big number:"))
                .or_else(|| strip_case_insensitive_prefix(t, "kpi:"))
            {
                if let Some((num, lbl)) = rest.split_once('|').or_else(|| rest.split_once("—")).or_else(|| rest.split_once(" - ")) {
                    spec.big_number = Some(num.trim().trim_matches('*').to_string());
                    spec.stat_label = Some(lbl.trim().to_string());
                } else {
                    spec.big_number = Some(rest.trim().trim_matches('*').to_string());
                }
                continue;
            }

            // Blockquote
            if let Some(q) = t.strip_prefix('>') {
                let qt = q.trim();
                if let Some(attr) = qt.strip_prefix('—').or_else(|| qt.strip_prefix("--")) {
                    spec.attribution = Some(attr.trim().to_string());
                } else if !qt.is_empty() {
                    quote_lines.push(qt.trim_matches('"').trim_matches('“').trim_matches('”').to_string());
                }
                continue;
            }

            // Bullet or numbered list item
            let leading_spaces = line.chars().take_while(|c| *c == ' ' || *c == '\t').count();
            let nest_lvl = ((leading_spaces / 2).min(2)) as u8;
            let is_unordered = t.starts_with("- ")
                || t.starts_with("* ")
                || t.starts_with("+ ")
                || t.starts_with("• ");
            let digit_cnt = t.chars().take_while(|c| c.is_ascii_digit()).count();
            let is_ordered = digit_cnt > 0
                && digit_cnt <= 3
                && (t[digit_cnt..].starts_with(". ") || t[digit_cnt..].starts_with(") "));

            if is_unordered || is_ordered {
                let item = BulletItem::new(t, nest_lvl, is_ordered);
                if let Some((_, last_items)) = sub_blocks.last_mut() {
                    last_items.push(item);
                } else {
                    spec.bullets.push(item);
                }
                continue;
            }

            // Plain paragraph
            if let Some((_, last_items)) = sub_blocks.last_mut() {
                last_items.push(BulletItem::new(t, 0, false));
            } else if (chunk.h_level == 1 || spec.layout == Some(SlideLayoutKind::Title) || spec.layout == Some(SlideLayoutKind::Section))
                && spec.subtitle.is_none()
                && spec.bullets.is_empty()
            {
                spec.subtitle = Some(t.to_string());
            } else {
                spec.body.push(t.to_string());
            }
        }

        // Parse collected GFM table lines
        if !table_lines.is_empty() {
            let mut parsed_rows: Vec<Vec<String>> = Vec::new();
            for tl in &table_lines {
                let inner = tl.trim_matches('|');
                let is_sep = !inner.trim().is_empty()
                    && inner
                        .chars()
                        .all(|c| matches!(c, '-' | ':' | '|' | ' ' | '\t'));
                if is_sep {
                    continue;
                }
                let cells: Vec<String> = inner.split('|').map(|c| c.trim().to_string()).collect();
                parsed_rows.push(cells);
            }
            if !parsed_rows.is_empty() {
                spec.table_headers = parsed_rows.remove(0);
                spec.table_rows = parsed_rows;
            }
        }

        // Two-column sub-blocks
        if sub_blocks.len() >= 2 {
            spec.left_title = Some(sub_blocks[0].0.clone());
            spec.left_bullets = sub_blocks[0].1.clone();
            spec.right_title = Some(sub_blocks[1].0.clone());
            spec.right_bullets = sub_blocks[1].1.clone();
            for extra in sub_blocks.iter().skip(2) {
                if !extra.0.is_empty() {
                    spec.right_bullets
                        .push(BulletItem::new(&format!("**{}**", extra.0), 0, false));
                }
                spec.right_bullets.extend(extra.1.clone());
            }
        } else if sub_blocks.len() == 1 {
            if spec.subtitle.is_none() && !sub_blocks[0].0.is_empty() {
                spec.subtitle = Some(sub_blocks[0].0.clone());
            }
            spec.bullets.extend(sub_blocks[0].1.clone());
        }

        if !quote_lines.is_empty() {
            let is_quote_layout = spec.layout == Some(SlideLayoutKind::BigNumberOrQuote)
                && spec.big_number.is_none();
            if is_quote_layout
                || (spec.layout.is_none()
                    && spec.bullets.is_empty()
                    && spec.table_headers.is_empty()
                    && spec.image_path.is_none()
                    && spec.big_number.is_none())
            {
                spec.quote = Some(quote_lines.join("\n"));
            } else if spec.callout_body.is_none() {
                spec.callout_body = Some(quote_lines.join(" "));
            }
        }

        let cleaned_notes = notes_lines.join("\n").trim().to_string();
        if !cleaned_notes.is_empty() {
            spec.notes = Some(cleaned_notes);
        }

        if spec.layout.is_none() && chunk.h_level == 1 {
            if idx == 0 {
                spec.layout = Some(SlideLayoutKind::Title);
                if deck.title.is_none() && !spec.title.is_empty() {
                    deck.title = Some(spec.title.clone());
                }
            } else if spec.bullets.is_empty()
                && spec.table_headers.is_empty()
                && spec.left_bullets.is_empty()
                && spec.image_path.is_none()
            {
                spec.layout = Some(SlideLayoutKind::Section);
            }
        }

        deck.slides.push(spec);
    }

    if deck.slides.is_empty() {
        return Err("Markdown outline produced zero slides".to_string());
    }
    if deck.title.is_none() {
        deck.title = deck
            .slides
            .first()
            .map(|s| s.title.clone())
            .filter(|t| !t.is_empty());
    }

    Ok(deck)
}

fn extract_heading_layout_tag(raw_heading: &str) -> (String, Option<SlideLayoutKind>) {
    let trimmed = raw_heading.trim();
    if let Some(open_br) = trimmed.rfind('[')
        && trimmed.ends_with(']')
    {
        let inside = trimmed[open_br + 1..trimmed.len() - 1].trim();
        let candidate = strip_case_insensitive_prefix(inside, "layout:")
            .unwrap_or(inside)
            .trim();
        if let Some(kind) = SlideLayoutKind::parse_str(candidate) {
            return (trimmed[..open_br].trim().to_string(), Some(kind));
        }
    }
    (trimmed.to_string(), None)
}

fn strip_case_insensitive_prefix<'a>(s: &'a str, prefix_lower: &str) -> Option<&'a str> {
    let head = s.get(..prefix_lower.len())?;
    if head.eq_ignore_ascii_case(prefix_lower) {
        s.get(prefix_lower.len()..)
    } else {
        None
    }
}

/// Rejects unresolved skeleton/placeholder tokens so `.pptx` deliverables never ship empty stubs.
pub fn find_unresolved_pptx_placeholder(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    for exact_sub in [
        "[TODO]",
        "TODO:",
        "{{",
        "[insert",
        "[Insert",
        "[điền sau]",
        "[Giá]",
        "[Lãi suất]",
        "chưa có dữ liệu công bố",
        "DD/MM/YYYY",
        "Dữ liệu mẫu",
        "Click to edit Master",
    ] {
        if trimmed.contains(exact_sub) {
            return Some(exact_sub.to_string());
        }
    }
    if let Some(open_idx) = trimmed.find("<<")
        && let Some(close_rel) = trimmed[open_idx + 2..].find(">>")
        && close_rel > 0
        && close_rel <= 80
    {
        return Some(trimmed[open_idx..open_idx + 2 + close_rel + 2].to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("lorem ipsum") {
        return Some("lorem ipsum".to_string());
    }
    for word in lower.split(|c: char| !c.is_ascii_alphabetic()) {
        if word.len() >= 3 && word.chars().all(|c| c == 'x') {
            return Some(word.to_string());
        }
    }
    None
}

fn validate_deck_no_placeholders(deck: &DeckOutline) -> Result<(), String> {
    let check = |slide_idx: usize, field: &str, text: &str| -> Result<(), String> {
        if let Some(tok) = find_unresolved_pptx_placeholder(text) {
            return Err(format!(
                "refusing to generate .pptx with unresolved placeholder `{tok}` on slide {} ({field}); populate real verified content first",
                slide_idx + 1
            ));
        }
        Ok(())
    };

    for (i, s) in deck.slides.iter().enumerate() {
        check(i, "title", &s.title)?;
        if let Some(ref sub) = s.subtitle {
            check(i, "subtitle", sub)?;
        }
        for b in &s.bullets {
            check(i, "bullets", &b.text)?;
        }
        for p in &s.body {
            check(i, "body", p)?;
        }
        if let Some(ref cb) = s.callout_body {
            check(i, "callout", cb)?;
        }
        for b in &s.left_bullets {
            check(i, "left_bullets", &b.text)?;
        }
        for b in &s.right_bullets {
            check(i, "right_bullets", &b.text)?;
        }
        for h in &s.table_headers {
            check(i, "table.headers", h)?;
        }
        for row in &s.table_rows {
            for cell in row {
                check(i, "table.rows", cell)?;
            }
        }
        if let Some(ref bn) = s.big_number {
            check(i, "big_number", bn)?;
        }
        if let Some(ref sl) = s.stat_label {
            check(i, "stat_label", sl)?;
        }
        if let Some(ref q) = s.quote {
            check(i, "quote", q)?;
        }
        if let Some(ref cap) = s.caption {
            check(i, "caption", cap)?;
        }
        if let Some(ref n) = s.notes {
            check(i, "notes", n)?;
        }
    }
    Ok(())
}

fn estimate_wrapped_lines(text: &str, font_pt: f64, box_width_pt: f64) -> usize {
    let plain = strip_inline_markdown_markers(text);
    let char_count = plain.chars().count();
    if char_count == 0 {
        return 1;
    }
    let avg_char_w = (font_pt * 0.54).max(4.0);
    let chars_per_line = ((box_width_pt / avg_char_w).floor() as usize).max(8);
    let mut lines = 0usize;
    for raw_line in plain.split('\n') {
        let len = raw_line.trim().chars().count();
        if len == 0 {
            lines += 1;
        } else {
            lines += len.div_ceil(chars_per_line);
        }
    }
    lines.max(1)
}

fn estimate_bullets_height_pt(
    bullets: &[BulletItem],
    body: &[String],
    font_pt: f64,
    box_width_pt: f64,
    space_after_pt: f64,
) -> f64 {
    let line_h = font_pt * 1.28;
    let mut total = 0.0;
    for b in bullets {
        let indent_pt = 18.0 + (b.level as f64) * 20.0;
        let avail_w = (box_width_pt - indent_pt).max(80.0);
        let lines = estimate_wrapped_lines(&b.text, font_pt, avail_w) as f64;
        total += lines * line_h + space_after_pt;
    }
    for p in body {
        let lines = estimate_wrapped_lines(p, font_pt, box_width_pt) as f64;
        total += lines * line_h + space_after_pt;
    }
    total
}

fn pick_fitting_body_font(
    bullets: &[BulletItem],
    body: &[String],
    box_width_pt: f64,
    box_height_pt: f64,
) -> Option<f64> {
    for candidate in [16.0, 15.0, MIN_BODY_FONT_PT] {
        let h = estimate_bullets_height_pt(bullets, body, candidate, box_width_pt, 8.0);
        if h <= box_height_pt {
            return Some(candidate);
        }
    }
    None
}

fn chunk_items_by_height<T, F>(
    items: &[T],
    max_height_pt: f64,
    max_items_per_chunk: usize,
    mut item_height_fn: F,
) -> Vec<Vec<T>>
where
    T: Clone,
    F: FnMut(&T) -> f64,
{
    if items.is_empty() {
        return Vec::new();
    }
    let mut chunks: Vec<Vec<T>> = Vec::new();
    let mut cur: Vec<T> = Vec::new();
    let mut cur_h = 0.0;

    for item in items {
        let h = item_height_fn(item);
        let would_overflow = !cur.is_empty()
            && (cur_h + h > max_height_pt || cur.len() >= max_items_per_chunk);
        if would_overflow {
            chunks.push(cur);
            cur = Vec::new();
            cur_h = 0.0;
        }
        cur.push(item.clone());
        cur_h += h;
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

fn continuation_title(base: &str, part_idx: usize, total_parts: usize) -> String {
    let cleaned = clean_slide_title(base);
    if part_idx == 0 || total_parts <= 1 {
        cleaned
    } else {
        format!("{cleaned} ({}/{total_parts})", part_idx + 1)
    }
}

/// Expands slides deterministically when content overflows at the `14pt` body-text floor,
/// splitting across continuation slides instead of shrinking text to unreadable sizes.
fn finalize_and_split_slides(
    deck: &DeckOutline,
    workspace: Option<&Path>,
) -> Result<(Vec<FinalizedSlide>, Vec<EmbeddedImage>, usize), String> {
    let mut finalized: Vec<FinalizedSlide> = Vec::new();
    let mut media: Vec<EmbeddedImage> = Vec::new();
    let mut overflow_splits = 0usize;

    for (idx, spec) in deck.slides.iter().enumerate() {
        let layout = spec.effective_layout(idx);
        let base_title = if spec.title.trim().is_empty() {
            deck.title
                .clone()
                .unwrap_or_else(|| format!("Slide {}", idx + 1))
        } else {
            clean_slide_title(&spec.title)
        };

        match layout {
            SlideLayoutKind::Title | SlideLayoutKind::Section => {
                finalized.push(FinalizedSlide {
                    layout,
                    title: base_title,
                    subtitle: spec.subtitle.clone(),
                    kicker: spec.kicker.clone(),
                    bullets: Vec::new(),
                    body: spec.body.clone(),
                    callout_title: None,
                    callout_body: None,
                    left_title: None,
                    left_bullets: Vec::new(),
                    right_title: None,
                    right_bullets: Vec::new(),
                    table_headers: Vec::new(),
                    table_rows: Vec::new(),
                    big_number: None,
                    stat_label: None,
                    quote: None,
                    attribution: None,
                    image_rel_idx: None,
                    caption: None,
                    notes: spec.notes.clone(),
                    body_font_pt: 18.0,
                });
            }
            SlideLayoutKind::TitleAndContent => {
                let has_callout = spec.callout_body.is_some();
                let box_w = if has_callout { 536.0 } else { 824.0 };
                let box_h = 330.0;

                // Combine body paragraphs into non-bulleted or bulleted items if needed
                if let Some(fit_pt) =
                    pick_fitting_body_font(&spec.bullets, &spec.body, box_w, box_h)
                    && spec.bullets.len() + spec.body.len() <= 7
                {
                    finalized.push(FinalizedSlide {
                        layout,
                        title: base_title,
                        subtitle: spec.subtitle.clone(),
                        kicker: spec.kicker.clone(),
                        bullets: spec.bullets.clone(),
                        body: spec.body.clone(),
                        callout_title: spec.callout_title.clone(),
                        callout_body: spec.callout_body.clone(),
                        left_title: None,
                        left_bullets: Vec::new(),
                        right_title: None,
                        right_bullets: Vec::new(),
                        table_headers: Vec::new(),
                        table_rows: Vec::new(),
                        big_number: None,
                        stat_label: None,
                        quote: None,
                        attribution: None,
                        image_rel_idx: None,
                        caption: None,
                        notes: spec.notes.clone(),
                        body_font_pt: fit_pt,
                    });
                } else {
                    // Convert any trailing body lines + bullets into splittable chunks at >=14pt
                    let mut all_bullets = spec.bullets.clone();
                    if all_bullets.is_empty() {
                        let body_chunks = chunk_items_by_height(&spec.body, box_h, 5, |p| {
                            (estimate_wrapped_lines(p, MIN_BODY_FONT_PT, box_w) as f64)
                                * (MIN_BODY_FONT_PT * 1.28)
                                + 8.0
                        });
                        let total = body_chunks.len().max(1);
                        if total > 1 {
                            overflow_splits += total - 1;
                        }
                        for (p_idx, chunk) in body_chunks.into_iter().enumerate() {
                            let pt = pick_fitting_body_font(&[], &chunk, box_w, box_h)
                                .unwrap_or(MIN_BODY_FONT_PT);
                            finalized.push(FinalizedSlide {
                                layout,
                                title: continuation_title(&base_title, p_idx, total),
                                subtitle: if p_idx == 0 { spec.subtitle.clone() } else { None },
                                kicker: spec.kicker.clone(),
                                bullets: Vec::new(),
                                body: chunk,
                                callout_title: if p_idx == 0 {
                                    spec.callout_title.clone()
                                } else {
                                    None
                                },
                                callout_body: if p_idx == 0 {
                                    spec.callout_body.clone()
                                } else {
                                    None
                                },
                                left_title: None,
                                left_bullets: Vec::new(),
                                right_title: None,
                                right_bullets: Vec::new(),
                                table_headers: Vec::new(),
                                table_rows: Vec::new(),
                                big_number: None,
                                stat_label: None,
                                quote: None,
                                attribution: None,
                                image_rel_idx: None,
                                caption: None,
                                notes: if p_idx == 0 { spec.notes.clone() } else { None },
                                body_font_pt: pt,
                            });
                        }
                    } else {
                        for p in &spec.body {
                            all_bullets.push(BulletItem::new(p, 0, false));
                        }
                        let b_chunks = chunk_items_by_height(&all_bullets, box_h, 6, |b| {
                            let avail_w = (box_w - 18.0 - (b.level as f64) * 20.0).max(80.0);
                            (estimate_wrapped_lines(&b.text, MIN_BODY_FONT_PT, avail_w) as f64)
                                * (MIN_BODY_FONT_PT * 1.28)
                                + 8.0
                        });
                        let total = b_chunks.len().max(1);
                        if total > 1 {
                            overflow_splits += total - 1;
                        }
                        for (p_idx, chunk) in b_chunks.into_iter().enumerate() {
                            let pt = pick_fitting_body_font(&chunk, &[], box_w, box_h)
                                .unwrap_or(MIN_BODY_FONT_PT);
                            finalized.push(FinalizedSlide {
                                layout,
                                title: continuation_title(&base_title, p_idx, total),
                                subtitle: if p_idx == 0 { spec.subtitle.clone() } else { None },
                                kicker: spec.kicker.clone(),
                                bullets: chunk,
                                body: Vec::new(),
                                callout_title: if p_idx == 0 {
                                    spec.callout_title.clone()
                                } else {
                                    None
                                },
                                callout_body: if p_idx == 0 {
                                    spec.callout_body.clone()
                                } else {
                                    None
                                },
                                left_title: None,
                                left_bullets: Vec::new(),
                                right_title: None,
                                right_bullets: Vec::new(),
                                table_headers: Vec::new(),
                                table_rows: Vec::new(),
                                big_number: None,
                                stat_label: None,
                                quote: None,
                                attribution: None,
                                image_rel_idx: None,
                                caption: None,
                                notes: if p_idx == 0 { spec.notes.clone() } else { None },
                                body_font_pt: pt,
                            });
                        }
                    }
                }
            }
            SlideLayoutKind::TwoColumn => {
                // If caller passed `bullets` instead of `left_bullets`/`right_bullets`, split evenly!
                let (left_src, right_src) =
                    if spec.left_bullets.is_empty() && spec.right_bullets.is_empty() && !spec.bullets.is_empty() {
                        let mid = spec.bullets.len().div_ceil(2);
                        (spec.bullets[..mid].to_vec(), spec.bullets[mid..].to_vec())
                    } else {
                        (spec.left_bullets.clone(), spec.right_bullets.clone())
                    };
                let col_w = 384.0;
                let col_h = if spec.left_title.is_some() || spec.right_title.is_some() {
                    294.0
                } else {
                    330.0
                };
                let left_chunks = chunk_items_by_height(&left_src, col_h, 5, |b| {
                    let avail_w = (col_w - 18.0 - (b.level as f64) * 18.0).max(80.0);
                    (estimate_wrapped_lines(&b.text, MIN_BODY_FONT_PT, avail_w) as f64)
                        * (MIN_BODY_FONT_PT * 1.28)
                        + 8.0
                });
                let right_chunks = chunk_items_by_height(&right_src, col_h, 5, |b| {
                    let avail_w = (col_w - 18.0 - (b.level as f64) * 18.0).max(80.0);
                    (estimate_wrapped_lines(&b.text, MIN_BODY_FONT_PT, avail_w) as f64)
                        * (MIN_BODY_FONT_PT * 1.28)
                        + 8.0
                });
                let total = left_chunks.len().max(right_chunks.len()).max(1);
                if total > 1 {
                    overflow_splits += total - 1;
                }
                for p_idx in 0..total {
                    let lc = left_chunks.get(p_idx).cloned().unwrap_or_default();
                    let rc = right_chunks.get(p_idx).cloned().unwrap_or_default();
                    let l_pt =
                        pick_fitting_body_font(&lc, &[], col_w, col_h).unwrap_or(MIN_BODY_FONT_PT);
                    let r_pt =
                        pick_fitting_body_font(&rc, &[], col_w, col_h).unwrap_or(MIN_BODY_FONT_PT);
                    finalized.push(FinalizedSlide {
                        layout,
                        title: continuation_title(&base_title, p_idx, total),
                        subtitle: None,
                        kicker: spec.kicker.clone(),
                        bullets: Vec::new(),
                        body: Vec::new(),
                        callout_title: None,
                        callout_body: None,
                        left_title: spec.left_title.clone(),
                        left_bullets: lc,
                        right_title: spec.right_title.clone(),
                        right_bullets: rc,
                        table_headers: Vec::new(),
                        table_rows: Vec::new(),
                        big_number: None,
                        stat_label: None,
                        quote: None,
                        attribution: None,
                        image_rel_idx: None,
                        caption: None,
                        notes: if p_idx == 0 { spec.notes.clone() } else { None },
                        body_font_pt: l_pt.min(r_pt).min(15.0),
                    });
                }
            }
            SlideLayoutKind::Table => {
                let col_count = spec
                    .table_headers
                    .len()
                    .max(spec.table_rows.iter().map(Vec::len).max().unwrap_or(1))
                    .max(1);
                let col_widths = compute_table_col_widths_pt(&spec.table_headers, &spec.table_rows, col_count, 872.0);
                let max_tbl_h = if spec.caption.is_some() || spec.subtitle.is_some() {
                    328.0
                } else {
                    364.0
                };
                let header_h = estimate_table_row_height_pt(&spec.table_headers, &col_widths, MIN_BODY_FONT_PT);
                let avail_rows_h = (max_tbl_h - header_h).max(72.0);

                let row_chunks = chunk_items_by_height(&spec.table_rows, avail_rows_h, 8, |row| {
                    estimate_table_row_height_pt(row, &col_widths, MIN_BODY_FONT_PT)
                });
                let total = row_chunks.len().max(1);
                if total > 1 {
                    overflow_splits += total - 1;
                }
                if row_chunks.is_empty() {
                    finalized.push(FinalizedSlide {
                        layout,
                        title: base_title,
                        subtitle: spec.subtitle.clone(),
                        kicker: spec.kicker.clone(),
                        bullets: Vec::new(),
                        body: Vec::new(),
                        callout_title: None,
                        callout_body: None,
                        left_title: None,
                        left_bullets: Vec::new(),
                        right_title: None,
                        right_bullets: Vec::new(),
                        table_headers: spec.table_headers.clone(),
                        table_rows: Vec::new(),
                        big_number: None,
                        stat_label: None,
                        quote: None,
                        attribution: None,
                        image_rel_idx: None,
                        caption: spec.caption.clone().or_else(|| spec.subtitle.clone()),
                        notes: spec.notes.clone(),
                        body_font_pt: MIN_BODY_FONT_PT,
                    });
                } else {
                    for (p_idx, r_chunk) in row_chunks.into_iter().enumerate() {
                        finalized.push(FinalizedSlide {
                            layout,
                            title: continuation_title(&base_title, p_idx, total),
                            subtitle: None,
                            kicker: spec.kicker.clone(),
                            bullets: Vec::new(),
                            body: Vec::new(),
                            callout_title: None,
                            callout_body: None,
                            left_title: None,
                            left_bullets: Vec::new(),
                            right_title: None,
                            right_bullets: Vec::new(),
                            table_headers: spec.table_headers.clone(),
                            table_rows: r_chunk,
                            big_number: None,
                            stat_label: None,
                            quote: None,
                            attribution: None,
                            image_rel_idx: None,
                            caption: if p_idx == 0 {
                                spec.caption.clone().or_else(|| spec.subtitle.clone())
                            } else {
                                None
                            },
                            notes: if p_idx == 0 { spec.notes.clone() } else { None },
                            body_font_pt: MIN_BODY_FONT_PT,
                        });
                    }
                }
            }
            SlideLayoutKind::BigNumberOrQuote => {
                if spec.big_number.is_some() {
                    let right_w = 420.0;
                    let right_h = 318.0;
                    let mut support_bullets = spec.bullets.clone();
                    for p in &spec.body {
                        support_bullets.push(BulletItem::new(p, 0, false));
                    }
                    let chunks = chunk_items_by_height(&support_bullets, right_h, 5, |b| {
                        let avail_w = (right_w - 18.0 - (b.level as f64) * 18.0).max(80.0);
                        (estimate_wrapped_lines(&b.text, MIN_BODY_FONT_PT, avail_w) as f64)
                            * (MIN_BODY_FONT_PT * 1.28)
                            + 8.0
                    });
                    if chunks.len() <= 1 {
                        let items = chunks.into_iter().next().unwrap_or_default();
                        let pt = pick_fitting_body_font(&items, &[], right_w, right_h)
                            .unwrap_or(MIN_BODY_FONT_PT)
                            .min(15.0);
                        finalized.push(FinalizedSlide {
                            layout,
                            title: base_title,
                            subtitle: spec.subtitle.clone(),
                            kicker: spec.kicker.clone(),
                            bullets: items,
                            body: Vec::new(),
                            callout_title: None,
                            callout_body: None,
                            left_title: None,
                            left_bullets: Vec::new(),
                            right_title: None,
                            right_bullets: Vec::new(),
                            table_headers: Vec::new(),
                            table_rows: Vec::new(),
                            big_number: spec.big_number.clone(),
                            stat_label: spec
                                .stat_label
                                .clone()
                                .or_else(|| spec.subtitle.clone()),
                            quote: None,
                            attribution: spec.attribution.clone(),
                            image_rel_idx: None,
                            caption: spec.caption.clone(),
                            notes: spec.notes.clone(),
                            body_font_pt: pt,
                        });
                    } else {
                        let total = chunks.len();
                        overflow_splits += total - 1;
                        for (p_idx, chunk) in chunks.into_iter().enumerate() {
                            if p_idx == 0 {
                                finalized.push(FinalizedSlide {
                                    layout,
                                    title: continuation_title(&base_title, 0, total),
                                    subtitle: spec.subtitle.clone(),
                                    kicker: spec.kicker.clone(),
                                    bullets: chunk,
                                    body: Vec::new(),
                                    callout_title: None,
                                    callout_body: None,
                                    left_title: None,
                                    left_bullets: Vec::new(),
                                    right_title: None,
                                    right_bullets: Vec::new(),
                                    table_headers: Vec::new(),
                                    table_rows: Vec::new(),
                                    big_number: spec.big_number.clone(),
                                    stat_label: spec
                                        .stat_label
                                        .clone()
                                        .or_else(|| spec.subtitle.clone()),
                                    quote: None,
                                    attribution: spec.attribution.clone(),
                                    image_rel_idx: None,
                                    caption: spec.caption.clone(),
                                    notes: spec.notes.clone(),
                                    body_font_pt: MIN_BODY_FONT_PT,
                                });
                            } else {
                                finalized.push(FinalizedSlide {
                                    layout: SlideLayoutKind::TitleAndContent,
                                    title: continuation_title(&base_title, p_idx, total),
                                    subtitle: None,
                                    kicker: spec.kicker.clone(),
                                    bullets: chunk,
                                    body: Vec::new(),
                                    callout_title: None,
                                    callout_body: None,
                                    left_title: None,
                                    left_bullets: Vec::new(),
                                    right_title: None,
                                    right_bullets: Vec::new(),
                                    table_headers: Vec::new(),
                                    table_rows: Vec::new(),
                                    big_number: None,
                                    stat_label: None,
                                    quote: None,
                                    attribution: None,
                                    image_rel_idx: None,
                                    caption: None,
                                    notes: None,
                                    body_font_pt: 15.0,
                                });
                            }
                        }
                    }
                } else {
                    let raw_quote = spec
                        .quote
                        .clone()
                        .or_else(|| (!spec.body.is_empty()).then(|| spec.body.join("\n")))
                        .or_else(|| {
                            (!spec.bullets.is_empty()).then(|| {
                                spec.bullets
                                    .iter()
                                    .map(|b| b.text.as_str())
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                        })
                        .or_else(|| spec.callout_body.clone())
                        .or_else(|| spec.subtitle.clone())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            format!(
                                "quote slide `{base_title}` is missing `quote` text (or `>` blockquote lines); refusing to duplicate the slide title as quote body"
                            )
                        })?;
                    if raw_quote.eq_ignore_ascii_case(base_title.trim()) {
                        return Err(format!(
                            "quote slide `{base_title}` quote body duplicates the slide title; provide real quotation text"
                        ));
                    }
                    let quote_lines_vec: Vec<String> = raw_quote
                        .split('\n')
                        .flat_map(|line| line.split(" / "))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect();
                    let quote_text = if quote_lines_vec.is_empty() {
                        raw_quote
                    } else {
                        quote_lines_vec.join("\n")
                    };
                    let q_pt = [22.0, 20.0, 18.0, 16.0, 15.0, MIN_BODY_FONT_PT]
                        .into_iter()
                        .find(|&pt| {
                            (estimate_wrapped_lines(&quote_text, pt, 720.0) as f64) * (pt * 1.32)
                                <= 228.0
                        })
                        .unwrap_or(MIN_BODY_FONT_PT);

                    finalized.push(FinalizedSlide {
                        layout,
                        title: base_title,
                        subtitle: None,
                        kicker: spec.kicker.clone(),
                        bullets: Vec::new(),
                        body: Vec::new(),
                        callout_title: None,
                        callout_body: None,
                        left_title: None,
                        left_bullets: Vec::new(),
                        right_title: None,
                        right_bullets: Vec::new(),
                        table_headers: Vec::new(),
                        table_rows: Vec::new(),
                        big_number: None,
                        stat_label: None,
                        quote: Some(quote_text),
                        attribution: spec.attribution.clone().or_else(|| spec.subtitle.clone()),
                        image_rel_idx: None,
                        caption: None,
                        notes: spec.notes.clone(),
                        body_font_pt: q_pt,
                    });
                }
            }
            SlideLayoutKind::ImageWithCaption => {
                let media_idx = load_or_render_slide_image(
                    spec,
                    &base_title,
                    &deck.theme,
                    workspace,
                    media.len() + 1,
                )
                .map(|img| {
                    let idx_m = media.len();
                    media.push(img);
                    idx_m
                })?;

                let mut side_bullets = spec.bullets.clone();
                for p in &spec.body {
                    side_bullets.push(BulletItem::new(p, 0, false));
                }

                if side_bullets.is_empty() {
                    finalized.push(FinalizedSlide {
                        layout,
                        title: base_title,
                        subtitle: None,
                        kicker: spec.kicker.clone(),
                        bullets: Vec::new(),
                        body: Vec::new(),
                        callout_title: None,
                        callout_body: None,
                        left_title: None,
                        left_bullets: Vec::new(),
                        right_title: None,
                        right_bullets: Vec::new(),
                        table_headers: Vec::new(),
                        table_rows: Vec::new(),
                        big_number: None,
                        stat_label: None,
                        quote: None,
                        attribution: None,
                        image_rel_idx: Some(media_idx),
                        caption: spec.caption.clone().or_else(|| spec.subtitle.clone()),
                        notes: spec.notes.clone(),
                        body_font_pt: 15.0,
                    });
                } else {
                    let side_w = 332.0;
                    let side_h = 324.0;
                    let chunks = chunk_items_by_height(&side_bullets, side_h, 5, |b| {
                        let avail_w = (side_w - 18.0 - (b.level as f64) * 18.0).max(80.0);
                        (estimate_wrapped_lines(&b.text, MIN_BODY_FONT_PT, avail_w) as f64)
                            * (MIN_BODY_FONT_PT * 1.28)
                            + 8.0
                    });
                    let total = chunks.len().max(1);
                    if total > 1 {
                        overflow_splits += total - 1;
                    }
                    for (p_idx, chunk) in chunks.into_iter().enumerate() {
                        if p_idx == 0 {
                            let pt = pick_fitting_body_font(&chunk, &[], side_w, side_h)
                                .unwrap_or(MIN_BODY_FONT_PT)
                                .min(15.0);
                            finalized.push(FinalizedSlide {
                                layout,
                                title: continuation_title(&base_title, 0, total),
                                subtitle: None,
                                kicker: spec.kicker.clone(),
                                bullets: chunk,
                                body: Vec::new(),
                                callout_title: None,
                                callout_body: None,
                                left_title: None,
                                left_bullets: Vec::new(),
                                right_title: None,
                                right_bullets: Vec::new(),
                                table_headers: Vec::new(),
                                table_rows: Vec::new(),
                                big_number: None,
                                stat_label: None,
                                quote: None,
                                attribution: None,
                                image_rel_idx: Some(media_idx),
                                caption: spec.caption.clone().or_else(|| spec.subtitle.clone()),
                                notes: spec.notes.clone(),
                                body_font_pt: pt,
                            });
                        } else {
                            finalized.push(FinalizedSlide {
                                layout: SlideLayoutKind::TitleAndContent,
                                title: continuation_title(&base_title, p_idx, total),
                                subtitle: None,
                                kicker: spec.kicker.clone(),
                                bullets: chunk,
                                body: Vec::new(),
                                callout_title: None,
                                callout_body: None,
                                left_title: None,
                                left_bullets: Vec::new(),
                                right_title: None,
                                right_bullets: Vec::new(),
                                table_headers: Vec::new(),
                                table_rows: Vec::new(),
                                big_number: None,
                                stat_label: None,
                                quote: None,
                                attribution: None,
                                image_rel_idx: None,
                                caption: None,
                                notes: None,
                                body_font_pt: 15.0,
                            });
                        }
                    }
                }
            }
        }
    }

    Ok((finalized, media, overflow_splits))
}

fn load_or_render_slide_image(
    spec: &SlideSpec,
    slide_title: &str,
    theme: &PptxTheme,
    workspace: Option<&Path>,
    seq: usize,
) -> Result<EmbeddedImage, String> {
    if let Some(ref svg_markup) = spec.svg {
        return rasterize_svg_to_png(svg_markup, 1200, 800, seq);
    }

    if let Some(ref raw_img_path) = spec.image_path {
        let img_path = resolve_path(workspace, raw_img_path);
        if !img_path.is_file() {
            return Err(format!(
                "image file not found for `image_with_caption` slide: `{}`",
                img_path.display()
            ));
        }
        let meta = fs::metadata(&img_path)
            .map_err(|e| format!("failed to stat image `{}`: {e}", img_path.display()))?;
        if meta.len() > MAX_IMAGE_BYTES {
            return Err(format!(
                "image `{}` exceeds {MAX_IMAGE_BYTES} byte limit",
                img_path.display()
            ));
        }
        let ext_lower = img_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if ext_lower == "svg" {
            let svg_str = fs::read_to_string(&img_path)
                .map_err(|e| format!("failed to read SVG `{}`: {e}", img_path.display()))?;
            return rasterize_svg_to_png(&svg_str, 1200, 800, seq);
        }
        let bytes = fs::read(&img_path)
            .map_err(|e| format!("failed to read image `{}`: {e}", img_path.display()))?;
        let (ext, content_type, dims) = classify_raster_image(&bytes, &ext_lower)?;
        return Ok(EmbeddedImage {
            filename: format!("image{seq}.{ext}"),
            ext,
            content_type,
            bytes,
            px_width: dims.0,
            px_height: dims.1,
        });
    }

    // Generate a clean deterministic diagram graphic when `image_with_caption` has no external file.
    let caption_label = spec
        .caption
        .as_deref()
        .unwrap_or(slide_title)
        .chars()
        .take(56)
        .collect::<String>();
    let fallback_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1200 800" width="1200" height="800">
  <rect width="1200" height="800" rx="28" fill="#{sec}"/>
  <rect x="48" y="48" width="1104" height="704" rx="20" fill="#FFFFFF" stroke="#{bdr}" stroke-width="4"/>
  <circle cx="260" cy="360" r="110" fill="#{pri}"/>
  <circle cx="600" cy="360" r="110" fill="#{acc}"/>
  <circle cx="940" cy="360" r="110" fill="#{pri}"/>
  <line x1="370" y1="360" x2="490" y2="360" stroke="#{pri}" stroke-width="8"/>
  <line x1="710" y1="360" x2="830" y2="360" stroke="#{pri}" stroke-width="8"/>
  <text x="260" y="374" text-anchor="middle" font-family="Arial, sans-serif" font-size="42" font-weight="bold" fill="#FFFFFF">01</text>
  <text x="600" y="374" text-anchor="middle" font-family="Arial, sans-serif" font-size="42" font-weight="bold" fill="#FFFFFF">02</text>
  <text x="940" y="374" text-anchor="middle" font-family="Arial, sans-serif" font-size="42" font-weight="bold" fill="#FFFFFF">03</text>
  <text x="600" y="610" text-anchor="middle" font-family="Arial, sans-serif" font-size="32" font-weight="bold" fill="#{txt}">{lbl}</text>
</svg>"##,
        sec = theme.secondary,
        bdr = theme.card_border,
        pri = theme.primary,
        acc = theme.accent,
        txt = theme.text,
        lbl = escape_xml(&caption_label),
    );
    rasterize_svg_to_png(&fallback_svg, 1200, 800, seq)
}

fn rasterize_svg_to_png(
    svg_markup: &str,
    target_w: u32,
    target_h: u32,
    seq: usize,
) -> Result<EmbeddedImage, String> {
    if svg_markup.len() > MAX_SVG_BYTES {
        return Err(format!(
            "SVG markup exceeds {MAX_SVG_BYTES} byte limit"
        ));
    }
    let opt = usvg::Options {
        font_family: if cfg!(windows) {
            "Segoe UI".to_string()
        } else {
            "DejaVu Sans".to_string()
        },
        ..usvg::Options::default()
    };
    let resolvers = Resolvers {
        font: pptx_font_resolver(),
        ..Resolvers::default()
    };
    let tree = usvg::Tree::from_str(svg_markup, &opt, &resolvers)
        .map_err(|e| format!("invalid SVG markup on slide: {e}"))?;
    let sz = tree.size();
    let src_w = if sz.width().is_finite() && sz.width() > 0.0 {
        sz.width()
    } else {
        target_w as f32
    };
    let src_h = if sz.height().is_finite() && sz.height() > 0.0 {
        sz.height()
    } else {
        target_h as f32
    };

    let out_w = (src_w.round() as u32).clamp(240, 2400);
    let out_h = (src_h.round() as u32).clamp(180, 1800);
    let mut pixmap = Pixmap::new(out_w, out_h)
        .ok_or_else(|| format!("failed to allocate {out_w}x{out_h} SVG pixmap"))?;
    pixmap.fill(Color::WHITE);

    let sx = out_w as f32 / src_w;
    let sy = out_h as f32 / src_h;
    let uniform = sx.min(sy);
    let tx = (out_w as f32 - src_w * uniform) * 0.5;
    let ty = (out_h as f32 - src_h * uniform) * 0.5;
    resvg::render(
        &tree,
        Transform::from_row(uniform, 0.0, 0.0, uniform, tx, ty),
        &mut pixmap.as_mut(),
    );
    let bytes = pixmap
        .encode_png()
        .map_err(|e| format!("failed to encode PNG from SVG: {e}"))?;

    Ok(EmbeddedImage {
        filename: format!("image{seq}.png"),
        ext: "png",
        content_type: "image/png",
        bytes,
        px_width: out_w,
        px_height: out_h,
    })
}

fn classify_raster_image(
    bytes: &[u8],
    ext_hint: &str,
) -> Result<(&'static str, &'static str, (u32, u32)), String> {
    if bytes.len() >= 24 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]).max(1);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]).max(1);
        return Ok(("png", "image/png", (w, h)));
    }
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let dims = parse_jpeg_dimensions(bytes).unwrap_or((1200, 800));
        return Ok(("jpeg", "image/jpeg", dims));
    }
    if bytes.len() >= 10 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        let w = (u16::from_le_bytes([bytes[6], bytes[7]]) as u32).max(1);
        let h = (u16::from_le_bytes([bytes[8], bytes[9]]) as u32).max(1);
        return Ok(("gif", "image/gif", (w, h)));
    }
    Err(format!(
        "unsupported or corrupt image format (ext `{ext_hint}`); use PNG, JPEG, GIF, or SVG"
    ))
}

fn parse_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2usize;
    while i + 9 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = bytes[i + 1];
        if marker == 0xFF {
            i += 1;
            continue;
        }
        if matches!(
            marker,
            0xC0 | 0xC1 | 0xC2 | 0xC3 | 0xC5 | 0xC6 | 0xC7 | 0xC9 | 0xCA | 0xCB | 0xCD | 0xCE | 0xCF
        ) {
            let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
            if w > 0 && h > 0 {
                return Some((w, h));
            }
        }
        if matches!(marker, 0xD8 | 0xD9) {
            i += 2;
            continue;
        }
        if i + 4 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        if seg_len < 2 {
            break;
        }
        i += 2 + seg_len;
    }
    None
}

/// Deterministically compiles [`DeckOutline`] into a valid 16:9 OOXML `.pptx` file.
pub fn build_pptx_from_outline(
    deck: &DeckOutline,
    output_path: &Path,
    workspace: Option<&Path>,
) -> Result<PptxBuildReport, String> {
    if deck.slides.is_empty() {
        return Err("outline contains zero slides; refusing to generate empty .pptx".to_string());
    }
    validate_deck_no_placeholders(deck)?;

    let (slides, media, overflow_splits) = finalize_and_split_slides(deck, workspace)?;
    if slides.is_empty() {
        return Err("finalized slide deck is empty".to_string());
    }

    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create output directory `{}`: {e}",
                parent.display()
            )
        })?;
    }

    let archive_bytes = encode_pptx_zip(deck, &slides, &media)?;
    write_atomic(output_path, &archive_bytes)?;
    crate::verifier::verify_deliverable_file(output_path)?;

    let mut layouts_used = Vec::new();
    for s in &slides {
        let name = s.layout.canonical_name().to_string();
        if !layouts_used.contains(&name) {
            layouts_used.push(name);
        }
    }
    let notes_count = slides
        .iter()
        .filter(|s| s.notes.as_deref().is_some_and(|n| !n.trim().is_empty()))
        .count();
    let table_count = slides
        .iter()
        .filter(|s| !s.table_headers.is_empty() || !s.table_rows.is_empty())
        .count();
    let image_count = slides.iter().filter(|s| s.image_rel_idx.is_some()).count();

    Ok(PptxBuildReport {
        output_path: output_path.to_path_buf(),
        bytes_written: archive_bytes.len(),
        slide_count: slides.len(),
        input_slide_count: deck.slides.len(),
        overflow_splits,
        notes_count,
        table_count,
        image_count,
        layouts_used,
        theme_name: deck.theme.name.clone(),
    })
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("presentation.pptx");
    let tmp_path = parent.join(format!(".{fname}.{}.tmp", Uuid::new_v4().simple()));
    let mut file = File::create(&tmp_path)
        .map_err(|e| format!("failed to create temp file `{}`: {e}", tmp_path.display()))?;
    if let Err(e) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed writing `{}`: {e}", tmp_path.display()));
    }
    drop(file);

    if let Err(rename_err) = fs::rename(&tmp_path, path) {
        if path.exists() {
            let _ = fs::remove_file(path);
            if let Err(e2) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!(
                    "failed to replace `{}`: {e2} (initial: {rename_err})",
                    path.display()
                ));
            }
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "failed to move temp file to `{}`: {rename_err}",
                path.display()
            ));
        }
    }
    Ok(())
}

// ============================================================================
// OOXML Package & DrawingML Emission (16:9, 960x540 pt)
// ============================================================================

fn pt_to_emu(pt: f64) -> i64 {
    (pt * EMU_PER_PT).round() as i64
}

fn pt_to_hundredths(pt: f64) -> i64 {
    (pt * 100.0).round() as i64
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Strip illegal XML 1.0 C0 control chars except \t, \n, \r
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

fn strip_inline_markdown_markers(s: &str) -> String {
    s.replace("***", "")
        .replace("**", "")
        .replace("__", "")
        .replace('`', "")
}

fn parse_inline_runs(raw: &str, auto_bold_colon_label: bool) -> Vec<InlineRun> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    // If `auto_bold_colon_label` is set and text has no explicit `**` markers, bold a short
    // leading `"Label: rest"` prefix (Anthropic structured bullet best practice).
    if auto_bold_colon_label
        && !trimmed.contains("**")
        && !trimmed.contains('`')
        && let Some(colon_idx) = trimmed.find(": ")
    {
        let prefix = &trimmed[..=colon_idx];
        let prefix_chars = prefix.chars().count();
        if (2..=38).contains(&prefix_chars) && !prefix.contains("http") {
            let rest = &trimmed[colon_idx + 1..];
            return vec![
                InlineRun {
                    text: prefix.to_string(),
                    bold: true,
                    italic: false,
                    code: false,
                },
                InlineRun {
                    text: rest.to_string(),
                    bold: false,
                    italic: false,
                    code: false,
                },
            ];
        }
    }

    let mut runs: Vec<InlineRun> = Vec::new();
    let mut cur = String::new();
    let mut bold = false;
    let mut italic = false;
    let chars: Vec<char> = trimmed.chars().collect();
    let mut i = 0usize;

    let push_cur = |runs: &mut Vec<InlineRun>, cur: &mut String, b: bool, it: bool, code: bool| {
        if !cur.is_empty() {
            runs.push(InlineRun {
                text: std::mem::take(cur),
                bold: b,
                italic: it,
                code,
            });
        }
    };

    while i < chars.len() {
        if chars[i] == '`'
            && let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == '`')
            && rel_end > 0
        {
            push_cur(&mut runs, &mut cur, bold, italic, false);
            let code_str: String = chars[i + 1..i + 1 + rel_end].iter().collect();
            runs.push(InlineRun {
                text: code_str,
                bold,
                italic,
                code: true,
            });
            i += rel_end + 2;
            continue;
        }
        if i + 2 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' && chars[i + 2] == '*' {
            push_cur(&mut runs, &mut cur, bold, italic, false);
            bold = !bold;
            italic = !italic;
            i += 3;
            continue;
        }
        if i + 1 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' {
            push_cur(&mut runs, &mut cur, bold, italic, false);
            bold = !bold;
            i += 2;
            continue;
        }
        if chars[i] == '*' {
            let next_is_space = chars.get(i + 1).is_none_or(|c| c.is_whitespace());
            if italic || !next_is_space {
                push_cur(&mut runs, &mut cur, bold, italic, false);
                italic = !italic;
                i += 1;
                continue;
            }
        }
        cur.push(chars[i]);
        i += 1;
    }
    push_cur(&mut runs, &mut cur, bold, italic, false);

    if runs.is_empty() {
        vec![InlineRun {
            text: trimmed.to_string(),
            bold: false,
            italic: false,
            code: false,
        }]
    } else {
        runs
    }
}

fn render_a_runs(
    runs: &[InlineRun],
    font_face: &str,
    font_pt: f64,
    base_bold: bool,
    base_italic: bool,
    color_hex: &str,
) -> String {
    let sz = pt_to_hundredths(font_pt);
    let mut xml = String::new();
    for r in runs {
        if r.text.is_empty() {
            continue;
        }
        let b_attr = if base_bold || r.bold { " b=\"1\"" } else { "" };
        let i_attr = if base_italic || r.italic { " i=\"1\"" } else { "" };
        let face = if r.code { "Courier New" } else { font_face };
        let preserve = if r.text.starts_with(' ') || r.text.ends_with(' ') {
            " xml:space=\"preserve\""
        } else {
            ""
        };
        xml.push_str(&format!(
            "<a:r><a:rPr lang=\"vi-VN\" sz=\"{sz}\"{b_attr}{i_attr} dirty=\"0\"><a:solidFill><a:srgbClr val=\"{color_hex}\"/></a:solidFill><a:latin typeface=\"{face_esc}\"/><a:cs typeface=\"{face_esc}\"/></a:rPr><a:t{preserve}>{txt}</a:t></a:r>",
            face_esc = escape_xml(face),
            txt = escape_xml(&r.text),
        ));
    }
    if xml.is_empty() {
        xml.push_str(&format!(
            "<a:endParaRPr lang=\"vi-VN\" sz=\"{sz}\" dirty=\"0\"/>"
        ));
    }
    xml
}

#[allow(clippy::too_many_arguments)]
fn render_text_shape(
    shape_id: u32,
    name: &str,
    ph_xml: Option<&str>,
    x_pt: f64,
    y_pt: f64,
    w_pt: f64,
    h_pt: f64,
    anchor: &str,
    paragraphs_xml: &str,
) -> String {
    let tx_box_attr = if ph_xml.is_none() { " txBox=\"1\"" } else { "" };
    let nv_pr = match ph_xml {
        Some(ph) => format!("<p:nvPr>{ph}</p:nvPr>"),
        None => "<p:nvPr/>".to_string(),
    };
    format!(
        "<p:sp><p:nvSpPr><p:cNvPr id=\"{shape_id}\" name=\"{name_esc}\"/><p:cNvSpPr{tx_box_attr}><a:spLocks noGrp=\"1\"/></p:cNvSpPr>{nv_pr}</p:nvSpPr><p:spPr><a:xfrm><a:off x=\"{x}\" y=\"{y}\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom><a:noFill/></p:spPr><p:txBody><a:bodyPr wrap=\"square\" lIns=\"0\" tIns=\"0\" rIns=\"0\" bIns=\"0\" anchor=\"{anchor}\"/><a:lstStyle/>{paragraphs_xml}</p:txBody></p:sp>",
        name_esc = escape_xml(name),
        x = pt_to_emu(x_pt),
        y = pt_to_emu(y_pt),
        cx = pt_to_emu(w_pt),
        cy = pt_to_emu(h_pt),
    )
}

#[allow(clippy::too_many_arguments)]
fn render_card_shape(
    shape_id: u32,
    name: &str,
    preset: &str,
    x_pt: f64,
    y_pt: f64,
    w_pt: f64,
    h_pt: f64,
    fill_hex: &str,
    border_hex: Option<&str>,
    text_opt: Option<(&str, &str, f64, bool, &str)>,
) -> String {
    let av_lst = if preset == "roundRect" {
        "<a:avLst><a:gd name=\"adj\" fmla=\"val 4500\"/></a:avLst>"
    } else {
        "<a:avLst/>"
    };
    let ln_xml = match border_hex {
        Some(b_hex) => format!(
            "<a:ln w=\"12700\"><a:solidFill><a:srgbClr val=\"{b_hex}\"/></a:solidFill></a:ln>"
        ),
        None => "<a:ln><a:noFill/></a:ln>".to_string(),
    };
    let tx_body = if let Some((txt, font, sz_pt, bold, color)) = text_opt {
        let runs = vec![InlineRun {
            text: txt.to_string(),
            bold,
            italic: false,
            code: false,
        }];
        let r_xml = render_a_runs(&runs, font, sz_pt, bold, false, color);
        format!(
            "<p:txBody><a:bodyPr anchor=\"ctr\" lIns=\"0\" tIns=\"0\" rIns=\"0\" bIns=\"0\"/><a:lstStyle/><a:p><a:pPr algn=\"ctr\"><a:buNone/></a:pPr>{r_xml}</a:p></p:txBody>"
        )
    } else {
        "<p:txBody><a:bodyPr/><a:lstStyle/><a:p/></p:txBody>".to_string()
    };
    format!(
        "<p:sp><p:nvSpPr><p:cNvPr id=\"{shape_id}\" name=\"{name_esc}\"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"{x}\" y=\"{y}\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm><a:prstGeom prst=\"{preset}\">{av_lst}</a:prstGeom><a:solidFill><a:srgbClr val=\"{fill_hex}\"/></a:solidFill>{ln_xml}</p:spPr>{tx_body}</p:sp>",
        name_esc = escape_xml(name),
        x = pt_to_emu(x_pt),
        y = pt_to_emu(y_pt),
        cx = pt_to_emu(w_pt),
        cy = pt_to_emu(h_pt),
    )
}

fn render_bullet_paragraphs_xml(
    bullets: &[BulletItem],
    body: &[String],
    theme: &PptxTheme,
    font_pt: f64,
    text_color: &str,
    bullet_color: &str,
) -> String {
    let mut out = String::new();
    for b in bullets {
        let lvl = b.level.min(2);
        let mar_l = pt_to_emu(18.0 + (lvl as f64) * 20.0);
        let indent = -pt_to_emu(18.0);
        let bu_xml = if b.ordered {
            "<a:buAutoNum type=\"arabicPeriod\"/>".to_string()
        } else {
            let glyph = match lvl {
                0 => "•",
                1 => "–",
                _ => "▪",
            };
            format!(
                "<a:buClr><a:srgbClr val=\"{bullet_color}\"/></a:buClr><a:buFont typeface=\"Arial\"/><a:buChar char=\"{glyph}\"/>"
            )
        };
        let runs = parse_inline_runs(&b.text, true);
        let runs_xml = render_a_runs(&runs, &theme.body_font, font_pt, false, false, text_color);
        out.push_str(&format!(
            "<a:p><a:pPr lvl=\"{lvl}\" marL=\"{mar_l}\" indent=\"{indent}\" algn=\"l\"><a:lnSpc><a:spcPct val=\"120000\"/></a:lnSpc><a:spcAft><a:spcPts val=\"800\"/></a:spcAft>{bu_xml}</a:pPr>{runs_xml}</a:p>"
        ));
    }
    for p in body {
        let runs = parse_inline_runs(p, true);
        let runs_xml = render_a_runs(&runs, &theme.body_font, font_pt, false, false, text_color);
        out.push_str(&format!(
            "<a:p><a:pPr algn=\"l\"><a:lnSpc><a:spcPct val=\"125000\"/></a:lnSpc><a:spcAft><a:spcPts val=\"800\"/></a:spcAft><a:buNone/></a:pPr>{runs_xml}</a:p>"
        ));
    }
    if out.is_empty() {
        out.push_str("<a:p><a:endParaRPr lang=\"vi-VN\" sz=\"1400\"/></a:p>");
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn render_plain_paragraphs_xml(
    lines: &[String],
    font_face: &str,
    font_pt: f64,
    bold: bool,
    italic: bool,
    align: &str,
    color_hex: &str,
    space_after_hundredths: i64,
) -> String {
    let mut out = String::new();
    for line in lines {
        let runs = parse_inline_runs(line, false);
        let runs_xml = render_a_runs(&runs, font_face, font_pt, bold, italic, color_hex);
        out.push_str(&format!(
            "<a:p><a:pPr algn=\"{align}\"><a:lnSpc><a:spcPct val=\"118000\"/></a:lnSpc><a:spcAft><a:spcPts val=\"{space_after_hundredths}\"/></a:spcAft><a:buNone/></a:pPr>{runs_xml}</a:p>"
        ));
    }
    if out.is_empty() {
        out.push_str("<a:p/>");
    }
    out
}

fn compute_table_col_widths_pt(
    headers: &[String],
    rows: &[Vec<String>],
    col_count: usize,
    total_width_pt: f64,
) -> Vec<f64> {
    let mut weights = vec![6.0f64; col_count];
    for (c, h) in headers.iter().enumerate().take(col_count) {
        let len = strip_inline_markdown_markers(h).chars().count() as f64;
        weights[c] = weights[c].max(len.clamp(6.0, 40.0));
    }
    for row in rows {
        for (c, cell) in row.iter().enumerate().take(col_count) {
            let len = strip_inline_markdown_markers(cell).chars().count() as f64;
            weights[c] = weights[c].max((len * 0.85).clamp(6.0, 46.0));
        }
    }
    let sum_w: f64 = weights.iter().sum::<f64>().max(1.0);
    let min_col_pt = (total_width_pt / (col_count as f64) * 0.45).min(64.0);
    let mut widths: Vec<f64> = weights
        .iter()
        .map(|w| ((w / sum_w) * total_width_pt).max(min_col_pt))
        .collect();
    let cur_sum: f64 = widths.iter().sum::<f64>().max(1.0);
    for w in &mut widths {
        *w = *w * total_width_pt / cur_sum;
    }
    widths
}

fn estimate_table_row_height_pt(cells: &[String], col_widths: &[f64], font_pt: f64) -> f64 {
    let mut max_lines = 1usize;
    for (c, cell) in cells.iter().enumerate() {
        let cw = col_widths.get(c).copied().unwrap_or(120.0);
        let inner_w = (cw - 18.0).max(44.0);
        max_lines = max_lines.max(estimate_wrapped_lines(cell, font_pt, inner_w));
    }
    (max_lines as f64) * (font_pt * 1.32) + 16.0
}

fn is_numeric_like_cell(s: &str) -> bool {
    let plain = strip_inline_markdown_markers(s);
    let t = plain.trim();
    if t.is_empty() {
        return false;
    }
    let stripped = t
        .trim_start_matches(['+', '-', '−', '$', '€', '£', '¥', '₫', '~', '≈'])
        .trim_end_matches(['%', 'đ', 'Đ', 'x', 'X'])
        .trim_end_matches(" bps")
        .trim_end_matches(" VNĐ")
        .trim_end_matches(" USD")
        .trim();
    !stripped.is_empty()
        && stripped.chars().any(|c| c.is_ascii_digit())
        && stripped
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | ' ' | '/' | '–' | '-'))
}

#[allow(clippy::too_many_arguments)]
fn render_table_graphic_frame(
    shape_id: u32,
    x_pt: f64,
    y_pt: f64,
    w_pt: f64,
    headers: &[String],
    rows: &[Vec<String>],
    theme: &PptxTheme,
    font_pt: f64,
) -> (String, f64) {
    let col_count = headers
        .len()
        .max(rows.iter().map(Vec::len).max().unwrap_or(1))
        .max(1);
    let col_widths = compute_table_col_widths_pt(headers, rows, col_count, w_pt);

    // Determine numeric columns (where >=60% of non-empty data cells are numeric)
    let mut numeric_col = vec![false; col_count];
    for (c, is_num) in numeric_col.iter_mut().enumerate().take(col_count) {
        let mut non_empty = 0usize;
        let mut num_hits = 0usize;
        for r in rows {
            if let Some(val) = r.get(c)
                && !val.trim().is_empty()
            {
                non_empty += 1;
                if is_numeric_like_cell(val) {
                    num_hits += 1;
                }
            }
        }
        if non_empty > 0 && num_hits * 5 >= non_empty * 3 {
            *is_num = true;
        }
    }

    let mut grid_xml = String::from("<a:tblGrid>");
    let mut total_emu = 0i64;
    let target_w_emu = pt_to_emu(w_pt);
    for (i, &cw) in col_widths.iter().enumerate() {
        let col_emu = if i + 1 == col_count {
            (target_w_emu - total_emu).max(127_000)
        } else {
            let e = pt_to_emu(cw);
            total_emu += e;
            e
        };
        grid_xml.push_str(&format!("<a:gridCol w=\"{col_emu}\"/>"));
    }
    grid_xml.push_str("</a:tblGrid>");

    let border_ln = format!(
        "<a:ln w=\"9525\"><a:solidFill><a:srgbClr val=\"{}\"/></a:solidFill></a:ln>",
        theme.card_border
    );
    let cell_borders = format!(
        "<a:lnL w=\"9525\"><a:solidFill><a:srgbClr val=\"{b}\"/></a:solidFill></a:lnL><a:lnR w=\"9525\"><a:solidFill><a:srgbClr val=\"{b}\"/></a:solidFill></a:lnR><a:lnT w=\"9525\"><a:solidFill><a:srgbClr val=\"{b}\"/></a:solidFill></a:lnT><a:lnB w=\"9525\"><a:solidFill><a:srgbClr val=\"{b}\"/></a:solidFill></a:lnB>",
        b = theme.card_border,
    );
    let _ = border_ln;

    let mut rows_xml = String::new();
    let mut total_h_pt = 0.0;

    if !headers.is_empty() {
        let h_pt = estimate_table_row_height_pt(headers, &col_widths, font_pt).max(32.0);
        total_h_pt += h_pt;
        rows_xml.push_str(&format!("<a:tr h=\"{}\">", pt_to_emu(h_pt)));
        for (c, &is_num) in numeric_col.iter().enumerate().take(col_count) {
            let txt = headers.get(c).map(String::as_str).unwrap_or("");
            let align = if is_num { "r" } else { "l" };
            let runs = parse_inline_runs(txt, false);
            let runs_xml =
                render_a_runs(&runs, &theme.body_font, font_pt, true, false, &theme.on_primary);
            rows_xml.push_str(&format!(
                "<a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:pPr algn=\"{align}\"><a:buNone/></a:pPr>{runs_xml}</a:p></a:txBody><a:tcPr marL=\"114300\" marR=\"114300\" marT=\"76200\" marB=\"76200\" anchor=\"ctr\">{cell_borders}<a:solidFill><a:srgbClr val=\"{fill}\"/></a:solidFill></a:tcPr></a:tc>",
                fill = theme.primary,
            ));
        }
        rows_xml.push_str("</a:tr>");
    }

    for (r_idx, row) in rows.iter().enumerate() {
        let h_pt = estimate_table_row_height_pt(row, &col_widths, font_pt).max(28.0);
        total_h_pt += h_pt;
        let row_fill = if r_idx % 2 == 0 {
            theme.background.as_str()
        } else {
            theme.secondary.as_str()
        };
        rows_xml.push_str(&format!("<a:tr h=\"{}\">", pt_to_emu(h_pt)));
        for (c, &is_num) in numeric_col.iter().enumerate().take(col_count) {
            let txt = row.get(c).map(String::as_str).unwrap_or("");
            let align = if is_num || is_numeric_like_cell(txt) {
                "r"
            } else {
                "l"
            };
            let runs = parse_inline_runs(txt, false);
            let runs_xml =
                render_a_runs(&runs, &theme.body_font, font_pt, false, false, &theme.text);
            rows_xml.push_str(&format!(
                "<a:tc><a:txBody><a:bodyPr/><a:lstStyle/><a:p><a:pPr algn=\"{align}\"><a:buNone/></a:pPr>{runs_xml}</a:p></a:txBody><a:tcPr marL=\"114300\" marR=\"114300\" marT=\"63500\" marB=\"63500\" anchor=\"ctr\">{cell_borders}<a:solidFill><a:srgbClr val=\"{row_fill}\"/></a:solidFill></a:tcPr></a:tc>"
            ));
        }
        rows_xml.push_str("</a:tr>");
    }

    let xml = format!(
        "<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id=\"{shape_id}\" name=\"Table {shape_id}\"/><p:cNvGraphicFramePr><a:graphicFrameLocks noGrp=\"1\"/></p:cNvGraphicFramePr><p:nvPr/></p:nvGraphicFramePr><p:xfrm><a:off x=\"{x}\" y=\"{y}\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></p:xfrm><a:graphic><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/table\"><a:tbl><a:tblPr firstRow=\"1\" bandRow=\"1\"/>{grid_xml}{rows_xml}</a:tbl></a:graphicData></a:graphic></p:graphicFrame>",
        x = pt_to_emu(x_pt),
        y = pt_to_emu(y_pt),
        cx = target_w_emu,
        cy = pt_to_emu(total_h_pt.max(32.0)),
    );
    (xml, total_h_pt)
}

#[allow(clippy::too_many_arguments)]
fn render_picture_xml(
    shape_id: u32,
    rel_id: &str,
    descr: &str,
    frame_x: f64,
    frame_y: f64,
    frame_w: f64,
    frame_h: f64,
    px_w: u32,
    px_h: u32,
) -> String {
    let aspect = (px_w.max(1) as f64) / (px_h.max(1) as f64);
    let frame_aspect = frame_w / frame_h.max(1.0);
    let (draw_w, draw_h) = if aspect >= frame_aspect {
        (frame_w, (frame_w / aspect).min(frame_h))
    } else {
        ((frame_h * aspect).min(frame_w), frame_h)
    };
    let draw_x = frame_x + (frame_w - draw_w) * 0.5;
    let draw_y = frame_y + (frame_h - draw_h) * 0.5;

    format!(
        "<p:pic><p:nvPicPr><p:cNvPr id=\"{shape_id}\" name=\"Picture {shape_id}\" descr=\"{descr_esc}\"/><p:cNvPicPr><a:picLocks noChangeAspect=\"1\"/></p:cNvPicPr><p:nvPr/></p:nvPicPr><p:blipFill rotWithShape=\"1\"><a:blip r:embed=\"{rel_id}\"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x=\"{x}\" y=\"{y}\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr></p:pic>",
        descr_esc = escape_xml(descr),
        x = pt_to_emu(draw_x),
        y = pt_to_emu(draw_y),
        cx = pt_to_emu(draw_w),
        cy = pt_to_emu(draw_h),
    )
}

fn render_slide_xml(
    slide_idx: usize,
    total_slides: usize,
    slide: &FinalizedSlide,
    deck: &DeckOutline,
    media: &[EmbeddedImage],
    image_r_id: Option<&str>,
) -> String {
    let theme = &deck.theme;
    let is_dark = matches!(slide.layout, SlideLayoutKind::Title | SlideLayoutKind::Section);
    let bg_hex = if is_dark {
        &theme.primary
    } else {
        &theme.background
    };

    let mut shapes = String::new();
    let mut next_id = 2u32;
    let mut alloc_id = || {
        let id = next_id;
        next_id += 1;
        id
    };

    match slide.layout {
        SlideLayoutKind::Title => {
            if let Some(ref kicker) = slide.kicker {
                shapes.push_str(&render_card_shape(
                    alloc_id(),
                    "Motif Dot",
                    "ellipse",
                    64.0,
                    112.0,
                    14.0,
                    14.0,
                    &theme.accent,
                    None,
                    None,
                ));
                let p_xml = render_plain_paragraphs_xml(
                    std::slice::from_ref(kicker),
                    &theme.body_font,
                    13.0,
                    true,
                    false,
                    "l",
                    &theme.on_primary_muted,
                    0,
                );
                shapes.push_str(&render_text_shape(
                    alloc_id(),
                    "Kicker",
                    None,
                    90.0,
                    104.0,
                    794.0,
                    30.0,
                    "ctr",
                    &p_xml,
                ));
            } else {
                shapes.push_str(&render_card_shape(
                    alloc_id(),
                    "Motif Badge",
                    "ellipse",
                    64.0,
                    96.0,
                    46.0,
                    46.0,
                    &theme.accent,
                    None,
                    Some(("01", &theme.body_font, 15.0, true, &theme.on_primary)),
                ));
            }

            let title_pt = [44.0, 40.0, 36.0, 32.0, 28.0]
                .into_iter()
                .find(|&pt| {
                    (estimate_wrapped_lines(&slide.title, pt, 832.0) as f64) * (pt * 1.26) <= 144.0
                })
                .unwrap_or(28.0);
            let title_p = render_plain_paragraphs_xml(
                std::slice::from_ref(&slide.title),
                &theme.heading_font,
                title_pt,
                true,
                false,
                "l",
                &theme.on_primary,
                0,
            );
            shapes.push_str(&render_text_shape(
                alloc_id(),
                "Title 1",
                Some("<p:ph type=\"ctrTitle\"/>"),
                64.0,
                168.0,
                832.0,
                148.0,
                "b",
                &title_p,
            ));

            if let Some(ref sub) = slide.subtitle {
                let sub_p = render_plain_paragraphs_xml(
                    std::slice::from_ref(sub),
                    &theme.body_font,
                    20.0,
                    false,
                    false,
                    "l",
                    &theme.on_primary_muted,
                    0,
                );
                shapes.push_str(&render_text_shape(
                    alloc_id(),
                    "Subtitle 2",
                    Some("<p:ph type=\"subTitle\" idx=\"1\"/>"),
                    64.0,
                    332.0,
                    792.0,
                    96.0,
                    "t",
                    &sub_p,
                ));
            }

            if let Some(ref author) = deck.author {
                let auth_p = render_plain_paragraphs_xml(
                    std::slice::from_ref(author),
                    &theme.body_font,
                    13.0,
                    false,
                    false,
                    "l",
                    &theme.on_primary_muted,
                    0,
                );
                shapes.push_str(&render_text_shape(
                    alloc_id(),
                    "Author Metadata",
                    None,
                    64.0,
                    456.0,
                    792.0,
                    28.0,
                    "ctr",
                    &auth_p,
                ));
            }
        }
        SlideLayoutKind::Section => {
            let sec_num = format!("{:02}", slide_idx + 1);
            shapes.push_str(&render_card_shape(
                alloc_id(),
                "Section Badge",
                "ellipse",
                64.0,
                138.0,
                64.0,
                64.0,
                &theme.accent,
                None,
                Some((&sec_num, &theme.body_font, 22.0, true, &theme.on_primary)),
            ));

            let title_pt = [40.0, 36.0, 32.0, 28.0, 24.0]
                .into_iter()
                .find(|&pt| {
                    (estimate_wrapped_lines(&slide.title, pt, 832.0) as f64) * (pt * 1.26) <= 104.0
                })
                .unwrap_or(24.0);
            let title_p = render_plain_paragraphs_xml(
                std::slice::from_ref(&slide.title),
                &theme.heading_font,
                title_pt,
                true,
                false,
                "l",
                &theme.on_primary,
                0,
            );
            shapes.push_str(&render_text_shape(
                alloc_id(),
                "Title 1",
                Some("<p:ph type=\"title\"/>"),
                64.0,
                224.0,
                832.0,
                108.0,
                "ctr",
                &title_p,
            ));

            if let Some(ref sub) = slide.subtitle {
                let sub_p = render_plain_paragraphs_xml(
                    std::slice::from_ref(sub),
                    &theme.body_font,
                    18.0,
                    false,
                    false,
                    "l",
                    &theme.on_primary_muted,
                    0,
                );
                shapes.push_str(&render_text_shape(
                    alloc_id(),
                    "Section Summary",
                    None,
                    64.0,
                    348.0,
                    780.0,
                    88.0,
                    "t",
                    &sub_p,
                ));
            }
        }
        _ => {
            // Consistent content-slide header (zero drift across slides of the same frame!)
            let badge_num = format!("{:02}", slide_idx + 1);
            shapes.push_str(&render_card_shape(
                alloc_id(),
                "Slide Motif Badge",
                "ellipse",
                44.0,
                39.0,
                34.0,
                34.0,
                &theme.primary,
                None,
                Some((&badge_num, &theme.body_font, 13.0, true, &theme.on_primary)),
            ));

            let title_pt = [32.0, 30.0, 28.0, 26.0, 24.0]
                .into_iter()
                .find(|&pt| estimate_wrapped_lines(&slide.title, pt, 826.0) <= 1)
                .or_else(|| {
                    [22.0, 20.0, 18.0].into_iter().find(|&pt| {
                        (estimate_wrapped_lines(&slide.title, pt, 826.0) as f64) * (pt * 1.26)
                            <= 66.0
                    })
                })
                .unwrap_or(18.0);
            let title_p = render_plain_paragraphs_xml(
                std::slice::from_ref(&slide.title),
                &theme.heading_font,
                title_pt,
                true,
                false,
                "l",
                &theme.text,
                0,
            );
            shapes.push_str(&render_text_shape(
                alloc_id(),
                "Title 1",
                Some("<p:ph type=\"title\"/>"),
                90.0,
                22.0,
                826.0,
                68.0,
                "ctr",
                &title_p,
            ));

            match slide.layout {
                SlideLayoutKind::TitleAndContent => {
                    if let Some(ref callout) = slide.callout_body {
                        let est_left_h = estimate_bullets_height_pt(
                            &slide.bullets,
                            &slide.body,
                            slide.body_font_pt,
                            536.0,
                            8.0,
                        ) + 48.0;
                        let est_right_h =
                            (estimate_wrapped_lines(callout, 15.0, 224.0) as f64) * 20.0 + 96.0;
                        let card_h = est_left_h.max(est_right_h).clamp(256.0, 370.0);
                        let card_y = 108.0 + ((370.0 - card_h) * 0.30).round();

                        shapes.push_str(&render_card_shape(
                            alloc_id(),
                            "Content Card",
                            "roundRect",
                            44.0,
                            card_y,
                            584.0,
                            card_h,
                            &theme.secondary,
                            Some(&theme.card_border),
                            None,
                        ));
                        let b_xml = render_bullet_paragraphs_xml(
                            &slide.bullets,
                            &slide.body,
                            theme,
                            slide.body_font_pt,
                            &theme.text,
                            &theme.accent,
                        );
                        shapes.push_str(&render_text_shape(
                            alloc_id(),
                            "Content Body",
                            None,
                            68.0,
                            card_y + 20.0,
                            536.0,
                            card_h - 40.0,
                            "ctr",
                            &b_xml,
                        ));

                        // Side takeaway card (24pt gap)
                        shapes.push_str(&render_card_shape(
                            alloc_id(),
                            "Takeaway Card",
                            "roundRect",
                            652.0,
                            card_y,
                            264.0,
                            card_h,
                            &theme.primary,
                            None,
                            None,
                        ));
                        let c_hdr = slide
                            .callout_title
                            .clone()
                            .unwrap_or_else(|| "Điểm nhấn".to_string());
                        let hdr_p = render_plain_paragraphs_xml(
                            std::slice::from_ref(&c_hdr),
                            &theme.heading_font,
                            20.0,
                            true,
                            false,
                            "l",
                            &theme.on_primary,
                            400,
                        );
                        shapes.push_str(&render_text_shape(
                            alloc_id(),
                            "Takeaway Heading",
                            None,
                            672.0,
                            card_y + 24.0,
                            224.0,
                            36.0,
                            "t",
                            &hdr_p,
                        ));
                        let c_body_p = render_plain_paragraphs_xml(
                            std::slice::from_ref(callout),
                            &theme.body_font,
                            15.0,
                            false,
                            false,
                            "l",
                            &theme.on_primary_muted,
                            0,
                        );
                        shapes.push_str(&render_text_shape(
                            alloc_id(),
                            "Takeaway Body",
                            None,
                            672.0,
                            card_y + 70.0,
                            224.0,
                            card_h - 94.0,
                            "ctr",
                            &c_body_p,
                        ));
                    } else {
                        shapes.push_str(&render_card_shape(
                            alloc_id(),
                            "Content Card",
                            "roundRect",
                            44.0,
                            108.0,
                            872.0,
                            370.0,
                            &theme.secondary,
                            Some(&theme.card_border),
                            None,
                        ));
                        let b_xml = render_bullet_paragraphs_xml(
                            &slide.bullets,
                            &slide.body,
                            theme,
                            slide.body_font_pt,
                            &theme.text,
                            &theme.accent,
                        );
                        shapes.push_str(&render_text_shape(
                            alloc_id(),
                            "Content Body",
                            None,
                            68.0,
                            128.0,
                            824.0,
                            330.0,
                            "t",
                            &b_xml,
                        ));
                    }
                }
                SlideLayoutKind::TwoColumn => {
                    // Left column card
                    shapes.push_str(&render_card_shape(
                        alloc_id(),
                        "Left Column Card",
                        "roundRect",
                        44.0,
                        108.0,
                        424.0,
                        370.0,
                        &theme.secondary,
                        Some(&theme.card_border),
                        None,
                    ));
                    let mut left_body_y = 128.0;
                    let mut left_body_h = 330.0;
                    if let Some(ref lt) = slide.left_title {
                        let lp = render_plain_paragraphs_xml(
                            std::slice::from_ref(lt),
                            &theme.heading_font,
                            20.0,
                            true,
                            false,
                            "l",
                            &theme.primary,
                            0,
                        );
                        shapes.push_str(&render_text_shape(
                            alloc_id(),
                            "Left Column Header",
                            None,
                            64.0,
                            124.0,
                            384.0,
                            32.0,
                            "ctr",
                            &lp,
                        ));
                        left_body_y = 164.0;
                        left_body_h = 294.0;
                    }
                    let lb_xml = render_bullet_paragraphs_xml(
                        &slide.left_bullets,
                        &[],
                        theme,
                        slide.body_font_pt,
                        &theme.text,
                        &theme.primary,
                    );
                    shapes.push_str(&render_text_shape(
                        alloc_id(),
                        "Left Column Body",
                        None,
                        64.0,
                        left_body_y,
                        384.0,
                        left_body_h,
                        "t",
                        &lb_xml,
                    ));

                    // Right column card (24pt gap: 44 + 424 + 24 = 492)
                    shapes.push_str(&render_card_shape(
                        alloc_id(),
                        "Right Column Card",
                        "roundRect",
                        492.0,
                        108.0,
                        424.0,
                        370.0,
                        &theme.secondary,
                        Some(&theme.card_border),
                        None,
                    ));
                    let mut right_body_y = 128.0;
                    let mut right_body_h = 330.0;
                    if let Some(ref rt) = slide.right_title {
                        let rp = render_plain_paragraphs_xml(
                            std::slice::from_ref(rt),
                            &theme.heading_font,
                            20.0,
                            true,
                            false,
                            "l",
                            &theme.accent,
                            0,
                        );
                        shapes.push_str(&render_text_shape(
                            alloc_id(),
                            "Right Column Header",
                            None,
                            512.0,
                            124.0,
                            384.0,
                            32.0,
                            "ctr",
                            &rp,
                        ));
                        right_body_y = 164.0;
                        right_body_h = 294.0;
                    }
                    let rb_xml = render_bullet_paragraphs_xml(
                        &slide.right_bullets,
                        &[],
                        theme,
                        slide.body_font_pt,
                        &theme.text,
                        &theme.accent,
                    );
                    shapes.push_str(&render_text_shape(
                        alloc_id(),
                        "Right Column Body",
                        None,
                        512.0,
                        right_body_y,
                        384.0,
                        right_body_h,
                        "t",
                        &rb_xml,
                    ));
                }
                SlideLayoutKind::Table => {
                    let (tbl_xml, tbl_h) = render_table_graphic_frame(
                        alloc_id(),
                        44.0,
                        108.0,
                        872.0,
                        &slide.table_headers,
                        &slide.table_rows,
                        theme,
                        slide.body_font_pt,
                    );
                    shapes.push_str(&tbl_xml);

                    if let Some(ref cap) = slide.caption {
                        let cap_y = (108.0 + tbl_h + 12.0).min(454.0);
                        let cap_p = render_plain_paragraphs_xml(
                            std::slice::from_ref(cap),
                            &theme.body_font,
                            11.5,
                            false,
                            true,
                            "l",
                            &theme.muted,
                            0,
                        );
                        shapes.push_str(&render_text_shape(
                            alloc_id(),
                            "Table Caption",
                            None,
                            44.0,
                            cap_y,
                            872.0,
                            28.0,
                            "t",
                            &cap_p,
                        ));
                    }
                }
                SlideLayoutKind::BigNumberOrQuote => {
                    if let Some(ref big_num) = slide.big_number {
                        let has_support = !slide.bullets.is_empty() || !slide.body.is_empty();
                        let hero_w = if has_support { 384.0 } else { 872.0 };
                        shapes.push_str(&render_card_shape(
                            alloc_id(),
                            "Stat Hero Card",
                            "roundRect",
                            44.0,
                            108.0,
                            hero_w,
                            370.0,
                            &theme.primary,
                            None,
                            None,
                        ));

                        let num_chars = big_num.chars().count();
                        let num_pt = if num_chars > 12 {
                            44.0
                        } else if num_chars > 8 {
                            54.0
                        } else {
                            64.0
                        };
                        let num_p = render_plain_paragraphs_xml(
                            std::slice::from_ref(big_num),
                            &theme.heading_font,
                            num_pt,
                            true,
                            false,
                            if has_support { "l" } else { "ctr" },
                            &theme.on_primary,
                            0,
                        );
                        shapes.push_str(&render_text_shape(
                            alloc_id(),
                            "Big Number",
                            None,
                            68.0,
                            154.0,
                            hero_w - 48.0,
                            106.0,
                            "b",
                            &num_p,
                        ));

                        if let Some(ref lbl) = slide.stat_label {
                            let lbl_p = render_plain_paragraphs_xml(
                                std::slice::from_ref(lbl),
                                &theme.body_font,
                                20.0,
                                true,
                                false,
                                if has_support { "l" } else { "ctr" },
                                &theme.on_primary_muted,
                                0,
                            );
                            shapes.push_str(&render_text_shape(
                                alloc_id(),
                                "Stat Label",
                                None,
                                68.0,
                                274.0,
                                hero_w - 48.0,
                                86.0,
                                "t",
                                &lbl_p,
                            ));
                        }

                        if let Some(ref cap) = slide.caption {
                            let cap_p = render_plain_paragraphs_xml(
                                std::slice::from_ref(cap),
                                &theme.body_font,
                                12.0,
                                false,
                                false,
                                if has_support { "l" } else { "ctr" },
                                &theme.on_primary_muted,
                                0,
                            );
                            shapes.push_str(&render_text_shape(
                                alloc_id(),
                                "Stat Source",
                                None,
                                68.0,
                                416.0,
                                hero_w - 48.0,
                                44.0,
                                "t",
                                &cap_p,
                            ));
                        }

                        if has_support {
                            shapes.push_str(&render_card_shape(
                                alloc_id(),
                                "Stat Context Card",
                                "roundRect",
                                452.0,
                                108.0,
                                464.0,
                                370.0,
                                &theme.secondary,
                                Some(&theme.card_border),
                                None,
                            ));
                            let b_xml = render_bullet_paragraphs_xml(
                                &slide.bullets,
                                &slide.body,
                                theme,
                                slide.body_font_pt,
                                &theme.text,
                                &theme.accent,
                            );
                            shapes.push_str(&render_text_shape(
                                alloc_id(),
                                "Stat Context Body",
                                None,
                                476.0,
                                132.0,
                                416.0,
                                322.0,
                                "t",
                                &b_xml,
                            ));
                        }
                    } else {
                        // Quote / Callout layout
                        shapes.push_str(&render_card_shape(
                            alloc_id(),
                            "Quote Card",
                            "roundRect",
                            44.0,
                            112.0,
                            872.0,
                            364.0,
                            &theme.secondary,
                            Some(&theme.card_border),
                            None,
                        ));
                        shapes.push_str(&render_card_shape(
                            alloc_id(),
                            "Quote Motif Badge",
                            "ellipse",
                            72.0,
                            138.0,
                            44.0,
                            44.0,
                            &theme.accent,
                            None,
                            Some(("\"", &theme.heading_font, 24.0, true, &theme.on_primary)),
                        ));
                        let q_txt = slide.quote.as_deref().unwrap_or("");
                        let q_lines: Vec<String> = q_txt
                            .lines()
                            .map(str::trim)
                            .filter(|l| !l.is_empty())
                            .map(str::to_string)
                            .collect();
                        let q_spc_after = if q_lines.len() >= 5 { 220 } else { 400 };
                        let q_p = render_plain_paragraphs_xml(
                            &q_lines,
                            &theme.heading_font,
                            slide.body_font_pt,
                            false,
                            true,
                            "l",
                            &theme.text,
                            q_spc_after,
                        );
                        shapes.push_str(&render_text_shape(
                            alloc_id(),
                            "Quote Body",
                            None,
                            136.0,
                            142.0,
                            748.0,
                            234.0,
                            "ctr",
                            &q_p,
                        ));

                        if let Some(ref attr) = slide.attribution {
                            let formatted_attr = if attr.starts_with('—') || attr.starts_with('-')
                            {
                                attr.clone()
                            } else {
                                format!("— {attr}")
                            };
                            let attr_p = render_plain_paragraphs_xml(
                                &[formatted_attr],
                                &theme.body_font,
                                15.0,
                                true,
                                false,
                                "l",
                                &theme.primary,
                                0,
                            );
                            shapes.push_str(&render_text_shape(
                                alloc_id(),
                                "Quote Attribution",
                                None,
                                136.0,
                                396.0,
                                748.0,
                                48.0,
                                "t",
                                &attr_p,
                            ));
                        }
                    }
                }
                SlideLayoutKind::ImageWithCaption => {
                    let has_commentary = !slide.bullets.is_empty() || !slide.body.is_empty();
                    let (img_x, img_y, img_w, img_h) = if has_commentary {
                        shapes.push_str(&render_card_shape(
                            alloc_id(),
                            "Commentary Card",
                            "roundRect",
                            44.0,
                            108.0,
                            372.0,
                            322.0,
                            &theme.secondary,
                            Some(&theme.card_border),
                            None,
                        ));
                        let b_xml = render_bullet_paragraphs_xml(
                            &slide.bullets,
                            &slide.body,
                            theme,
                            slide.body_font_pt,
                            &theme.text,
                            &theme.accent,
                        );
                        shapes.push_str(&render_text_shape(
                            alloc_id(),
                            "Commentary Body",
                            None,
                            64.0,
                            126.0,
                            332.0,
                            286.0,
                            "ctr",
                            &b_xml,
                        ));
                        (440.0, 108.0, 476.0, 322.0)
                    } else {
                        (44.0, 108.0, 872.0, 322.0)
                    };

                    if let (Some(m_idx), Some(rid)) = (slide.image_rel_idx, image_r_id)
                        && let Some(img) = media.get(m_idx)
                    {
                        let descr = slide.caption.as_deref().unwrap_or(&img.filename);
                        shapes.push_str(&render_picture_xml(
                            alloc_id(),
                            rid,
                            descr,
                            img_x,
                            img_y,
                            img_w,
                            img_h,
                            img.px_width,
                            img.px_height,
                        ));
                    }

                    if let Some(ref cap) = slide.caption {
                        let cap_p = render_plain_paragraphs_xml(
                            std::slice::from_ref(cap),
                            &theme.body_font,
                            MIN_CAPTION_FONT_PT.max(11.5),
                            false,
                            true,
                            if has_commentary { "l" } else { "ctr" },
                            &theme.muted,
                            0,
                        );
                        shapes.push_str(&render_text_shape(
                            alloc_id(),
                            "Image Caption",
                            None,
                            img_x,
                            438.0,
                            img_w,
                            40.0,
                            "t",
                            &cap_p,
                        ));
                    }
                }
                SlideLayoutKind::Title | SlideLayoutKind::Section => {}
            }

            // Clean muted footer + slide counter on content slides
            let ftr_label = match deck.footer.as_deref() {
                Some(f) if !f.trim().is_empty() => {
                    format!("{f}   |   {} / {total_slides}", slide_idx + 1)
                }
                _ => format!("{} / {total_slides}", slide_idx + 1),
            };
            let ftr_p = render_plain_paragraphs_xml(
                &[ftr_label],
                &theme.body_font,
                10.5,
                false,
                false,
                "r",
                &theme.muted,
                0,
            );
            shapes.push_str(&render_text_shape(
                alloc_id(),
                "Footer Label",
                None,
                44.0,
                502.0,
                872.0,
                20.0,
                "ctr",
                &ftr_p,
            ));
        }
    }

    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <p:sld xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\">\
         <p:cSld><p:bg><p:bgPr><a:solidFill><a:srgbClr val=\"{bg_hex}\"/></a:solidFill><a:effectLst/></p:bgPr></p:bg>\
         <p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>\
         <p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr>\
         {shapes}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"
    )
}

fn render_notes_slide_xml(notes_text: &str, slide_num_1based: usize) -> String {
    let mut paras = String::new();
    for line in notes_text.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            paras.push_str("<a:p><a:endParaRPr lang=\"vi-VN\" sz=\"1200\"/></a:p>");
        } else {
            paras.push_str(&format!(
                "<a:p><a:r><a:rPr lang=\"vi-VN\" sz=\"1200\" dirty=\"0\"/><a:t>{}</a:t></a:r></a:p>",
                escape_xml(trimmed),
            ));
        }
    }
    if paras.is_empty() {
        paras.push_str("<a:p/>");
    }

    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <p:notes xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\">\
         <p:cSld><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>\
         <p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr>\
         <p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"Slide Image Placeholder 1\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"sldImg\"/></p:nvPr></p:nvSpPr><p:spPr/></p:sp>\
         <p:sp><p:nvSpPr><p:cNvPr id=\"3\" name=\"Notes Placeholder 2\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"body\" idx=\"1\"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/>{paras}</p:txBody></p:sp>\
         <p:sp><p:nvSpPr><p:cNvPr id=\"4\" name=\"Slide Number Placeholder 3\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"sldNum\" sz=\"quarter\" idx=\"5\"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang=\"vi-VN\" sz=\"1000\"/><a:t>{slide_num_1based}</a:t></a:r></a:p></p:txBody></p:sp>\
         </p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:notes>"
    )
}

fn render_theme_xml(theme: &PptxTheme) -> String {
    let name = escape_xml(&theme.name);
    let major = escape_xml(&theme.heading_font);
    let minor = escape_xml(&theme.body_font);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <a:theme xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" name=\"{name}\">\
         <a:themeElements>\
         <a:clrScheme name=\"{name}\">\
         <a:dk1><a:srgbClr val=\"{txt}\"/></a:dk1>\
         <a:lt1><a:srgbClr val=\"{bg}\"/></a:lt1>\
         <a:dk2><a:srgbClr val=\"{pri}\"/></a:dk2>\
         <a:lt2><a:srgbClr val=\"{sec}\"/></a:lt2>\
         <a:accent1><a:srgbClr val=\"{pri}\"/></a:accent1>\
         <a:accent2><a:srgbClr val=\"{acc}\"/></a:accent2>\
         <a:accent3><a:srgbClr val=\"{mut_c}\"/></a:accent3>\
         <a:accent4><a:srgbClr val=\"{bdr}\"/></a:accent4>\
         <a:accent5><a:srgbClr val=\"{pri}\"/></a:accent5>\
         <a:accent6><a:srgbClr val=\"{acc}\"/></a:accent6>\
         <a:hlink><a:srgbClr val=\"{acc}\"/></a:hlink>\
         <a:folHlink><a:srgbClr val=\"{mut_c}\"/></a:folHlink>\
         </a:clrScheme>\
         <a:fontScheme name=\"{name}\">\
         <a:majorFont><a:latin typeface=\"{major}\"/><a:ea typeface=\"\"/><a:cs typeface=\"{major}\"/></a:majorFont>\
         <a:minorFont><a:latin typeface=\"{minor}\"/><a:ea typeface=\"\"/><a:cs typeface=\"{minor}\"/></a:minorFont>\
         </a:fontScheme>\
         <a:fmtScheme name=\"{name}\">\
         <a:fillStyleLst>\
         <a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill>\
         <a:gradFill rotWithShape=\"1\"><a:gsLst><a:gs pos=\"0\"><a:schemeClr val=\"phClr\"><a:lumMod val=\"110000\"/></a:schemeClr></a:gs><a:gs pos=\"100000\"><a:schemeClr val=\"phClr\"><a:lumMod val=\"92000\"/></a:schemeClr></a:gs></a:gsLst><a:lin ang=\"5400000\" scaled=\"0\"/></a:gradFill>\
         <a:gradFill rotWithShape=\"1\"><a:gsLst><a:gs pos=\"0\"><a:schemeClr val=\"phClr\"><a:lumMod val=\"105000\"/></a:schemeClr></a:gs><a:gs pos=\"100000\"><a:schemeClr val=\"phClr\"><a:lumMod val=\"80000\"/></a:schemeClr></a:gs></a:gsLst><a:lin ang=\"5400000\" scaled=\"0\"/></a:gradFill>\
         </a:fillStyleLst>\
         <a:lnStyleLst>\
         <a:ln w=\"9525\"><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill></a:ln>\
         <a:ln w=\"12700\"><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill></a:ln>\
         <a:ln w=\"19050\"><a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill></a:ln>\
         </a:lnStyleLst>\
         <a:effectStyleLst>\
         <a:effectStyle><a:effectLst/></a:effectStyle>\
         <a:effectStyle><a:effectLst/></a:effectStyle>\
         <a:effectStyle><a:effectLst><a:outerShdw blurRad=\"76200\" dist=\"38100\" dir=\"5400000\" algn=\"t\" rotWithShape=\"0\"><a:srgbClr val=\"000000\"><a:alpha val=\"30000\"/></a:srgbClr></a:outerShdw></a:effectLst></a:effectStyle>\
         </a:effectStyleLst>\
         <a:bgFillStyleLst>\
         <a:solidFill><a:schemeClr val=\"phClr\"/></a:solidFill>\
         <a:solidFill><a:schemeClr val=\"phClr\"><a:tint val=\"95000\"/></a:schemeClr></a:solidFill>\
         <a:gradFill rotWithShape=\"1\"><a:gsLst><a:gs pos=\"0\"><a:schemeClr val=\"phClr\"><a:lumMod val=\"102000\"/></a:schemeClr></a:gs><a:gs pos=\"100000\"><a:schemeClr val=\"phClr\"><a:lumMod val=\"85000\"/></a:schemeClr></a:gs></a:gsLst><a:lin ang=\"5400000\" scaled=\"0\"/></a:gradFill>\
         </a:bgFillStyleLst>\
         </a:fmtScheme>\
         </a:themeElements><a:objectDefaults/><a:extraClrSchemeLst/></a:theme>",
        txt = theme.text,
        bg = theme.background,
        pri = theme.primary,
        sec = theme.secondary,
        acc = theme.accent,
        mut_c = theme.muted,
        bdr = theme.card_border,
    )
}

fn render_slide_master_xml() -> String {
    let mut layout_ids = String::new();
    for i in 1..=7u32 {
        let id = 2_147_483_648u64 + (i as u64);
        layout_ids.push_str(&format!("<p:sldLayoutId id=\"{id}\" r:id=\"rId{i}\"/>"));
    }
    let mut lvl_styles = String::new();
    for lvl in 1..=9usize {
        let mar_l = 228_600 + ((lvl - 1) as i64) * 457_200;
        let sz = match lvl {
            1 => 2000,
            2 => 1800,
            _ => 1600,
        };
        lvl_styles.push_str(&format!(
            "<a:lvl{lvl}pPr marL=\"{mar_l}\" indent=\"-228600\" algn=\"l\"><a:buFont typeface=\"Arial\"/><a:buChar char=\"•\"/><a:defRPr sz=\"{sz}\" kern=\"1200\"><a:solidFill><a:schemeClr val=\"tx1\"/></a:solidFill><a:latin typeface=\"+mn-lt\"/></a:defRPr></a:lvl{lvl}pPr>"
        ));
    }
    let mut other_styles = String::new();
    for lvl in 1..=9usize {
        let mar_l = ((lvl - 1) as i64) * 457_200;
        other_styles.push_str(&format!(
            "<a:lvl{lvl}pPr marL=\"{mar_l}\" algn=\"l\"><a:defRPr sz=\"1600\" kern=\"1200\"><a:solidFill><a:schemeClr val=\"tx1\"/></a:solidFill><a:latin typeface=\"+mn-lt\"/></a:defRPr></a:lvl{lvl}pPr>"
        ));
    }

    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <p:sldMaster xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\">\
         <p:cSld name=\"EAA Master\"><p:bg><p:bgRef idx=\"1001\"><a:schemeClr val=\"bg1\"/></p:bgRef></p:bg>\
         <p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>\
         <p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr>\
         <p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"Title 1\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"title\"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"1143000\" y=\"355600\"/><a:ext cx=\"10490200\" cy=\"736600\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr anchor=\"ctr\"/><a:lstStyle/><a:p/></p:txBody></p:sp>\
         <p:sp><p:nvSpPr><p:cNvPr id=\"3\" name=\"Content Placeholder 2\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"body\" idx=\"1\"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"762000\" y=\"1371600\"/><a:ext cx=\"10668000\" cy=\"4699000\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr anchor=\"t\"/><a:lstStyle/><a:p/></p:txBody></p:sp>\
         </p:spTree></p:cSld>\
         <p:clrMap bg1=\"lt1\" tx1=\"dk1\" bg2=\"lt2\" tx2=\"dk2\" accent1=\"accent1\" accent2=\"accent2\" accent3=\"accent3\" accent4=\"accent4\" accent5=\"accent5\" accent6=\"accent6\" hlink=\"hlink\" folHlink=\"folHlink\"/>\
         <p:sldLayoutIdLst>{layout_ids}</p:sldLayoutIdLst>\
         <p:txStyles>\
         <p:titleStyle><a:lvl1pPr algn=\"l\"><a:buNone/><a:defRPr sz=\"3600\" b=\"1\" kern=\"1200\"><a:solidFill><a:schemeClr val=\"tx1\"/></a:solidFill><a:latin typeface=\"+mj-lt\"/></a:defRPr></a:lvl1pPr></p:titleStyle>\
         <p:bodyStyle>{lvl_styles}</p:bodyStyle>\
         <p:otherStyle>{other_styles}</p:otherStyle>\
         </p:txStyles></p:sldMaster>"
    )
}

fn render_slide_layout_xml(layout_idx: usize) -> &'static str {
    match layout_idx {
        1 => "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:sldLayout xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" type=\"title\" preserve=\"1\"><p:cSld name=\"Title Slide\"><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr><p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"Title 1\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"ctrTitle\"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"812800\" y=\"2133600\"/><a:ext cx=\"10566400\" cy=\"1879600\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr anchor=\"b\"/><a:lstStyle/><a:p/></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id=\"3\" name=\"Subtitle 2\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"subTitle\" idx=\"1\"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"812800\" y=\"4216400\"/><a:ext cx=\"10058400\" cy=\"1219200\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr anchor=\"t\"/><a:lstStyle/><a:p/></p:txBody></p:sp></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>",
        2 => "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:sldLayout xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" type=\"secHead\" preserve=\"1\"><p:cSld name=\"Section Header\"><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr><p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"Title 1\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"title\"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"812800\" y=\"2844800\"/><a:ext cx=\"10566400\" cy=\"1371600\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr anchor=\"ctr\"/><a:lstStyle/><a:p/></p:txBody></p:sp></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>",
        3 => "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:sldLayout xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" type=\"obj\" preserve=\"1\"><p:cSld name=\"Title and Content\"><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr><p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"Title 1\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"title\"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"1143000\" y=\"355600\"/><a:ext cx=\"10490200\" cy=\"736600\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr anchor=\"ctr\"/><a:lstStyle/><a:p/></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id=\"3\" name=\"Content Placeholder 2\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph idx=\"1\"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"558800\" y=\"1371600\"/><a:ext cx=\"11074400\" cy=\"4699000\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr anchor=\"t\"/><a:lstStyle/><a:p/></p:txBody></p:sp></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>",
        4 => "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:sldLayout xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" type=\"twoObj\" preserve=\"1\"><p:cSld name=\"Two Content\"><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr><p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"Title 1\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"title\"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"1143000\" y=\"355600\"/><a:ext cx=\"10490200\" cy=\"736600\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr anchor=\"ctr\"/><a:lstStyle/><a:p/></p:txBody></p:sp></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>",
        5 => "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:sldLayout xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" type=\"titleOnly\" preserve=\"1\"><p:cSld name=\"Title Only\"><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr><p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"Title 1\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"title\"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"1143000\" y=\"355600\"/><a:ext cx=\"10490200\" cy=\"736600\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr anchor=\"ctr\"/><a:lstStyle/><a:p/></p:txBody></p:sp></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>",
        6 => "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:sldLayout xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" type=\"picTx\" preserve=\"1\"><p:cSld name=\"Picture with Caption\"><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr><p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"Title 1\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"title\"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"1143000\" y=\"355600\"/><a:ext cx=\"10490200\" cy=\"736600\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr anchor=\"ctr\"/><a:lstStyle/><a:p/></p:txBody></p:sp></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>",
        _ => "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:sldLayout xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" type=\"blank\" preserve=\"1\"><p:cSld name=\"Blank\"><p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr></p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>",
    }
}

fn render_notes_master_xml() -> String {
    let mut notes_styles = String::new();
    for lvl in 1..=9usize {
        let mar_l = ((lvl - 1) as i64) * 457_200;
        notes_styles.push_str(&format!(
            "<a:lvl{lvl}pPr marL=\"{mar_l}\" algn=\"l\"><a:defRPr sz=\"1200\"><a:solidFill><a:schemeClr val=\"tx1\"/></a:solidFill><a:latin typeface=\"+mn-lt\"/></a:defRPr></a:lvl{lvl}pPr>"
        ));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <p:notesMaster xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\">\
         <p:cSld><p:bg><p:bgRef idx=\"1001\"><a:schemeClr val=\"bg1\"/></p:bgRef></p:bg>\
         <p:spTree><p:nvGrpSpPr><p:cNvPr id=\"1\" name=\"\"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>\
         <p:grpSpPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"0\" cy=\"0\"/><a:chOff x=\"0\" y=\"0\"/><a:chExt cx=\"0\" cy=\"0\"/></a:xfrm></p:grpSpPr>\
         <p:sp><p:nvSpPr><p:cNvPr id=\"2\" name=\"Slide Image Placeholder 1\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"sldImg\" idx=\"2\"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"857250\" y=\"1143000\"/><a:ext cx=\"5143500\" cy=\"3429000\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom><a:noFill/><a:ln w=\"12700\"><a:solidFill><a:srgbClr val=\"CBD5E1\"/></a:solidFill></a:ln></p:spPr></p:sp>\
         <p:sp><p:nvSpPr><p:cNvPr id=\"3\" name=\"Notes Placeholder 2\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"body\" sz=\"quarter\" idx=\"3\"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"685800\" y=\"4846320\"/><a:ext cx=\"5486400\" cy=\"3657600\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p/></p:txBody></p:sp>\
         <p:sp><p:nvSpPr><p:cNvPr id=\"4\" name=\"Slide Number Placeholder 3\"/><p:cNvSpPr><a:spLocks noGrp=\"1\"/></p:cNvSpPr><p:nvPr><p:ph type=\"sldNum\" sz=\"quarter\" idx=\"5\"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x=\"3909060\" y=\"8686800\"/><a:ext cx=\"2948940\" cy=\"457200\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p/></p:txBody></p:sp>\
         </p:spTree></p:cSld>\
         <p:clrMap bg1=\"lt1\" tx1=\"dk1\" bg2=\"lt2\" tx2=\"dk2\" accent1=\"accent1\" accent2=\"accent2\" accent3=\"accent3\" accent4=\"accent4\" accent5=\"accent5\" accent6=\"accent6\" hlink=\"hlink\" folHlink=\"folHlink\"/>\
         <p:notesStyle>{notes_styles}</p:notesStyle></p:notesMaster>"
    )
}

fn encode_pptx_zip(
    deck: &DeckOutline,
    slides: &[FinalizedSlide],
    media: &[EmbeddedImage],
) -> Result<Vec<u8>, String> {
    let mut cursor = std::io::Cursor::new(Vec::with_capacity(64 * 1024));
    let mut zip = ZipWriter::new(&mut cursor);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    let mut write_part = |name: &str, data: &[u8]| -> Result<(), String> {
        zip.start_file(name, opts)
            .map_err(|e| format!("ZIP start_file `{name}` failed: {e}"))?;
        zip.write_all(data)
            .map_err(|e| format!("ZIP write `{name}` failed: {e}"))
    };

    let has_any_notes = slides
        .iter()
        .any(|s| s.notes.as_deref().is_some_and(|n| !n.trim().is_empty()));

    // Map slide_idx -> notesSlide number (1-based)
    let mut slide_to_notes_num: BTreeMap<usize, usize> = BTreeMap::new();
    let mut next_notes_num = 1usize;
    for (idx, s) in slides.iter().enumerate() {
        if s.notes.as_deref().is_some_and(|n| !n.trim().is_empty()) {
            slide_to_notes_num.insert(idx, next_notes_num);
            next_notes_num += 1;
        }
    }
    let notes_total = slide_to_notes_num.len();

    // 1. [Content_Types].xml
    let mut media_exts: BTreeSet<(&str, &str)> = BTreeSet::new();
    for m in media {
        media_exts.insert((m.ext, m.content_type));
    }
    let mut ct = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
         <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
         <Default Extension=\"xml\" ContentType=\"application/xml\"/>",
    );
    for (ext, mime) in media_exts {
        ct.push_str(&format!(
            "<Default Extension=\"{ext}\" ContentType=\"{mime}\"/>"
        ));
    }
    ct.push_str(
        "<Override PartName=\"/ppt/presentation.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml\"/>\
         <Override PartName=\"/ppt/slideMasters/slideMaster1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml\"/>\
         <Override PartName=\"/ppt/theme/theme1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.theme+xml\"/>\
         <Override PartName=\"/ppt/presProps.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.presProps+xml\"/>\
         <Override PartName=\"/ppt/viewProps.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.viewProps+xml\"/>\
         <Override PartName=\"/ppt/tableStyles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.tableStyles+xml\"/>\
         <Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>\
         <Override PartName=\"/docProps/app.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.extended-properties+xml\"/>",
    );
    for i in 1..=7 {
        ct.push_str(&format!(
            "<Override PartName=\"/ppt/slideLayouts/slideLayout{i}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml\"/>"
        ));
    }
    if has_any_notes {
        ct.push_str(
            "<Override PartName=\"/ppt/notesMasters/notesMaster1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.notesMaster+xml\"/>\
             <Override PartName=\"/ppt/theme/theme2.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.theme+xml\"/>",
        );
    }
    for i in 1..=slides.len() {
        ct.push_str(&format!(
            "<Override PartName=\"/ppt/slides/slide{i}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slide+xml\"/>"
        ));
    }
    for n in 1..=notes_total {
        ct.push_str(&format!(
            "<Override PartName=\"/ppt/notesSlides/notesSlide{n}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.notesSlide+xml\"/>"
        ));
    }
    ct.push_str("</Types>");
    write_part("[Content_Types].xml", ct.as_bytes())?;

    // 2. _rels/.rels
    let root_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
        <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
        <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"ppt/presentation.xml\"/>\
        <Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" Target=\"docProps/core.xml\"/>\
        <Relationship Id=\"rId3\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties\" Target=\"docProps/app.xml\"/>\
        </Relationships>";
    write_part("_rels/.rels", root_rels.as_bytes())?;

    // 3. docProps/core.xml & docProps/app.xml
    let doc_title = deck
        .title
        .as_deref()
        .or_else(|| slides.first().map(|s| s.title.as_str()))
        .unwrap_or("Presentation");
    let doc_author = deck.author.as_deref().unwrap_or("Enterprise AI Agent");
    let core_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:dcterms=\"http://purl.org/dc/terms/\" xmlns:dcmitype=\"http://purl.org/dc/dcmitype/\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\
         <dc:title>{}</dc:title><dc:creator>{}</dc:creator></cp:coreProperties>",
        escape_xml(doc_title),
        escape_xml(doc_author),
    );
    write_part("docProps/core.xml", core_xml.as_bytes())?;

    let app_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Properties xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/extended-properties\" xmlns:vt=\"http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes\">\
         <Application>Enterprise AI Agent</Application><PresentationFormat>Widescreen</PresentationFormat><Slides>{}</Slides><Notes>{notes_total}</Notes><HiddenSlides>0</HiddenSlides></Properties>",
        slides.len()
    );
    write_part("docProps/app.xml", app_xml.as_bytes())?;

    // 4. ppt/presProps.xml, ppt/viewProps.xml, ppt/tableStyles.xml
    write_part(
        "ppt/presProps.xml",
        b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:presentationPr xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\"><p:showPr showNarration=\"1\"><p:present/><p:sldAll/><p:penClr><a:srgbClr val=\"FF0000\"/></p:penClr></p:showPr></p:presentationPr>",
    )?;
    write_part(
        "ppt/viewProps.xml",
        b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<p:viewPr xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\"><p:normalViewPr><p:restoredLeft sz=\"15620\"/><p:restoredTop sz=\"94660\"/></p:normalViewPr><p:gridSpacing cx=\"76200\" cy=\"76200\"/></p:viewPr>",
    )?;
    write_part(
        "ppt/tableStyles.xml",
        b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<a:tblStyleLst xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" def=\"{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}\"/>",
    )?;

    // 5. Theme, SlideMaster, SlideLayouts, and optional NotesMaster
    let theme_xml = render_theme_xml(&deck.theme);
    write_part("ppt/theme/theme1.xml", theme_xml.as_bytes())?;
    write_part(
        "ppt/slideMasters/slideMaster1.xml",
        render_slide_master_xml().as_bytes(),
    )?;

    let mut master_rels = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
    );
    for i in 1..=7 {
        master_rels.push_str(&format!(
            "<Relationship Id=\"rId{i}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout\" Target=\"../slideLayouts/slideLayout{i}.xml\"/>"
        ));
    }
    master_rels.push_str(
        "<Relationship Id=\"rId8\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme\" Target=\"../theme/theme1.xml\"/></Relationships>",
    );
    write_part(
        "ppt/slideMasters/_rels/slideMaster1.xml.rels",
        master_rels.as_bytes(),
    )?;

    let layout_rel = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
        <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
        <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster\" Target=\"../slideMasters/slideMaster1.xml\"/>\
        </Relationships>";
    for i in 1..=7 {
        write_part(
            &format!("ppt/slideLayouts/slideLayout{i}.xml"),
            render_slide_layout_xml(i).as_bytes(),
        )?;
        write_part(
            &format!("ppt/slideLayouts/_rels/slideLayout{i}.xml.rels"),
            layout_rel.as_bytes(),
        )?;
    }

    if has_any_notes {
        write_part("ppt/theme/theme2.xml", theme_xml.as_bytes())?;
        write_part(
            "ppt/notesMasters/notesMaster1.xml",
            render_notes_master_xml().as_bytes(),
        )?;
        write_part(
            "ppt/notesMasters/_rels/notesMaster1.xml.rels",
            b"<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme\" Target=\"../theme/theme2.xml\"/></Relationships>",
        )?;
    }

    // 6. Media parts
    for img in media {
        write_part(&format!("ppt/media/{}", img.filename), &img.bytes)?;
    }

    // 7. Slides & NotesSlides
    for (idx, slide) in slides.iter().enumerate() {
        let slide_num = idx + 1;
        let layout_num = slide.layout.slide_layout_index();
        let mut s_rels = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
             <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
             <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout\" Target=\"../slideLayouts/slideLayout{layout_num}.xml\"/>"
        );
        let mut next_rel = 2usize;

        if let Some(&notes_num) = slide_to_notes_num.get(&idx) {
            s_rels.push_str(&format!(
                "<Relationship Id=\"rId{next_rel}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide\" Target=\"../notesSlides/notesSlide{notes_num}.xml\"/>"
            ));
            next_rel += 1;

            let notes_text = slide.notes.as_deref().unwrap_or("");
            write_part(
                &format!("ppt/notesSlides/notesSlide{notes_num}.xml"),
                render_notes_slide_xml(notes_text, slide_num).as_bytes(),
            )?;
            let n_rels = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
                 <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                 <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesMaster\" Target=\"../notesMasters/notesMaster1.xml\"/>\
                 <Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" Target=\"../slides/slide{slide_num}.xml\"/>\
                 </Relationships>"
            );
            write_part(
                &format!("ppt/notesSlides/_rels/notesSlide{notes_num}.xml.rels"),
                n_rels.as_bytes(),
            )?;
        }

        let img_rid_opt = if let Some(m_idx) = slide.image_rel_idx
            && let Some(img) = media.get(m_idx)
        {
            let rid = format!("rId{next_rel}");
            s_rels.push_str(&format!(
                "<Relationship Id=\"{rid}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/image\" Target=\"../media/{}\"/>",
                img.filename
            ));
            Some(rid)
        } else {
            None
        };

        s_rels.push_str("</Relationships>");
        write_part(
            &format!("ppt/slides/_rels/slide{slide_num}.xml.rels"),
            s_rels.as_bytes(),
        )?;

        let s_xml = render_slide_xml(
            idx,
            slides.len(),
            slide,
            deck,
            media,
            img_rid_opt.as_deref(),
        );
        write_part(&format!("ppt/slides/slide{slide_num}.xml"), s_xml.as_bytes())?;
    }

    // 8. ppt/presentation.xml & ppt/_rels/presentation.xml.rels
    // Strict OOXML child order: sldMasterIdLst -> notesMasterIdLst -> sldIdLst -> sldSz -> notesSz -> defaultTextStyle
    let mut pres_rels = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
         <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster\" Target=\"slideMasters/slideMaster1.xml\"/>",
    );
    let mut r_cursor = 2usize;
    let notes_master_rid = if has_any_notes {
        let rid = format!("rId{r_cursor}");
        pres_rels.push_str(&format!(
            "<Relationship Id=\"{rid}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesMaster\" Target=\"notesMasters/notesMaster1.xml\"/>"
        ));
        r_cursor += 1;
        Some(rid)
    } else {
        None
    };

    let mut sld_id_lst = String::from("<p:sldIdLst>");
    for i in 0..slides.len() {
        let slide_num = i + 1;
        let rid = format!("rId{r_cursor}");
        r_cursor += 1;
        let sld_id = 256 + (i as u32);
        sld_id_lst.push_str(&format!("<p:sldId id=\"{sld_id}\" r:id=\"{rid}\"/>"));
        pres_rels.push_str(&format!(
            "<Relationship Id=\"{rid}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" Target=\"slides/slide{slide_num}.xml\"/>"
        ));
    }
    sld_id_lst.push_str("</p:sldIdLst>");

    pres_rels.push_str(&format!(
        "<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme\" Target=\"theme/theme1.xml\"/>\
         <Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/presProps\" Target=\"presProps.xml\"/>\
         <Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/viewProps\" Target=\"viewProps.xml\"/>\
         <Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/tableStyles\" Target=\"tableStyles.xml\"/>\
         </Relationships>",
        r_cursor,
        r_cursor + 1,
        r_cursor + 2,
        r_cursor + 3,
    ));
    write_part("ppt/_rels/presentation.xml.rels", pres_rels.as_bytes())?;

    let notes_master_xml = match notes_master_rid {
        Some(rid) => format!("<p:notesMasterIdLst><p:notesMasterId r:id=\"{rid}\"/></p:notesMasterIdLst>"),
        None => String::new(),
    };
    let mut def_ts = String::from("<p:defaultTextStyle>");
    for lvl in 1..=9usize {
        let mar_l = ((lvl - 1) as i64) * 457_200;
        def_ts.push_str(&format!(
            "<a:lvl{lvl}pPr marL=\"{mar_l}\" algn=\"l\"><a:defRPr sz=\"1600\" kern=\"1200\"><a:solidFill><a:schemeClr val=\"tx1\"/></a:solidFill><a:latin typeface=\"+mn-lt\"/></a:defRPr></a:lvl{lvl}pPr>"
        ));
    }
    def_ts.push_str("</p:defaultTextStyle>");

    let _ = (SLIDE_WIDTH_PT, SLIDE_HEIGHT_PT);
    let pres_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <p:presentation xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:p=\"http://schemas.openxmlformats.org/presentationml/2006/main\" saveSubsetFonts=\"1\">\
         <p:sldMasterIdLst><p:sldMasterId id=\"2147483648\" r:id=\"rId1\"/></p:sldMasterIdLst>\
         {notes_master_xml}\
         {sld_id_lst}\
         <p:sldSz cx=\"{SLIDE_WIDTH_EMU}\" cy=\"{SLIDE_HEIGHT_EMU}\"/>\
         <p:notesSz cx=\"{NOTES_WIDTH_EMU}\" cy=\"{NOTES_HEIGHT_EMU}\"/>\
         {def_ts}\
         </p:presentation>"
    );
    write_part("ppt/presentation.xml", pres_xml.as_bytes())?;

    zip.finish()
        .map_err(|e| format!("failed to finalize PPTX ZIP archive: {e}"))?;
    Ok(cursor.into_inner())
}

/// Tool specification for stateless atomic `.pptx` patching (`doc__pptx_patch`).
pub fn pptx_patch_tool_spec() -> agent_types::ToolSpec {
    agent_types::ToolSpec {
        name: "doc__pptx_patch".to_string(),
        description: "Stateless path-based atomic `.pptx` patcher: update slide text/notes, replace text across slides, add new slides with coherent layouts and `>=14pt` auto-split overflow guard, delete slides, and reorder slides. Writes atomically and verifies via `doc__pptx_inventory` QA before returning ok.".to_string(),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to the existing `.pptx` deck inside `<workspace>`"
                },
                "output_path": {
                    "type": "string",
                    "description": "Optional destination `.pptx` path inside `<workspace>` (defaults to atomic in-place update of `path`)"
                },
                "replacements": {
                    "type": "object",
                    "description": "Optional global `{ \"old text\": \"new text\" }` replacement map applied across slides and notes"
                },
                "update_slides": {
                    "type": "array",
                    "description": "Optional list of `{ slide_index (1-based), title?, body?, bullets?, layout?, notes?, replacements?: {old: new} }`",
                    "items": { "type": "object" }
                },
                "add_slides": {
                    "type": "array",
                    "description": "Optional list of new slide specs (`layout`, `title`, `bullets?`, `body?`, `headers?`, `rows?`, `big_number?`, `quote?`, `notes?`, `insert_at?` 1-based)",
                    "items": { "type": "object" }
                },
                "delete_slides": {
                    "type": "array",
                    "description": "Optional list of 1-based slide indices to delete",
                    "items": { "type": "integer", "minimum": 1 }
                },
                "reorder_slides": {
                    "type": "array",
                    "description": "Optional permutation of 1-based slide indices (e.g. `[1, 3, 2]`) defining the new slide order",
                    "items": { "type": "integer", "minimum": 1 }
                },
                "theme": {
                    "description": "Optional theme preset name for newly added/rebuilt slides"
                }
            },
            "required": ["path"]
        }),
    }
}

/// Executes `doc__pptx_patch` with atomic save + `doc__pptx_inventory` deliverable verification.
pub fn execute_pptx_patch_tool(
    workspace: Option<&Path>,
    args: &Value,
) -> Result<String, String> {
    use std::io::Read;

    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing `path` argument for `doc__pptx_patch`".to_string())?;
    let src_path = resolve_path(workspace, raw_path);
    if !src_path.is_file() {
        return Err(format!("source .pptx not found: `{}`", src_path.display()));
    }

    let raw_out = args
        .get("output_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(raw_path);
    let out_path = resolve_workspace_output_path(workspace, raw_out)?;

    let theme = match args.get("theme").filter(|v| !v.is_null()) {
        Some(v) => PptxTheme::from_json_value(v)?,
        None => PptxTheme::default(),
    };

    // Load all ZIP entries from the existing `.pptx`.
    let file = File::open(&src_path)
        .map_err(|e| format!("failed to open `{}`: {e}", src_path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("`{}` is not a valid .pptx ZIP archive: {e}", src_path.display()))?;

    let mut entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| format!("failed to read pptx entry #{idx}: {e}"))?;
        let name = entry.name().to_string();
        if entry.is_dir() || name.ends_with('/') {
            continue;
        }
        let mut data = Vec::with_capacity(entry.size().min(8 * 1024 * 1024) as usize);
        entry
            .read_to_end(&mut data)
            .map_err(|e| format!("failed reading pptx entry `{name}`: {e}"))?;
        entries.insert(name, data);
    }

    if !entries.contains_key("ppt/presentation.xml") {
        return Err(format!(
            "`{}` is missing required `ppt/presentation.xml`",
            src_path.display()
        ));
    }

    let mut pres_xml = String::from_utf8(
        entries
            .get("ppt/presentation.xml")
            .cloned()
            .unwrap_or_default(),
    )
    .map_err(|e| format!("`ppt/presentation.xml` is not valid UTF-8: {e}"))?;
    let mut pres_rels_xml = String::from_utf8(
        entries
            .get("ppt/_rels/presentation.xml.rels")
            .cloned()
            .unwrap_or_default(),
    )
    .unwrap_or_default();
    let mut ct_xml = String::from_utf8(
        entries
            .get("[Content_Types].xml")
            .cloned()
            .unwrap_or_default(),
    )
    .unwrap_or_default();

    // Parse ordered slide list `(sld_id_num, r_id, part_path)` from `ppt/presentation.xml`.
    let rel_map = parse_pptx_rels_map(&pres_rels_xml);
    let mut slide_order: Vec<(u32, String, String)> = parse_pptx_sld_id_lst(&pres_xml)
        .into_iter()
        .map(|(id, rid)| {
            let target = rel_map
                .get(&rid)
                .cloned()
                .unwrap_or_else(|| format!("slides/slide{id}.xml"));
            let full = if target.starts_with("ppt/") {
                target
            } else {
                format!("ppt/{}", target.trim_start_matches('/'))
            };
            (id, rid, full)
        })
        .collect();

    if slide_order.is_empty() {
        return Err(format!("presentation `{}` contains 0 slides", src_path.display()));
    }

    let mut replacements_applied = 0usize;
    let mut slides_updated = 0usize;
    let mut slides_added = 0usize;
    let mut slides_deleted = 0usize;
    let mut reordered = false;

    // 1. Global text replacements across all slide & notes XML parts.
    if let Some(repl_obj) = args.get("replacements").and_then(Value::as_object) {
        let mut pairs: Vec<(String, String)> = Vec::new();
        for (k, v) in repl_obj {
            let key = k.trim();
            if key.is_empty() {
                continue;
            }
            let val = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
            if let Some(ph) = find_unresolved_pptx_placeholder(&val) {
                return Err(format!(
                    "replacement value for `{key}` contains unresolved placeholder `{ph}`"
                ));
            }
            pairs.push((key.to_string(), val));
        }
        pairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        if !pairs.is_empty() {
            for (name, bytes) in &mut entries {
                if (name.starts_with("ppt/slides/slide") || name.starts_with("ppt/notesSlides/notesSlide"))
                    && name.ends_with(".xml")
                    && let Ok(xml) = std::str::from_utf8(bytes)
                {
                    let (updated, cnt) = replace_drawingml_text_nodes(xml, &pairs);
                    if cnt > 0 {
                        replacements_applied += cnt;
                        *bytes = updated.into_bytes();
                    }
                }
            }
        }
    }

    // 2. Per-slide updates (text replacements, rebuilt content with >=14pt guard, or speaker notes).
    if let Some(upd_arr) = args.get("update_slides").and_then(Value::as_array) {
        for (u_idx, item) in upd_arr.iter().enumerate() {
            let Some(obj) = item.as_object() else {
                return Err(format!("`update_slides[{u_idx}]` must be a JSON object"));
            };
            let slide_index = obj
                .get("slide_index")
                .or_else(|| obj.get("slide"))
                .and_then(Value::as_u64)
                .ok_or_else(|| format!("`update_slides[{u_idx}]` missing 1-based `slide_index`"))?
                as usize;
            if slide_index == 0 || slide_index > slide_order.len() {
                return Err(format!(
                    "`update_slides[{u_idx}].slide_index` ({slide_index}) out of range 1..={}",
                    slide_order.len()
                ));
            }
            let slide_part = slide_order[slide_index - 1].2.clone();

            // Per-slide text replacements
            if let Some(s_repl) = obj.get("replacements").and_then(Value::as_object) {
                let mut pairs: Vec<(String, String)> = Vec::new();
                for (k, v) in s_repl {
                    let key = k.trim();
                    if key.is_empty() {
                        continue;
                    }
                    let val = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
                    if let Some(ph) = find_unresolved_pptx_placeholder(&val) {
                        return Err(format!(
                            "slide {slide_index} replacement for `{key}` contains unresolved placeholder `{ph}`"
                        ));
                    }
                    pairs.push((key.to_string(), val));
                }
                if !pairs.is_empty()
                    && let Some(bytes) = entries.get_mut(&slide_part)
                    && let Ok(xml) = std::str::from_utf8(bytes)
                {
                    let (updated, cnt) = replace_drawingml_text_nodes(xml, &pairs);
                    replacements_applied += cnt;
                    *bytes = updated.into_bytes();
                    slides_updated += 1;
                }
            }

            // Full slide content replacement with >=14pt overflow guard when title/body/bullets given
            let has_content_rebuild = obj.contains_key("title")
                || obj.contains_key("body")
                || obj.contains_key("bullets");
            if has_content_rebuild {
                let spec = parse_slide_spec_json(item, slide_index - 1)?;
                let temp_deck = DeckOutline {
                    title: Some(spec.title.clone()),
                    subtitle: spec.subtitle.clone(),
                    author: None,
                    footer: None,
                    theme: theme.clone(),
                    slides: vec![spec],
                };
                validate_deck_no_placeholders(&temp_deck)?;
                let (finalized, media, _) = finalize_and_split_slides(&temp_deck, workspace)?;
                if let Some(first_slide) = finalized.first() {
                    let rendered = render_slide_xml(
                        slide_index - 1,
                        slide_order.len(),
                        first_slide,
                        &temp_deck,
                        &media,
                        None,
                    );
                    entries.insert(slide_part.clone(), rendered.into_bytes());
                    slides_updated += 1;
                }
            }

            // Update or attach speaker notes
            if let Some(notes_str) = obj
                .get("notes")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some(ph) = find_unresolved_pptx_placeholder(notes_str) {
                    return Err(format!(
                        "slide {slide_index} notes contain unresolved placeholder `{ph}`"
                    ));
                }
                let notes_num = extract_slide_number_from_part(&slide_part).unwrap_or(slide_index);
                let notes_part = format!("ppt/notesSlides/notesSlide{notes_num}.xml");
                let notes_xml = render_notes_slide_xml(notes_str, slide_index);
                entries.insert(notes_part.clone(), notes_xml.into_bytes());
                ensure_slide_notes_wired(&mut entries, &mut ct_xml, &slide_part, notes_num);
                slides_updated += 1;
            }
        }
    }

    // 3. Add new slides (compiled with >=14pt auto-split overflow guard).
    if let Some(add_arr) = args.get("add_slides").and_then(Value::as_array) {
        let mut next_sld_id = slide_order.iter().map(|(id, _, _)| *id).max().unwrap_or(255) + 1;
        let mut next_part_num = entries
            .keys()
            .filter_map(|k| extract_slide_number_from_part(k))
            .max()
            .unwrap_or(slide_order.len())
            + 1;
        let mut next_rid_num = max_pptx_rid_number(&pres_rels_xml) + 1;

        for (a_idx, raw_slide) in add_arr.iter().enumerate() {
            let insert_at = raw_slide
                .get("insert_at")
                .and_then(Value::as_u64)
                .map(|n| (n as usize).saturating_sub(1).min(slide_order.len()));
            let spec = parse_slide_spec_json(raw_slide, slide_order.len() + a_idx)?;
            let temp_deck = DeckOutline {
                title: Some(spec.title.clone()),
                subtitle: spec.subtitle.clone(),
                author: None,
                footer: None,
                theme: theme.clone(),
                slides: vec![spec],
            };
            validate_deck_no_placeholders(&temp_deck)?;
            let (finalized, media, _) = finalize_and_split_slides(&temp_deck, workspace)?;
            let mut cursor_pos = insert_at.unwrap_or(slide_order.len());
            for f_slide in &finalized {
                let sld_num = next_part_num;
                next_part_num += 1;
                let sld_id = next_sld_id;
                next_sld_id += 1;
                let rid = format!("rId{next_rid_num}");
                next_rid_num += 1;

                let part_path = format!("ppt/slides/slide{sld_num}.xml");
                let rel_target = format!("slides/slide{sld_num}.xml");
                let rendered = render_slide_xml(
                    cursor_pos,
                    slide_order.len() + 1,
                    f_slide,
                    &temp_deck,
                    &media,
                    None,
                );
                entries.insert(part_path.clone(), rendered.into_bytes());

                // Slide rels pointing to slideLayout1.xml
                let slide_rels_path = format!("ppt/slides/_rels/slide{sld_num}.xml.rels");
                let slide_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
                    <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
                    <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout\" Target=\"../slideLayouts/slideLayout1.xml\"/>\
                    </Relationships>";
                entries.insert(slide_rels_path, slide_rels.as_bytes().to_vec());

                if let Some(ref notes_text) = f_slide.notes
                    && !notes_text.trim().is_empty()
                {
                    let notes_part = format!("ppt/notesSlides/notesSlide{sld_num}.xml");
                    let notes_xml = render_notes_slide_xml(notes_text, cursor_pos + 1);
                    entries.insert(notes_part, notes_xml.into_bytes());
                    ensure_slide_notes_wired(&mut entries, &mut ct_xml, &part_path, sld_num);
                }

                // Wire into `ppt/_rels/presentation.xml.rels` and `[Content_Types].xml`.
                if let Some(pos) = pres_rels_xml.rfind("</Relationships>") {
                    pres_rels_xml.insert_str(
                        pos,
                        &format!(
                            "<Relationship Id=\"{rid}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" Target=\"{rel_target}\"/>"
                        ),
                    );
                }
                let ct_override = format!("/ppt/slides/slide{sld_num}.xml");
                if !ct_xml.contains(&ct_override)
                    && let Some(pos) = ct_xml.rfind("</Types>")
                {
                    ct_xml.insert_str(
                        pos,
                        &format!(
                            "<Override PartName=\"{ct_override}\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slide+xml\"/>"
                        ),
                    );
                }

                slide_order.insert(cursor_pos, (sld_id, rid, part_path));
                cursor_pos += 1;
                slides_added += 1;
            }
        }
    }

    // 4. Delete slides (1-based indices).
    if let Some(del_arr) = args.get("delete_slides").and_then(Value::as_array) {
        let mut to_delete: BTreeSet<usize> = BTreeSet::new();
        for v in del_arr {
            if let Some(idx) = v.as_u64() {
                let i = idx as usize;
                if i == 0 || i > slide_order.len() {
                    return Err(format!(
                        "`delete_slides` index {i} out of range 1..={}",
                        slide_order.len()
                    ));
                }
                to_delete.insert(i - 1);
            }
        }
        if !to_delete.is_empty() {
            if to_delete.len() >= slide_order.len() {
                return Err(
                    "refusing to delete all slides from presentation; at least 1 slide must remain"
                        .to_string(),
                );
            }
            let mut kept = Vec::with_capacity(slide_order.len() - to_delete.len());
            for (idx, item) in slide_order.into_iter().enumerate() {
                if to_delete.contains(&idx) {
                    let (_id, ref rid, ref part_path) = item;
                    entries.remove(part_path);
                    if let Some(slide_file) = Path::new(part_path).file_name().and_then(|n| n.to_str()) {
                        entries.remove(&format!("ppt/slides/_rels/{slide_file}.rels"));
                    }
                    // Strip deleted slide override from `[Content_Types].xml`
                    let ct_needle = format!("PartName=\"/{part_path}\"");
                    if let Some(attr_pos) = ct_xml.find(&ct_needle)
                        && let Some(tag_start) = ct_xml[..attr_pos].rfind("<Override")
                        && let Some(tag_end_rel) = ct_xml[attr_pos..].find("/>")
                    {
                        let tag_end = attr_pos + tag_end_rel + 2;
                        ct_xml.replace_range(tag_start..tag_end, "");
                    }
                    // Strip deleted slide relationship from `ppt/_rels/presentation.xml.rels`
                    let rid_needle = format!("Id=\"{rid}\"");
                    if let Some(attr_pos) = pres_rels_xml.find(&rid_needle)
                        && let Some(tag_start) = pres_rels_xml[..attr_pos].rfind("<Relationship")
                        && let Some(tag_end_rel) = pres_rels_xml[attr_pos..].find("/>")
                    {
                        let tag_end = attr_pos + tag_end_rel + 2;
                        pres_rels_xml.replace_range(tag_start..tag_end, "");
                    }
                    slides_deleted += 1;
                } else {
                    kept.push(item);
                }
            }
            slide_order = kept;
        }
    }

    // 5. Reorder slides (1-based permutation).
    if let Some(order_arr) = args.get("reorder_slides").and_then(Value::as_array) {
        let perm: Vec<usize> = order_arr
            .iter()
            .filter_map(Value::as_u64)
            .map(|n| n as usize)
            .collect();
        if perm.len() != slide_order.len() {
            return Err(format!(
                "`reorder_slides` length ({}) must match slide count ({})",
                perm.len(),
                slide_order.len()
            ));
        }
        let mut seen = BTreeSet::new();
        let mut new_order = Vec::with_capacity(slide_order.len());
        for p in perm {
            if p == 0 || p > slide_order.len() || !seen.insert(p) {
                return Err(format!(
                    "`reorder_slides` must be a valid permutation of 1..={}",
                    slide_order.len()
                ));
            }
            new_order.push(slide_order[p - 1].clone());
        }
        slide_order = new_order;
        reordered = true;
    }

    if replacements_applied == 0
        && slides_updated == 0
        && slides_added == 0
        && slides_deleted == 0
        && !reordered
    {
        return Err(
            "`doc__pptx_patch` requires at least one of: `replacements`, `update_slides`, `add_slides`, `delete_slides`, or `reorder_slides`"
                .to_string(),
        );
    }

    // Rebuild `<p:sldIdLst>...</p:sldIdLst>` in `ppt/presentation.xml`.
    pres_xml = rewrite_pptx_sld_id_lst(&pres_xml, &slide_order)?;
    entries.insert("ppt/presentation.xml".to_string(), pres_xml.into_bytes());
    entries.insert(
        "ppt/_rels/presentation.xml.rels".to_string(),
        pres_rels_xml.into_bytes(),
    );
    entries.insert("[Content_Types].xml".to_string(), ct_xml.into_bytes());

    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let zopts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, bytes) in &entries {
            zip.start_file(name, zopts)
                .map_err(|e| format!("failed to start zip entry `{name}`: {e}"))?;
            zip.write_all(bytes)
                .map_err(|e| format!("failed to write zip entry `{name}`: {e}"))?;
        }
        zip.finish()
            .map_err(|e| format!("failed to finalize patched .pptx zip: {e}"))?;
    }

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory `{}`: {e}", parent.display()))?;
    }

    let out_bytes = cursor.into_inner();
    write_atomic(&out_path, &out_bytes)?;
    crate::verifier::verify_deliverable_file(&out_path)?;

    Ok(serde_json::json!({
        "ok": true,
        "output_path": out_path.to_string_lossy(),
        "bytes_written": out_bytes.len(),
        "slide_count": slide_order.len(),
        "replacements_applied": replacements_applied,
        "slides_updated": slides_updated,
        "slides_added": slides_added,
        "slides_deleted": slides_deleted,
        "reordered": reordered,
        "verified": true,
    })
    .to_string())
}

fn parse_pptx_rels_map(xml: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut cursor = 0usize;
    while let Some(rel) = xml[cursor..].find("<Relationship ") {
        let start = cursor + rel;
        let Some(gt) = xml[start..].find('>') else {
            break;
        };
        let tag = &xml[start..=start + gt];
        if let (Some(id), Some(target)) = (
            extract_pptx_attr(tag, "Id"),
            extract_pptx_attr(tag, "Target"),
        ) {
            map.insert(id, target);
        }
        cursor = start + gt + 1;
    }
    map
}

fn parse_pptx_sld_id_lst(pres_xml: &str) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    let Some(start) = pres_xml.find("<p:sldIdLst") else {
        return out;
    };
    let Some(end_rel) = pres_xml[start..].find("</p:sldIdLst>") else {
        return out;
    };
    let slice = &pres_xml[start..start + end_rel];
    let mut cursor = 0usize;
    while let Some(rel) = slice[cursor..].find("<p:sldId ") {
        let s = cursor + rel;
        let Some(gt) = slice[s..].find('>') else {
            break;
        };
        let tag = &slice[s..=s + gt];
        if let (Some(id_str), Some(rid)) = (
            extract_pptx_attr(tag, "id"),
            extract_pptx_attr(tag, "r:id"),
        ) && let Ok(id) = id_str.parse::<u32>()
        {
            out.push((id, rid));
        }
        cursor = s + gt + 1;
    }
    out
}

fn rewrite_pptx_sld_id_lst(
    pres_xml: &str,
    slide_order: &[(u32, String, String)],
) -> Result<String, String> {
    let start = pres_xml
        .find("<p:sldIdLst")
        .ok_or_else(|| "`ppt/presentation.xml` missing `<p:sldIdLst>`".to_string())?;
    let end_rel = pres_xml[start..]
        .find("</p:sldIdLst>")
        .ok_or_else(|| "`ppt/presentation.xml` missing `</p:sldIdLst>`".to_string())?;
    let end = start + end_rel + "</p:sldIdLst>".len();

    let mut lst = String::from("<p:sldIdLst>");
    for (id, rid, _) in slide_order {
        lst.push_str(&format!("<p:sldId id=\"{id}\" r:id=\"{rid}\"/>"));
    }
    lst.push_str("</p:sldIdLst>");

    let mut out = String::with_capacity(pres_xml.len() + lst.len());
    out.push_str(&pres_xml[..start]);
    out.push_str(&lst);
    out.push_str(&pres_xml[end..]);
    Ok(out)
}

fn replace_drawingml_text_nodes(xml: &str, pairs: &[(String, String)]) -> (String, usize) {
    let mut out = String::with_capacity(xml.len());
    let mut cursor = 0usize;
    let mut count = 0usize;

    while let Some(rel) = xml[cursor..].find("<a:t") {
        let tag_start = cursor + rel;
        let next_b = xml.as_bytes().get(tag_start + 4).copied();
        if !matches!(next_b, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')) {
            out.push_str(&xml[cursor..tag_start + 4]);
            cursor = tag_start + 4;
            continue;
        }
        let Some(gt_rel) = xml[tag_start..].find('>') else {
            break;
        };
        let content_start = tag_start + gt_rel + 1;
        out.push_str(&xml[cursor..content_start]);
        if xml[tag_start..content_start].ends_with("/>") {
            cursor = content_start;
            continue;
        }
        let Some(close_rel) = xml[content_start..].find("</a:t>") else {
            cursor = content_start;
            break;
        };
        let raw_inner = &xml[content_start..content_start + close_rel];
        let mut decoded = raw_inner
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'");
        let mut changed = false;
        for (pat, rep) in pairs {
            if decoded.contains(pat.as_str()) {
                let occ = decoded.matches(pat.as_str()).count();
                decoded = decoded.replace(pat.as_str(), rep.as_str());
                count += occ;
                changed = true;
            }
        }
        if changed {
            out.push_str(&escape_xml(&decoded));
        } else {
            out.push_str(raw_inner);
        }
        out.push_str("</a:t>");
        cursor = content_start + close_rel + "</a:t>".len();
    }
    out.push_str(&xml[cursor..]);
    (out, count)
}

fn ensure_slide_notes_wired(
    entries: &mut BTreeMap<String, Vec<u8>>,
    ct_xml: &mut String,
    slide_part: &str,
    notes_num: usize,
) {
    let notes_ct = format!("/ppt/notesSlides/notesSlide{notes_num}.xml");
    if !ct_xml.contains(&notes_ct)
        && let Some(pos) = ct_xml.rfind("</Types>")
    {
        ct_xml.insert_str(
            pos,
            &format!(
                "<Override PartName=\"{notes_ct}\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.notesSlide+xml\"/>"
            ),
        );
    }

    let slide_file = Path::new(slide_part)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("slide1.xml");
    let slide_rels_path = format!("ppt/slides/_rels/{slide_file}.rels");
    let notes_target = format!("../notesSlides/notesSlide{notes_num}.xml");
    let existing_rels = entries
        .get(&slide_rels_path)
        .and_then(|b| String::from_utf8(b.clone()).ok())
        .unwrap_or_else(|| {
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
            <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
            <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout\" Target=\"../slideLayouts/slideLayout1.xml\"/>\
            </Relationships>"
                .to_string()
        });
    if !existing_rels.contains(&notes_target)
        && let Some(pos) = existing_rels.rfind("</Relationships>")
    {
        let mut updated = existing_rels;
        updated.insert_str(
            pos,
            &format!(
                "<Relationship Id=\"rIdNotes{notes_num}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide\" Target=\"{notes_target}\"/>"
            ),
        );
        entries.insert(slide_rels_path, updated.into_bytes());
    }

    let notes_rels_path = format!("ppt/notesSlides/_rels/notesSlide{notes_num}.xml.rels");
    if !entries.contains_key(&notes_rels_path) {
        let notes_rels = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
            <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
            <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesMaster\" Target=\"../notesMasters/notesMaster1.xml\"/>\
            <Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" Target=\"../slides/{slide_file}\"/>\
            </Relationships>"
        );
        entries.insert(notes_rels_path, notes_rels.into_bytes());
    }
}

fn extract_slide_number_from_part(part: &str) -> Option<usize> {
    let rest = part.strip_prefix("ppt/slides/slide")?;
    let digits = rest.strip_suffix(".xml")?;
    digits.parse::<usize>().ok()
}

fn max_pptx_rid_number(rels_xml: &str) -> usize {
    let mut max_n = 10usize;
    let mut cursor = 0usize;
    while let Some(rel) = rels_xml[cursor..].find("Id=\"rId") {
        let start = cursor + rel + "Id=\"rId".len();
        let digits: String = rels_xml[start..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(n) = digits.parse::<usize>() {
            max_n = max_n.max(n);
        }
        cursor = start;
    }
    max_n
}

fn extract_pptx_attr(tag: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let pos = tag.find(&needle)?;
    let rest = &tag[pos + needle.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc_tools::execute_doc_tool;
    use crate::verifier::verify_files;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn strip_manual_bullets_and_clean_titles_work() {
        assert_eq!(strip_manual_bullet_prefix("- Tăng trưởng 18%"), "Tăng trưởng 18%");
        assert_eq!(strip_manual_bullet_prefix("•  Điểm nhấn quý 4"), "Điểm nhấn quý 4");
        assert_eq!(strip_manual_bullet_prefix("1. Bước khởi đầu"), "Bước khởi đầu");
        assert_eq!(clean_slide_title("Chiến lược Tăng trưởng 2027."), "Chiến lược Tăng trưởng 2027");
        assert_eq!(clean_slide_title("Thị trường U.S."), "Thị trường U.S.");
    }

    #[test]
    fn rejects_unresolved_placeholders_before_writing() {
        let tmp = TempDir::new().unwrap();
        let err = execute_outline_to_pptx_tool(
            Some(tmp.path()),
            &json!({
                "output_path": "stub.pptx",
                "slides": [
                    {
                        "layout": "title",
                        "title": "Báo cáo Vĩ mô",
                        "subtitle": "Giá dầu: <<Giá WTI>> USD/thùng"
                    }
                ]
            }),
        )
        .unwrap_err();
        assert!(err.contains("unresolved placeholder"), "got: {err}");
        assert!(!tmp.path().join("stub.pptx").exists());

        let esc = execute_outline_to_pptx_tool(
            Some(tmp.path()),
            &json!({
                "output_path": "../escape.pptx",
                "slides": [{ "layout": "title", "title": "Escape Attempt" }]
            }),
        )
        .unwrap_err();
        assert!(esc.contains("sandbox violation"), "got: {esc}");

        // Quote layout without quote text must error rather than falling back to duplicating title
        let empty_quote_err = execute_outline_to_pptx_tool(
            Some(tmp.path()),
            &json!({
                "output_path": "bad_quote.pptx",
                "markdown": "## Tiêu đề Trích dẫn Rỗng [layout: quote]\n\nNotes: Không có nội dung trích dẫn."
            }),
        )
        .unwrap_err();
        assert!(
            empty_quote_err.contains("missing `quote` text"),
            "got: {empty_quote_err}"
        );
        assert!(!tmp.path().join("bad_quote.pptx").exists());
    }

    #[test]
    fn auto_splits_overflowing_bullets_and_tables_without_shrinking_below_14pt() {
        let tmp = TempDir::new().unwrap();
        let many_bullets: Vec<String> = (1..=14)
            .map(|i| {
                format!(
                    "**Hạng mục chiến lược {i}**: Triển khai hệ thống tự động hóa kiểm soát chất lượng dữ liệu thời gian thực trên toàn bộ 63 tỉnh thành với độ trễ dưới 50ms."
                )
            })
            .collect();
        let many_rows: Vec<Vec<String>> = (1..=16)
            .map(|r| {
                vec![
                    format!("Q{}-202{}", (r % 4) + 1, 4 + (r / 4)),
                    format!("${}.4M", 12 + r),
                    format!("+{}.2%", 8 + (r % 9)),
                    "Đạt vượt kế hoạch quý và mở rộng biên lợi nhuận gộp".to_string(),
                ]
            })
            .collect();

        let report = execute_outline_to_pptx_tool(
            Some(tmp.path()),
            &json!({
                "output_path": "overflow_split.pptx",
                "theme": "ocean_teal",
                "slides": [
                    {
                        "layout": "title",
                        "title": "Kiểm thử Tự động Tách Slide Chống Tràn",
                        "subtitle": "Không thu nhỏ font dưới 14pt"
                    },
                    {
                        "layout": "title_and_content",
                        "title": "14 Hạng mục Triển khai Chi tiết",
                        "bullets": many_bullets,
                        "notes": "Ghi chú diễn giả cho nhóm hạng mục triển khai."
                    },
                    {
                        "layout": "table",
                        "title": "Bảng Doanh thu 16 Quý Liên tiếp",
                        "headers": ["Kỳ báo cáo", "Doanh thu", "Tăng trưởng", "Nhận định vận hành"],
                        "rows": many_rows
                    }
                ]
            }),
        )
        .unwrap();

        assert!(
            report.overflow_splits >= 3,
            "expected >= 3 overflow splits, got {}",
            report.overflow_splits
        );
        assert!(report.slide_count >= 6);

        let inv_raw = execute_doc_tool(
            "doc__pptx_inventory",
            &json!({ "path": report.output_path, "include_notes": true }),
            65_536,
        )
        .unwrap();
        let inv: Value = serde_json::from_str(&inv_raw).unwrap();
        assert_eq!(inv["qa"]["status"], "ok", "QA issues: {}", inv["qa"]);
        assert_eq!(inv["qa"]["overflowRiskCount"], 0);
        assert_eq!(inv["qa"]["manualBulletPrefixCount"], 0);

        // Every body bullet paragraph across split slides must stay >= 14pt
        for s in inv["slides"].as_array().unwrap() {
            for sh in s["shapes"].as_array().unwrap() {
                let name = sh["name"].as_str().unwrap_or("");
                if name == "Content Body" {
                    for p in sh["paragraphs"].as_array().unwrap() {
                        let sz = p["fontSizePt"].as_f64().unwrap_or(14.0);
                        assert!(sz >= 14.0, "font shrunk below 14pt: {sz}");
                        assert_eq!(p["bullet"], true);
                    }
                }
            }
        }

        let val_raw = execute_doc_tool(
            "doc__ooxml_validate",
            &json!({ "path": report.output_path }),
            16_384,
        )
        .unwrap();
        let val: Value = serde_json::from_str(&val_raw).unwrap();
        assert_eq!(val["valid"], true, "ooxml_validate failed: {val}");
        assert!(verify_files(&[report.output_path.to_string_lossy().to_string()]).is_empty());
    }

    #[test]
    fn generates_deterministic_quality_samples_covering_all_7_layouts_json_and_markdown() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let raw_samples_dir = manifest_dir.join("../../target/quality-samples/pptx");
        fs::create_dir_all(&raw_samples_dir).unwrap();
        let samples_dir = agent_mcp::canonicalize_safe(&raw_samples_dir).unwrap();

        // Render a crisp Vietnamese SVG chart asset in samples_dir for `image_with_caption`
        let chart_svg_path = samples_dir.join("vietnam_macro_chart.svg");
        let chart_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 960 600" width="960" height="600">
  <rect width="960" height="600" rx="20" fill="#EDF2FF"/>
  <rect x="36" y="36" width="888" height="528" rx="16" fill="#FFFFFF" stroke="#CBD5E1" stroke-width="3"/>
  <text x="72" y="92" font-family="Arial, sans-serif" font-size="28" font-weight="bold" fill="#0F172A">Tăng trưởng Xuất khẩu &amp; FDI Thực hiện (Tỷ USD, 2023–2026)</text>
  <line x1="96" y1="470" x2="864" y2="470" stroke="#94A3B8" stroke-width="2"/>
  <rect x="140" y="290" width="80" height="180" rx="6" fill="#1E2761"/>
  <rect x="232" y="360" width="80" height="110" rx="6" fill="#D97706"/>
  <rect x="360" y="250" width="80" height="220" rx="6" fill="#1E2761"/>
  <rect x="452" y="344" width="80" height="126" rx="6" fill="#D97706"/>
  <rect x="580" y="205" width="80" height="265" rx="6" fill="#1E2761"/>
  <rect x="672" y="326" width="80" height="144" rx="6" fill="#D97706"/>
  <text x="180" y="276" text-anchor="middle" font-family="Arial, sans-serif" font-size="20" font-weight="bold" fill="#1E2761">355</text>
  <text x="272" y="346" text-anchor="middle" font-family="Arial, sans-serif" font-size="20" font-weight="bold" fill="#D97706">23.2</text>
  <text x="400" y="236" text-anchor="middle" font-family="Arial, sans-serif" font-size="20" font-weight="bold" fill="#1E2761">405</text>
  <text x="492" y="330" text-anchor="middle" font-family="Arial, sans-serif" font-size="20" font-weight="bold" fill="#D97706">25.4</text>
  <text x="620" y="191" text-anchor="middle" font-family="Arial, sans-serif" font-size="20" font-weight="bold" fill="#1E2761">442</text>
  <text x="712" y="312" text-anchor="middle" font-family="Arial, sans-serif" font-size="20" font-weight="bold" fill="#D97706">27.8</text>
  <text x="226" y="506" text-anchor="middle" font-family="Arial, sans-serif" font-size="20" fill="#475569">2024</text>
  <text x="446" y="506" text-anchor="middle" font-family="Arial, sans-serif" font-size="20" fill="#475569">2025</text>
  <text x="666" y="506" text-anchor="middle" font-family="Arial, sans-serif" font-size="20" fill="#475569">2026</text>
  <rect x="640" y="118" width="22" height="22" rx="4" fill="#1E2761"/>
  <text x="672" y="136" font-family="Arial, sans-serif" font-size="18" fill="#0F172A">Xuất khẩu (Tỷ USD)</text>
  <rect x="640" y="152" width="22" height="22" rx="4" fill="#D97706"/>
  <text x="672" y="170" font-family="Arial, sans-serif" font-size="18" fill="#0F172A">FDI giải ngân (Tỷ USD)</text>
</svg>"##;
        fs::write(&chart_svg_path, chart_svg).unwrap();

        // Sample 1: Rich JSON Executive Strategy Deck covering ALL 7 layouts + speaker notes + Vietnamese diacritics
        let json_out = samples_dir.join("executive_macro_strategy_2027.pptx");
        let rep1 = execute_outline_to_pptx_tool(
            Some(&samples_dir),
            &json!({
                "output_path": "executive_macro_strategy_2027.pptx",
                "theme": "midnight_executive",
                "author": "Khối Phân tích Chiến lược & Vĩ mô",
                "footer": "Báo cáo Chiến lược Vĩ mô Việt Nam 2027",
                "slides": [
                    {
                        "layout": "title",
                        "kicker": "BÁO CÁO ĐIỀU HÀNH QUÝ 1/2027",
                        "title": "Triển vọng Kinh tế Vĩ mô & Chiến lược Phân bổ Tài sản 2027",
                        "subtitle": "Động lực xuất khẩu công nghệ, ổn định tỷ giá USD/VND và chu kỳ đầu tư hạ tầng trọng điểm",
                        "notes": "Mở đầu trong 90 giây: nhấn mạnh 3 trụ cột tăng trưởng GDP 6,8% và kỷ luật quản trị rủi ro tỷ giá."
                    },
                    {
                        "layout": "section",
                        "title": "Phần I — Bức tranh Vĩ mô & Động lực Tăng trưởng",
                        "subtitle": "Tổng hợp số liệu thương mại, dòng vốn FDI giải ngân và điều hành lãi suất liên ngân hàng",
                        "notes": "Chuyển sang Phần I: giải thích sự phân hóa giữa nhu cầu tiêu dùng nội địa và xuất khẩu điện tử."
                    },
                    {
                        "layout": "big_number",
                        "title": "Giải ngân FDI Đạt Mức Kỷ lục Nhiều Năm",
                        "big_number": "$27.8B",
                        "stat_label": "Vốn FDI thực hiện năm 2026 (+9,4% YoY)",
                        "caption": "Nguồn: Tổng cục Thống kê & Bộ Kế hoạch và Đầu tư (12/2026)",
                        "bullets": [
                            "**Công nghiệp chế biến & bán dẫn**: Chiếm 78,5% tổng vốn giải ngân mới tại Bắc Ninh, Hải Phòng và Bình Dương.",
                            "**Hạ tầng năng lượng sạch**: Các dự án điện khí LNG và lưới truyền tải 500kV đẩy nhanh tiến độ vận hành.",
                            "**Thặng dư thương mại**: Cán cân hàng hóa duy trì xuất siêu 24,6 tỷ USD, củng cố dự trữ ngoại hối."
                        ],
                        "notes": "Nhấn mạnh con số 27,8 tỷ USD là vốn giải ngân thực tế, không phải vốn đăng ký trên giấy."
                    },
                    {
                        "layout": "title_and_content",
                        "title": "Ba Trụ cột Điều hành Tiền tệ & Tỷ giá Năm 2027",
                        "callout_title": "Khuyến nghị Trọng tâm",
                        "callout": "Ưu tiên phòng vệ tỷ giá kỳ hạn 3–6 tháng cho các khoản vay USD đến hạn trong nửa đầu năm 2027.",
                        "bullets": [
                            "**Lãi suất điều hành ổn định**: Ngân hàng Nhà nước duy trì mặt bằng lãi suất OMO linh hoạt 4,00–4,25% nhằm hỗ trợ tín dụng sản xuất.",
                            "**Biên độ USD/VND kiểm soát**: Tỷ giá liên ngân hàng dao động quanh vùng 25.950–26.180 VND/USD với thanh khoản ngoại tệ dồi dào.",
                            "**Tăng trưởng tín dụng có chọn lọc**: Hướng dòng vốn 14–15% vào hạ tầng logistics, xuất khẩu chủ lực và chuyển đổi xanh.",
                            "**Kiểm soát lạm phát cơ bản**: CPI bình quân giữ ở mức 3,35%, thấp hơn mục tiêu trần 4,0–4,5% của Quốc hội."
                        ],
                        "notes": "Lưu ý hội đồng đầu tư về độ trễ 2 quý từ chu kỳ cắt giảm lãi suất của Fed sang chi phí vốn doanh nghiệp nội địa."
                    },
                    {
                        "layout": "two_column",
                        "title": "So sánh Kịch bản Cơ sở và Kịch bản Thận trọng",
                        "left_title": "Kịch bản Cơ sở (Xác suất 65%)",
                        "left_bullets": [
                            "GDP tăng trưởng **6,8% – 7,0%** nhờ đơn hàng điện tử và dệt may phục hồi 12%.",
                            "Fed hạ thêm 50 bps trong năm 2027, giảm áp lực lên chỉ số DXY dưới ngưỡng 102.",
                            "Giải ngân đầu tư công đạt trên **92% kế hoạch** tại các cao tốc Bắc – Nam và sân bay Long Thành."
                        ],
                        "right_title": "Kịch bản Thận trọng (Xác suất 35%)",
                        "right_bullets": [
                            "Giá dầu Brent bật tăng vượt **92 USD/thùng** do đứt gãy chuỗi cung ứng vận tải biển.",
                            "Thuế quan thương mại mới làm chậm tốc độ mở rộng đơn hàng xuất khẩu sang Bắc Mỹ.",
                            "Lãi suất huy động kỳ hạn 12 tháng nhích tăng 50–75 bps để giữ chênh lệch lãi suất VND–USD."
                        ],
                        "notes": "Dùng bảng so sánh 2 cột để chốt hạn mức phân bổ tiền mặt dự phòng tối thiểu 20%."
                    },
                    {
                        "layout": "table",
                        "title": "Bảng Tổng hợp Chỉ tiêu Kinh tế & Dự báo 2025–2027",
                        "headers": ["Chỉ tiêu Vĩ mô", "Thực hiện 2025", "Ước tính 2026", "Dự báo 2027F", "Đánh giá Xu hướng"],
                        "rows": [
                            ["Tăng trưởng GDP thực (%)", "6.42%", "6.75%", "6.90%", "Tăng tốc bền vững"],
                            ["Lạm phát CPI bình quân (%)", "3.58%", "3.35%", "3.45%", "Trong vùng mục tiêu"],
                            ["Kim ngạch xuất khẩu (Tỷ USD)", "405.2", "442.0", "478.5", "Động lực nhóm FDI"],
                            ["Tỷ giá USD/VND cuối kỳ", "25,480", "26,125", "26,250", "Biến động dưới 1,5%"],
                            ["Lãi suất huy động 12T (%)", "5.10%", "5.35%", "5.50%", "Ổn định vùng thấp"]
                        ],
                        "caption": "Nguồn: Tổng hợp từ GSO, NHNN, IMF World Economic Outlook (cập nhật tháng 12/2026).",
                        "notes": "Giải thích cột Dự báo 2027F dựa trên mô hình cân bằng tổng thể của Khối Phân tích."
                    },
                    {
                        "layout": "image_with_caption",
                        "title": "Đà Tăng trưởng Xuất khẩu & Giải ngân FDI Qua Các Năm",
                        "image_path": "vietnam_macro_chart.svg",
                        "caption": "Hình 1: Kim ngạch xuất khẩu và vốn FDI thực hiện giai đoạn 2024–2026 (Tỷ USD).",
                        "bullets": [
                            "**Tốc độ kép ấn tượng**: Xuất khẩu tăng thêm 87 tỷ USD chỉ sau 2 năm mở rộng nhà máy mới.",
                            "**Chất lượng dòng vốn**: Tỷ trọng công nghệ cao và linh kiện điện tử vượt mốc 44% tổng kim ngạch."
                        ],
                        "notes": "Chỉ vào cột năm 2026 trên biểu đồ để minh họa bước nhảy vọt từ 405 lên 442 tỷ USD."
                    },
                    {
                        "layout": "quote",
                        "title": "Nguyên tắc Quản trị Danh mục Đầu tư 2027",
                        "quote": "Kỷ luật phân bổ vốn và quản trị thanh khoản ngoại tệ trong giai đoạn chuyển giao chu kỳ lãi suất quan trọng hơn mọi nỗ lực dự đoán đỉnh đáy ngắn hạn.",
                        "attribution": "Ủy ban Chiến lược Đầu tư — Khuyến nghị Điều hành Năm 2027",
                        "notes": "Kết thúc bài trình bày và mở phiên thảo luận Q&A với Hội đồng Quản trị."
                    }
                ]
            }),
        )
        .unwrap();

        assert_eq!(rep1.slide_count, 8);
        assert_eq!(rep1.notes_count, 8);
        assert_eq!(rep1.table_count, 1);
        assert_eq!(rep1.image_count, 1);
        assert!(json_out.is_file());

        // Sample 2: Markdown Outline -> PPTX (Cherry Editorial theme, Vietnamese cultural & literary showcase)
        let md_outline = r#"---
title: Tuyển tập Thi ca & Mỹ học Mùa Xuân Đinh Mùi 2027
subtitle: Kết hợp chuẩn luật Đường thi thất ngôn bát cú và thiết kế trình chiếu hiện đại
author: Ban Biên tập Văn hóa & Nghệ thuật
footer: Chuyên đề Văn hóa Xuân Đinh Mùi 2027
theme: cherry_editorial
---

# Tuyển tập Thi ca & Mỹ học Mùa Xuân Đinh Mùi 2027
Kết hợp chuẩn luật Đường thi thất ngôn bát cú và thiết kế trình chiếu hiện đại

Notes: Giới thiệu mục tiêu chuyên đề: khắc phục triệt để lỗi trình bày thơ bằng gạch đầu dòng thô và sai vần luật.

## Phần I — Thi phẩm Xuân Đinh Mùi Chuẩn Luật [layout: section]
Đối chiếu niêm luật, vần bằng và phép đối trong hai câu thực – luận

Notes: Nhắc lại cấu trúc Đề - Thực - Luận - Kết của bài thất ngôn bát cú vần "ơi".

## Xuân Đinh Mùi Khai Bút [layout: quote]
> Xuân về rạng rỡ khắp muôn nơi, / Mai nở hiên nhà đón nắng khơi. / Gió quyện hương trầm bay trước ngõ, / Mây vờn sắc biếc rạng chân trời. / Trà thơm chén ngọc tình thêm ấm, / Rượu quý lời vàng nghĩa chẳng vơi. / Bút mở đầu năm tâm chí sáng, / An khang thịnh vượng phúc dâng đời.
> — Thi phẩm Thất ngôn bát cú vần bằng ("nơi - khơi - trời - vơi - đời")

Notes: Đọc chậm theo nhịp 4/3, làm nổi bật phép đối chỉnh ở cặp Thực (Gió quyện hương trầm / Mây vờn sắc biếc) và cặp Luận (Trà thơm chén ngọc / Rượu quý lời vàng).

## Phân tích Cấu trúc Niêm Luật & Phép Đối
### Cặp Thực & Cặp Luận
- **Câu 3 – 4 (Thực)**: Đối thanh và đối từ loại chuẩn xác giữa *Gió quyện hương trầm* và *Mây vờn sắc biếc*.
- **Câu 5 – 6 (Luận)**: Đối ý gắn kết gia phong và tri kỷ qua hình ảnh *Trà thơm chén ngọc* đối *Rượu quý lời vàng*.

### Vần & Nhịp Điệu
- **Độc vận âm "-ơi"**: Gieo vần bằng tại chữ thứ 7 các câu 1, 2, 4, 6, 8 (*nơi, khơi, trời, vơi, đời*), không lặp chữ cuối câu.
- **Luật bằng trắc**: Tuân thủ nghiêm ngặt luật nhị tứ lục phân minh và niêm giữa câu 1–8, 2–3, 4–5, 6–7.

Notes: Giải thích vì sao bản chuẩn phải kiểm tra kỹ không lặp từ ở vị trí gieo vần trước khi xuất slide.

## Bảng Đối chiếu Luật Bằng Trắc 8 Câu
| Cặp câu | Vị trí câu | Chữ thứ 2 - 4 - 6 | Chữ gieo vần (Chữ 7) | Vai trò bố cục |
| --- | --- | --- | --- | --- |
| Phá & Thừa đề | Câu 1 – 2 | Bằng - Trắc - Bằng / Trắc - Bằng - Trắc | nơi / khơi | Mở cảnh xuân & khí sắc đầu năm |
| Thực | Câu 3 – 4 | Trắc - Bằng - Trắc / Bằng - Trắc - Bằng | (ngõ) / trời | Tả cảnh hương trầm & mây biếc đối xứng |
| Luận | Câu 5 – 6 | Bằng - Trắc - Bằng / Trắc - Bằng - Trắc | (ấm) / vơi | Tả tình giao hảo trà thơm & rượu quý |
| Kết | Câu 7 – 8 | Trắc - Bằng - Trắc / Bằng - Trắc - Bằng | (sáng) / đời | Khai bút & chúc phúc an khang |

Notes: Đối chiếu trực tiếp từng chữ thứ 2, 4, 6 của 8 câu thơ để chứng minh tính chuẩn xác tuyệt đối.
"#;

        let md_out = samples_dir.join("xuan_dinh_mui_2027_showcase.pptx");
        let rep2 = execute_outline_to_pptx_tool(
            Some(&samples_dir),
            &json!({
                "output_path": "xuan_dinh_mui_2027_showcase.pptx",
                "markdown": md_outline
            }),
        )
        .unwrap();

        assert_eq!(rep2.slide_count, 5);
        assert_eq!(rep2.notes_count, 5);
        assert_eq!(rep2.table_count, 1);
        assert!(md_out.is_file());

        // Validate both quality samples with doc__ooxml_validate, doc__pptx_inventory, doc__extract_text, and verify_files
        for sample_path in [&json_out, &md_out] {
            let val: Value = serde_json::from_str(
                &execute_doc_tool("doc__ooxml_validate", &json!({ "path": sample_path }), 16_384)
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(val["valid"], true, "invalid OOXML for {:?}: {val}", sample_path);
            assert!(val["errors"].as_array().unwrap().is_empty());

            let inv: Value = serde_json::from_str(
                &execute_doc_tool(
                    "doc__pptx_inventory",
                    &json!({ "path": sample_path, "include_notes": true }),
                    65_536,
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(
                inv["qa"]["status"], "ok",
                "inventory QA failed for {:?}: {}",
                sample_path, inv["qa"]
            );
            assert_eq!(inv["qa"]["manualBulletPrefixCount"], 0);
            assert_eq!(inv["qa"]["unresolvedPlaceholderCount"], 0);
            assert_eq!(inv["qa"]["emptySlideCount"], 0);
            assert_eq!(inv["qa"]["isBulletOnlyDeck"], false);

            let ext: Value = serde_json::from_str(
                &execute_doc_tool("doc__extract_text", &json!({ "path": sample_path }), 32_768)
                    .unwrap(),
            )
            .unwrap();
            assert!(ext["total_chars"].as_u64().unwrap() > 400);

            let v_issues = verify_files(&[sample_path.to_string_lossy().to_string()]);
            assert!(
                v_issues.is_empty(),
                "verify_files failed for {:?}: {v_issues:?}",
                sample_path
            );
        }

        // Content & anti-regression assertions on generated samples
        let exec_ext: Value = serde_json::from_str(
            &execute_doc_tool("doc__extract_text", &json!({ "path": json_out }), 32_768).unwrap(),
        )
        .unwrap();
        let exec_text = exec_ext["content"].as_str().unwrap_or("");
        assert!(exec_text.contains("$27.8B"), "missing stat in exec deck");
        assert!(
            exec_text.contains("Tăng trưởng GDP thực"),
            "missing table cell in exec deck"
        );
        assert!(
            exec_text.contains("Kỷ luật phân bổ vốn và quản trị thanh khoản ngoại tệ"),
            "missing quote body in exec deck"
        );

        let md_ext: Value = serde_json::from_str(
            &execute_doc_tool("doc__extract_text", &json!({ "path": md_out }), 32_768).unwrap(),
        )
        .unwrap();
        let md_text = md_ext["content"].as_str().unwrap_or("");
        assert!(
            md_text.contains("Xuân về rạng rỡ khắp muôn nơi"),
            "missing poem opening verse in markdown deck: {md_text}"
        );
        assert!(
            md_text.contains("An khang thịnh vượng phúc dâng đời"),
            "missing poem closing verse in markdown deck: {md_text}"
        );

        let md_inv: Value = serde_json::from_str(
            &execute_doc_tool(
                "doc__pptx_inventory",
                &json!({ "path": md_out, "include_notes": true }),
                65_536,
            )
            .unwrap(),
        )
        .unwrap();
        let quote_slide_shapes = md_inv["slides"][2]["shapes"].as_array().unwrap();
        let quote_body_shape = quote_slide_shapes
            .iter()
            .find(|sh| sh["name"].as_str() == Some("Quote Body"))
            .expect("expected Quote Body shape on slide 3");
        let quote_paras = quote_body_shape["paragraphs"].as_array().unwrap();
        assert_eq!(
            quote_paras.len(),
            8,
            "expected 8 poem lines split on ` / `, got: {quote_paras:?}"
        );
        assert_ne!(
            quote_paras[0]["text"].as_str().unwrap_or(""),
            "Xuân Đinh Mùi Khai Bút"
        );
        assert!(
            quote_paras[0]["text"]
                .as_str()
                .unwrap_or("")
                .contains("Xuân về rạng rỡ khắp muôn nơi")
        );
    }

    #[test]
    fn pptx_patch_updates_adds_reorders_and_deletes_slides_real_file() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        let src = ws.join("deck.pptx");
        execute_outline_to_pptx_tool(
            Some(ws),
            &json!({
                "output_path": "deck.pptx",
                "theme": "ocean_teal",
                "title": "Old Deck Title",
                "subtitle": "FY2026 Review",
                "slides": [
                    { "layout": "title", "title": "Old Deck Title", "subtitle": "FY2026 Review" },
                    { "layout": "big_number", "title": "Revenue Growth", "big_number": "+28%", "stat_label": "YoY Enterprise ARR" },
                    { "layout": "title_and_content", "title": "Legacy Slide", "bullets": ["Point A", "Point B"] }
                ]
            }),
        )
        .unwrap();
        assert!(src.is_file());

        let patched_str = execute_pptx_patch_tool(
            Some(ws),
            &json!({
                "path": "deck.pptx",
                "output_path": "deck_v2.pptx",
                "replacements": { "Old Deck Title": "Enterprise AI Roadmap" },
                "update_slides": [{
                    "slide_index": 2,
                    "notes": "Highlight 28 percent recurring revenue expansion."
                }],
                "add_slides": [{
                    "layout": "quote",
                    "title": "Executive Takeaway",
                    "quote": "Execution speed compounds quarterly.",
                    "attribution": "Operations Lead"
                }],
                "delete_slides": [3],
                "reorder_slides": [1, 3, 2]
            }),
        )
        .unwrap();
        let res: Value = serde_json::from_str(&patched_str).unwrap();
        assert_eq!(res["ok"], true);
        assert_eq!(res["verified"], true);
        assert_eq!(res["slide_count"], 3);
        assert_eq!(res["slides_added"], 1);
        assert_eq!(res["slides_deleted"], 1);
        assert_eq!(res["reordered"], true);

        let patched = ws.join("deck_v2.pptx");
        assert!(verify_files(&[patched.to_string_lossy().to_string()]).is_empty());
        let inv_str = execute_doc_tool(
            "doc__pptx_inventory",
            &json!({ "path": patched.to_string_lossy(), "include_notes": true }),
            65_536,
        )
        .unwrap();
        let inv: Value = serde_json::from_str(&inv_str).unwrap();
        assert_eq!(inv["qa"]["status"], "ok");
        assert_eq!(inv["slideCount"], 3);
        let plain = crate::doc_tools::extract_pptx_plain_text(&patched).unwrap();
        assert!(plain.contains("Enterprise AI Roadmap"));
        assert!(!plain.contains("Old Deck Title"));
        assert!(plain.contains("Execution speed compounds quarterly."));

        // Reject placeholder in replacement
        let ph_err = execute_pptx_patch_tool(
            Some(ws),
            &json!({
                "path": "deck_v2.pptx",
                "replacements": { "FY2026 Review": "[TODO]" }
            }),
        )
        .unwrap_err();
        assert!(ph_err.contains("[TODO]") || ph_err.contains("placeholder"));
    }
}
