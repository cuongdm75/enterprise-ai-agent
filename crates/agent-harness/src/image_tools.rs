use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use agent_storage::normalize_absolute_path;
use agent_types::ToolSpec;
use resvg::tiny_skia::{Color, Pixmap, Transform};
use resvg::usvg::{self, FontdbResolver, Resolvers, fontdb};
use serde_json::{Value, json};

const MAX_SVG_BYTES: usize = 4 * 1024 * 1024;
const MIN_DIMENSION: u32 = 32;
const MAX_DIMENSION: u32 = 4096;
const DEFAULT_WIDTH: u32 = 1920;
const DEFAULT_HEIGHT: u32 = 1080;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

static SYSTEM_FONT_RESOLVER: OnceLock<FontdbResolver> = OnceLock::new();

fn system_font_resolver() -> &'static FontdbResolver {
    SYSTEM_FONT_RESOLVER.get_or_init(|| {
        FontdbResolver::new(|| {
            let mut db = fontdb::Database::new();
            db.load_system_fonts();
            configure_generic_font_families(&mut db);
            db
        })
    })
}

fn pick_first_font(db: &fontdb::Database, candidates: &[&'static str]) -> Option<&'static str> {
    for &name in candidates {
        let query = fontdb::Query {
            families: &[fontdb::Family::Name(name)],
            ..fontdb::Query::default()
        };
        if db.query(&query).is_some() {
            return Some(name);
        }
    }
    None
}

fn configure_generic_font_families(db: &mut fontdb::Database) {
    if let Some(sans) = pick_first_font(
        db,
        &[
            "Segoe UI",
            "Arial",
            "Tahoma",
            "Noto Sans",
            "DejaVu Sans",
            "Liberation Sans",
            "Helvetica",
        ],
    ) {
        db.set_sans_serif_family(sans);
    }
    if let Some(serif) = pick_first_font(
        db,
        &[
            "Times New Roman",
            "Georgia",
            "Cambria",
            "Noto Serif",
            "DejaVu Serif",
            "Liberation Serif",
        ],
    ) {
        db.set_serif_family(serif);
    }
    if let Some(mono) = pick_first_font(
        db,
        &[
            "Consolas",
            "Courier New",
            "Cascadia Mono",
            "DejaVu Sans Mono",
            "Liberation Mono",
        ],
    ) {
        db.set_monospace_family(mono);
    }
    if let Some(cursive) = pick_first_font(
        db,
        &[
            "Segoe Script",
            "Georgia",
            "Times New Roman",
            "Palatino Linotype",
            "Noto Serif",
            "DejaVu Serif",
        ],
    ) {
        db.set_cursive_family(cursive);
    }
    if let Some(fantasy) = pick_first_font(
        db,
        &[
            "Georgia",
            "Cambria",
            "Times New Roman",
            "Segoe UI",
            "Arial",
        ],
    ) {
        db.set_fantasy_family(fantasy);
    }
}

pub fn image_tool_specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "image__render_svg".to_string(),
        description: "Render an SVG string (or workspace .svg file) into a crisp PNG (or SVG) image inside the job workspace using system fonts (full Vietnamese Unicode support). Ideal for illustrated poem cards, Tết câu đối, posters, greeting cards, charts, infographics, and diagrams without external apps.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "svg": {
                    "type": "string",
                    "description": "Complete UTF-8 SVG markup (<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1920 1080\" width=\"1920\" height=\"1080\">...</svg>). Escape `&` as `&amp;`. Use system fonts like Times New Roman, Georgia, Segoe UI, Arial."
                },
                "svg_path": {
                    "type": "string",
                    "description": "Alternative to `svg`: path to an existing .svg file inside the workspace to rasterize."
                },
                "output_path": {
                    "type": "string",
                    "description": "Target output file path inside workspace (e.g. 'poem_2027.png' or '<workspace>/poster.png'). Supports .png (default) or .svg."
                },
                "save_svg_path": {
                    "type": "string",
                    "description": "Optional workspace path to also save the editable .svg source alongside the rendered PNG."
                },
                "width": {
                    "type": "integer",
                    "minimum": MIN_DIMENSION,
                    "maximum": MAX_DIMENSION,
                    "description": "Optional output pixel width (32..4096, e.g. 1920 for Full HD). Defaults to SVG width/viewBox."
                },
                "height": {
                    "type": "integer",
                    "minimum": MIN_DIMENSION,
                    "maximum": MAX_DIMENSION,
                    "description": "Optional output pixel height (32..4096, e.g. 1080 for Full HD). Defaults to SVG height/viewBox."
                },
                "scale": {
                    "type": "number",
                    "minimum": 0.25,
                    "maximum": 4.0,
                    "description": "Optional scale multiplier when explicit width/height are omitted (default: 1.0)."
                },
                "background": {
                    "type": "string",
                    "description": "Optional solid background hex color (e.g. '#8B0000' or '#FFF8E7') painted behind the SVG."
                }
            },
            "required": ["output_path"]
        }),
    }]
}

pub fn execute_image_tool(
    workspace: Option<&Path>,
    tool_name: &str,
    args: &Value,
) -> std::result::Result<String, String> {
    match tool_name {
        "image__render_svg" => execute_render_svg(workspace, args),
        other => Err(format!("unknown builtin image tool `{other}`")),
    }
}

fn resolve_workspace_write_path(
    workspace: &Path,
    raw_path: &str,
) -> std::result::Result<PathBuf, String> {
    fs::create_dir_all(workspace)
        .map_err(|e| format!("failed to access workspace `{}`: {e}", workspace.display()))?;
    let ws_canon = normalize_absolute_path(workspace)
        .map_err(|e| format!("failed to canonicalize workspace `{}`: {e}", workspace.display()))?;

    let candidate = Path::new(raw_path);
    let has_parent_dir = candidate
        .components()
        .any(|c| matches!(c, Component::ParentDir));
    let resolved = if candidate.is_absolute() {
        normalize_absolute_path(candidate)
    } else {
        normalize_absolute_path(&ws_canon.join(candidate))
    }
    .map_err(|e| format!("invalid workspace path `{raw_path}`: {e}"))?;

    if !resolved.starts_with(&ws_canon) {
        return Err(format!(
            "sandbox violation: path `{raw_path}` resolves to `{}` outside workspace `{}`",
            resolved.display(),
            ws_canon.display()
        ));
    }
    if has_parent_dir && !resolved.starts_with(&ws_canon) {
        return Err(format!(
            "sandbox violation: `..` traversal outside workspace `{}` is not permitted",
            ws_canon.display()
        ));
    }
    if resolved == ws_canon || resolved.is_dir() {
        return Err(format!(
            "target path `{}` must be a file inside workspace, not a directory",
            resolved.display()
        ));
    }
    if let Some(parent) = resolved.parent() {
        let parent_norm = normalize_absolute_path(parent)
            .map_err(|e| format!("invalid parent directory for `{}`: {e}", resolved.display()))?;
        if !parent_norm.starts_with(&ws_canon) {
            return Err(format!(
                "sandbox violation: parent directory `{}` escapes workspace `{}`",
                parent_norm.display(),
                ws_canon.display()
            ));
        }
        fs::create_dir_all(&parent_norm).map_err(|e| {
            format!(
                "failed to create parent directory `{}`: {e}",
                parent_norm.display()
            )
        })?;
    }
    Ok(resolved)
}

fn parse_hex_color(raw: &str) -> std::result::Result<Color, String> {
    let trimmed = raw.trim().trim_start_matches('#');
    let (r, g, b, a) = match trimmed.len() {
        3 => {
            let expand = |ch: char| -> std::result::Result<u8, String> {
                let v = ch
                    .to_digit(16)
                    .ok_or_else(|| format!("invalid hex color `#{trimmed}`"))? as u8;
                Ok((v << 4) | v)
            };
            let mut chars = trimmed.chars();
            let r = expand(chars.next().unwrap_or('0'))?;
            let g = expand(chars.next().unwrap_or('0'))?;
            let b = expand(chars.next().unwrap_or('0'))?;
            (r, g, b, 255u8)
        }
        6 => {
            let r = u8::from_str_radix(&trimmed[0..2], 16)
                .map_err(|_| format!("invalid hex color `#{trimmed}`"))?;
            let g = u8::from_str_radix(&trimmed[2..4], 16)
                .map_err(|_| format!("invalid hex color `#{trimmed}`"))?;
            let b = u8::from_str_radix(&trimmed[4..6], 16)
                .map_err(|_| format!("invalid hex color `#{trimmed}`"))?;
            (r, g, b, 255u8)
        }
        8 => {
            let r = u8::from_str_radix(&trimmed[0..2], 16)
                .map_err(|_| format!("invalid hex color `#{trimmed}`"))?;
            let g = u8::from_str_radix(&trimmed[2..4], 16)
                .map_err(|_| format!("invalid hex color `#{trimmed}`"))?;
            let b = u8::from_str_radix(&trimmed[4..6], 16)
                .map_err(|_| format!("invalid hex color `#{trimmed}`"))?;
            let a = u8::from_str_radix(&trimmed[6..8], 16)
                .map_err(|_| format!("invalid hex color `#{trimmed}`"))?;
            (r, g, b, a)
        }
        _ => {
            return Err(format!(
                "invalid `background` hex color `{raw}` (expected #RGB, #RRGGBB, or #RRGGBBAA)"
            ));
        }
    };
    Ok(Color::from_rgba8(r, g, b, a))
}

fn execute_render_svg(workspace: Option<&Path>, args: &Value) -> std::result::Result<String, String> {
    let ws = workspace
        .ok_or_else(|| "image__render_svg requires an active workspace directory".to_string())?;

    let raw_output = args
        .get("output_path")
        .or_else(|| args.get("path"))
        .or_else(|| args.get("output"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing `output_path` argument".to_string())?;

    let svg_text: String = if let Some(inline_svg) = args
        .get("svg")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if inline_svg.len() > MAX_SVG_BYTES {
            return Err(format!(
                "SVG markup exceeds maximum size of {MAX_SVG_BYTES} bytes (got {} bytes)",
                inline_svg.len()
            ));
        }
        inline_svg.to_string()
    } else if let Some(svg_path_raw) = args
        .get("svg_path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = Path::new(svg_path_raw);
        let resolved_in = if p.is_absolute() {
            normalize_absolute_path(p)
        } else {
            normalize_absolute_path(&ws.join(p))
        }
        .map_err(|e| format!("invalid `svg_path` `{svg_path_raw}`: {e}"))?;
        if !resolved_in.is_file() {
            return Err(format!("SVG file not found: `{}`", resolved_in.display()));
        }
        let meta = fs::metadata(&resolved_in)
            .map_err(|e| format!("failed to stat `{}`: {e}", resolved_in.display()))?;
        if meta.len() as usize > MAX_SVG_BYTES {
            return Err(format!(
                "SVG file `{}` exceeds maximum size of {MAX_SVG_BYTES} bytes",
                resolved_in.display()
            ));
        }
        fs::read_to_string(&resolved_in)
            .map_err(|e| format!("failed to read SVG file `{}`: {e}", resolved_in.display()))?
    } else {
        return Err("missing SVG input: provide either `svg` markup string or `svg_path`".to_string());
    };

    let output_with_ext = if Path::new(raw_output).extension().is_none() {
        format!("{raw_output}.png")
    } else {
        raw_output.to_string()
    };
    let resolved_output = resolve_workspace_write_path(ws, &output_with_ext)?;
    let ext = resolved_output
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "png".to_string());
    if ext != "png" && ext != "svg" {
        return Err(format!(
            "unsupported output extension `.{ext}` for `image__render_svg` (use `.png` or `.svg`)"
        ));
    }

    let bg_color = match args.get("background").and_then(|v| v.as_str()) {
        Some(bg) if !bg.trim().is_empty() => Some(parse_hex_color(bg)?),
        _ => None,
    };

    let req_width = args
        .get("width")
        .and_then(|v| v.as_u64())
        .map(|n| (n as u32).clamp(MIN_DIMENSION, MAX_DIMENSION));
    let req_height = args
        .get("height")
        .and_then(|v| v.as_u64())
        .map(|n| (n as u32).clamp(MIN_DIMENSION, MAX_DIMENSION));
    let scale = args
        .get("scale")
        .and_then(|v| v.as_f64())
        .filter(|s| s.is_finite() && *s > 0.0)
        .map(|s| s.clamp(0.25, 4.0))
        .unwrap_or(1.0);

    let mut opt = usvg::Options {
        font_family: if cfg!(windows) {
            "Segoe UI".to_string()
        } else {
            "DejaVu Sans".to_string()
        },
        ..usvg::Options::default()
    };
    if let Some(parent) = resolved_output.parent() {
        opt.resources_dir = Some(parent.to_path_buf());
    }
    let resolvers = Resolvers {
        font: system_font_resolver(),
        ..Resolvers::default()
    };

    let tree = usvg::Tree::from_str(&svg_text, &opt, &resolvers).map_err(|e| {
        format!(
            "Invalid SVG markup: {e}. Ensure valid XML (root <svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 W H\">, closed tags, quoted attributes, and `&` escaped as `&amp;`) and retry."
        )
    })?;

    let svg_warnings: Vec<String> =
        crate::domain_verifier::verify_svg(&resolved_output.to_string_lossy(), &svg_text)
            .into_iter()
            .map(|iss| iss.message)
            .collect();

    if ext == "svg" {
        fs::write(&resolved_output, svg_text.as_bytes())
            .map_err(|e| format!("failed to write SVG `{}`: {e}", resolved_output.display()))?;
        let intrinsic = tree.size();
        return Ok(json!({
            "ok": true,
            "path": resolved_output.to_string_lossy(),
            "format": "svg",
            "width": intrinsic.width().round() as u32,
            "height": intrinsic.height().round() as u32,
            "bytes_written": svg_text.len(),
            "warnings": svg_warnings,
        })
        .to_string());
    }

    let intrinsic = tree.size();
    let src_w = if intrinsic.width().is_finite() && intrinsic.width() > 0.0 {
        intrinsic.width()
    } else {
        DEFAULT_WIDTH as f32
    };
    let src_h = if intrinsic.height().is_finite() && intrinsic.height() > 0.0 {
        intrinsic.height()
    } else {
        DEFAULT_HEIGHT as f32
    };

    let (target_w, target_h) = match (req_width, req_height) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => {
            let h = ((w as f64) * (src_h as f64 / src_w as f64)).round() as u32;
            (w, h.clamp(MIN_DIMENSION, MAX_DIMENSION))
        }
        (None, Some(h)) => {
            let w = ((h as f64) * (src_w as f64 / src_h as f64)).round() as u32;
            (w.clamp(MIN_DIMENSION, MAX_DIMENSION), h)
        }
        (None, None) => {
            let w = ((src_w as f64) * scale).round() as u32;
            let h = ((src_h as f64) * scale).round() as u32;
            (
                w.clamp(MIN_DIMENSION, MAX_DIMENSION),
                h.clamp(MIN_DIMENSION, MAX_DIMENSION),
            )
        }
    };

    let mut pixmap = Pixmap::new(target_w, target_h).ok_or_else(|| {
        format!("failed to allocate {target_w}x{target_h} RGBA canvas for SVG rendering")
    })?;
    if let Some(bg) = bg_color {
        pixmap.fill(bg);
    }

    let sx = target_w as f32 / src_w;
    let sy = target_h as f32 / src_h;
    let uniform = sx.min(sy);
    let tx = (target_w as f32 - src_w * uniform) * 0.5;
    let ty = (target_h as f32 - src_h * uniform) * 0.5;
    let transform = Transform::from_row(uniform, 0.0, 0.0, uniform, tx, ty);

    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let png_bytes = pixmap
        .encode_png()
        .map_err(|e| format!("failed to encode rendered PNG: {e}"))?;
    if png_bytes.len() < PNG_MAGIC.len() || &png_bytes[..PNG_MAGIC.len()] != PNG_MAGIC {
        return Err("rendered output failed PNG header verification".to_string());
    }

    fs::write(&resolved_output, &png_bytes)
        .map_err(|e| format!("failed to write PNG `{}`: {e}", resolved_output.display()))?;

    let mut saved_svg: Option<String> = None;
    if let Some(svg_out_raw) = args
        .get("save_svg_path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let resolved_svg_out = resolve_workspace_write_path(ws, svg_out_raw)?;
        fs::write(&resolved_svg_out, svg_text.as_bytes()).map_err(|e| {
            format!(
                "failed to save sibling SVG `{}`: {e}",
                resolved_svg_out.display()
            )
        })?;
        saved_svg = Some(resolved_svg_out.to_string_lossy().to_string());
    }

    Ok(json!({
        "ok": true,
        "path": resolved_output.to_string_lossy(),
        "format": "png",
        "width": target_w,
        "height": target_h,
        "bytes_written": png_bytes.len(),
        "saved_svg_path": saved_svg,
        "warnings": svg_warnings,
    })
    .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn renders_vietnamese_poem_svg_to_full_hd_png() {
        let tmp = TempDir::new().unwrap();
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1920 1080" width="1920" height="1080">
  <rect width="1920" height="1080" fill="#7A0C12"/>
  <rect x="60" y="60" width="1800" height="960" rx="24" fill="none" stroke="#E8C26A" stroke-width="8"/>
  <text x="960" y="220" text-anchor="middle" font-family="Times New Roman, Georgia, serif" font-size="72" font-weight="bold" fill="#FCE39D">CHÚC MỪNG NĂM MỚI ĐINH MÙI 2027</text>
  <text x="960" y="380" text-anchor="middle" font-family="Times New Roman, Georgia, serif" font-size="44" fill="#FFF7E0">Xuân về rạng rỡ khắp muôn nơi</text>
  <text x="960" y="460" text-anchor="middle" font-family="Times New Roman, Georgia, serif" font-size="44" fill="#FFF7E0">Phúc lộc an khang đón vận thời</text>
</svg>"##;

        let out_str = execute_image_tool(
            Some(tmp.path()),
            "image__render_svg",
            &json!({
                "svg": svg,
                "output_path": "tho_tet_2027.png",
                "save_svg_path": "tho_tet_2027.svg"
            }),
        )
        .unwrap();

        let v: Value = serde_json::from_str(&out_str).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["width"], 1920);
        assert_eq!(v["height"], 1080);
        assert!(v["bytes_written"].as_u64().unwrap() > 1000);

        let png_path = tmp.path().join("tho_tet_2027.png");
        assert!(png_path.is_file());
        assert!(tmp.path().join("tho_tet_2027.svg").is_file());

        let decoder = png::Decoder::new(std::io::BufReader::new(fs::File::open(&png_path).unwrap()));
        let reader = decoder.read_info().unwrap();
        assert_eq!(reader.info().width, 1920);
        assert_eq!(reader.info().height, 1080);
    }

    #[test]
    fn rejects_malformed_svg_and_sandbox_escape() {
        let tmp = TempDir::new().unwrap();
        let err = execute_image_tool(
            Some(tmp.path()),
            "image__render_svg",
            &json!({
                "svg": "<svg><text>Unclosed",
                "output_path": "bad.png"
            }),
        )
        .unwrap_err();
        assert!(err.contains("Invalid SVG markup"), "got: {err}");

        let esc = execute_image_tool(
            Some(tmp.path()),
            "image__render_svg",
            &json!({
                "svg": "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 100 100'><rect width='100' height='100' fill='red'/></svg>",
                "output_path": "../escape.png"
            }),
        )
        .unwrap_err();
        assert!(esc.contains("sandbox violation"), "got: {esc}");
    }
}
