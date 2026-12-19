use std::fs::{self, File};
use std::io::{BufWriter, Read};
use std::path::Path;

use agent_llm::{ChatRequest, LlmProvider};
use agent_types::Message;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::verifier::{
    MAX_TEXT_VERIFY_BYTES, VerificationIssue, read_bounded_utf8,
    validate_binary_office_or_pdf_file,
};

const MAX_PNG_READ_BYTES: u64 = 16 * 1024 * 1024;

const CANVAS_W: u32 = 800;
const CANVAS_H: u32 = 600;
const MARGIN_X: u32 = 28;
const HEADER_H: u32 = 44;
const LINE_HEIGHT: u32 = 14;
const CHAR_ADVANCE: u32 = 7;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderedPreview {
    pub source_path: String,
    pub png_path: String,
    pub width: u32,
    pub height: u32,
    pub overflow_lines: usize,
    pub broken_tables: usize,
}

#[derive(Debug, Clone, Default)]
pub struct VisualVerifyOutcome {
    pub previews: Vec<RenderedPreview>,
    pub issues: Vec<VerificationIssue>,
}

/// Renders text/markdown/csv artifacts into 800x600 PNG previews inside `<workspace>/.previews/`
/// and performs deterministic layout checks + optional Vision LLM verification.
pub async fn verify_visual(
    workspace: &Path,
    touched_files: &[String],
    vision_llm: Option<&dyn LlmProvider>,
    vision_model_enabled: bool,
) -> VisualVerifyOutcome {
    let previews_dir = workspace.join(".previews");
    let mut unique = Vec::new();
    for p in touched_files {
        if !unique.contains(p) {
            unique.push(p.clone());
        }
    }
    let need_vision = vision_model_enabled && vision_llm.is_some();

    // Offload all synchronous filesystem I/O, document validation, PNG rendering, and base64
    // encoding onto Tokio's blocking pool so async LLM/MCP tasks are never stalled.
    let (mut outcome, vision_jobs) = match tokio::task::spawn_blocking(move || {
        let mut outcome = VisualVerifyOutcome::default();
        let mut vision_jobs: Vec<(String, String, String)> = Vec::new();

        if let Err(e) = fs::create_dir_all(&previews_dir) {
            tracing::warn!(error = %e, "failed to create .previews dir");
            return (outcome, vision_jobs);
        }

        for raw in unique {
            let path = Path::new(&raw);
            if !path.exists() || !path.is_file() {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if !matches!(
                ext.as_str(),
                "md" | "txt" | "csv" | "docx" | "xlsx" | "pptx" | "pdf"
            ) {
                continue;
            }

            let mut is_binary_summary = false;
            let content = if matches!(ext.as_str(), "docx" | "xlsx" | "pptx" | "pdf") {
                match validate_binary_office_or_pdf_file(&raw, &ext, path) {
                    Err(issue) => {
                        outcome.issues.push(issue);
                        continue;
                    }
                    Ok(Some(summary)) => {
                        is_binary_summary = true;
                        summary
                    }
                    Ok(None) => match read_bounded_utf8(path, MAX_TEXT_VERIFY_BYTES) {
                        Ok(Some(s)) => s,
                        _ => continue,
                    },
                }
            } else {
                match read_bounded_utf8(path, MAX_TEXT_VERIFY_BYTES) {
                    Ok(Some(s)) => s,
                    _ => continue,
                }
            };

            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("preview");
            let png_path = previews_dir.join(format!("{file_name}.png"));

            let layout = if is_binary_summary {
                LayoutAudit {
                    overflow_lines: 0,
                    broken_tables: 0,
                    messages: Vec::new(),
                }
            } else {
                inspect_layout(&content, &ext)
            };
            if let Err(e) = render_text_to_png(file_name, &content, &png_path) {
                outcome.issues.push(VerificationIssue {
                    file_path: raw.clone(),
                    message: format!("Visual preview render failed: {e}"),
                });
                continue;
            }

            // Verify the rendered PNG actually decodes cleanly.
            if let Err(e) = validate_png_file(&png_path) {
                outcome.issues.push(VerificationIssue {
                    file_path: raw.clone(),
                    message: format!("Rendered PNG preview is invalid: {e}"),
                });
                continue;
            }

            for msg in &layout.messages {
                outcome.issues.push(VerificationIssue {
                    file_path: raw.clone(),
                    message: msg.clone(),
                });
            }

            let preview = RenderedPreview {
                source_path: raw.clone(),
                png_path: png_path.to_string_lossy().to_string(),
                width: CANVAS_W,
                height: CANVAS_H,
                overflow_lines: layout.overflow_lines,
                broken_tables: layout.broken_tables,
            };

            if !is_binary_summary
                && need_vision
                && let Ok(bytes) = read_bounded_png(&png_path)
            {
                let b64 = BASE64.encode(&bytes);
                let file_name_owned = file_name.to_string();
                vision_jobs.push((raw, file_name_owned, b64));
            }

            outcome.previews.push(preview);
        }

        (outcome, vision_jobs)
    })
    .await
    {
        Ok(res) => res,
        Err(err) => {
            tracing::warn!(error = %err, "visual verifier blocking task failed");
            return VisualVerifyOutcome::default();
        }
    };

    // Run Vision LLM checks concurrently across all rendered previews.
    if !vision_jobs.is_empty()
        && let Some(llm) = vision_llm
    {
        let futs = vision_jobs.into_iter().map(|(raw, file_name, b64)| async move {
            let prompt = format!(
                "Inspect this rendered document preview PNG (`{file_name}`) for severe layout issues such as broken tables, overlapping text, or blank output. Reply strictly as JSON: {{\"pass\": true/false, \"issues\": [\"...\"]}}."
            );
            let res = llm
                .chat(ChatRequest {
                    messages: vec![Message::user_with_images(prompt, vec![b64])],
                    tools: Vec::new(),
                })
                .await;
            (raw, res)
        });
        for (raw, res) in futures::future::join_all(futs).await {
            match res {
                Ok(resp) => {
                    if let Some(vision_issues) = parse_vision_issues(&resp.content) {
                        for vi in vision_issues {
                            outcome.issues.push(VerificationIssue {
                                file_path: raw.clone(),
                                message: format!("Visual Verifier (Vision): {vi}"),
                            });
                        }
                    }
                }
                Err(e) => {
                    tracing::debug!(error = %e, "vision model check skipped/unsupported");
                }
            }
        }
    }

    outcome
}

struct LayoutAudit {
    overflow_lines: usize,
    broken_tables: usize,
    messages: Vec<String>,
}

fn inspect_layout(content: &str, ext: &str) -> LayoutAudit {
    let mut overflow_lines = 0usize;
    let mut broken_tables = 0usize;
    let mut messages = Vec::new();

    if content.trim().is_empty() {
        messages.push("Visual layout error: document is empty".to_string());
        return LayoutAudit {
            overflow_lines,
            broken_tables,
            messages,
        };
    }

    let max_cols_chars = ((CANVAS_W - 2 * MARGIN_X) / CHAR_ADVANCE) as usize;
    let mut expected_table_cols: Option<usize> = None;
    let mut in_fence = false;

    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            expected_table_cols = None;
            continue;
        }
        if in_fence {
            continue;
        }
        let has_unbreakable_overflow = trimmed
            .split_whitespace()
            .any(|tok| tok.chars().count() > max_cols_chars * 2);
        if has_unbreakable_overflow {
            overflow_lines += 1;
        }

        if ext != "csv" && trimmed.starts_with('|') {
            if !trimmed.ends_with('|') {
                broken_tables += 1;
                messages.push(format!(
                    "Visual layout error at line {}: unclosed Markdown table row `{}`",
                    idx + 1,
                    trimmed
                ));
                continue;
            }
            let cols = trimmed.trim_matches('|').split('|').count();
            match expected_table_cols {
                None => expected_table_cols = Some(cols),
                Some(exp) if cols != exp => {
                    broken_tables += 1;
                    messages.push(format!(
                        "Visual layout error at line {}: broken table column count (expected {exp}, found {cols})",
                        idx + 1
                    ));
                }
                _ => {}
            }
        } else {
            expected_table_cols = None;
        }
    }

    if in_fence {
        messages.push("Visual layout error: unclosed code fence ```".to_string());
    }

    LayoutAudit {
        overflow_lines,
        broken_tables,
        messages,
    }
}

fn parse_vision_issues(raw: &str) -> Option<Vec<String>> {
    let trimmed = raw.trim();
    let json_slice = if let (Some(s), Some(e)) = (trimmed.find('{'), trimmed.rfind('}')) {
        &trimmed[s..=e]
    } else {
        return None;
    };
    let val: Value = serde_json::from_str(json_slice).ok()?;
    let pass = val.get("pass").and_then(|v| v.as_bool()).unwrap_or(true);
    if pass {
        return None;
    }
    let issues: Vec<String> = val
        .get("issues")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_else(|| vec!["Vision model flagged layout issue".to_string()]);
    if issues.is_empty() {
        None
    } else {
        Some(issues)
    }
}

fn read_bounded_png(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    let len = meta.len();
    if len > MAX_PNG_READ_BYTES {
        tracing::warn!(
            path = %path.display(),
            bytes = len,
            cap = MAX_PNG_READ_BYTES,
            "PNG preview exceeds 16 MiB cap; skipping read"
        );
        return Err(format!("PNG exceeds {} bytes cap", MAX_PNG_READ_BYTES));
    }
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(MAX_PNG_READ_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}

fn validate_png_file(path: &Path) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > MAX_PNG_READ_BYTES {
        return Err(format!("PNG exceeds {} bytes cap", MAX_PNG_READ_BYTES));
    }
    let file = File::open(path).map_err(|e| e.to_string())?;
    let decoder = png::Decoder::new(std::io::BufReader::new(file.take(MAX_PNG_READ_BYTES)));
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; reader.output_buffer_size().unwrap_or(0)];
    reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn render_text_to_png(title: &str, content: &str, out_path: &Path) -> Result<(), String> {
    let mut img = vec![255u8; (CANVAS_W * CANVAS_H * 3) as usize];

    // Top header bar (slate blue #0f172a)
    fill_rect(&mut img, 0, 0, CANVAS_W, HEADER_H, [15, 23, 42]);
    // Outer page border
    draw_hline(
        &mut img,
        MARGIN_X - 8,
        CANVAS_W - MARGIN_X + 8,
        HEADER_H + 8,
        [226, 232, 240],
    );

    draw_text(
        &mut img,
        MARGIN_X,
        16,
        &fold_ascii(title),
        [255, 255, 255],
        2,
    );

    let max_chars = ((CANVAS_W - 2 * MARGIN_X) / CHAR_ADVANCE) as usize;
    let max_lines = ((CANVAS_H - HEADER_H - 36) / LINE_HEIGHT) as usize;
    let mut y = HEADER_H + 18;

    for raw_line in content.lines().take(max_lines) {
        let ascii = fold_ascii(raw_line);
        if ascii.trim().starts_with('|') {
            fill_rect(
                &mut img,
                MARGIN_X - 4,
                y - 2,
                CANVAS_W - 2 * MARGIN_X + 8,
                LINE_HEIGHT,
                [248, 250, 252],
            );
        }
        let color = if ascii.trim_start().starts_with('#') {
            [37, 99, 235]
        } else {
            [30, 41, 59]
        };
        let clipped: String = ascii.chars().take(max_chars).collect();
        draw_text(&mut img, MARGIN_X, y, &clipped, color, 1);
        y += LINE_HEIGHT;
    }

    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let file = File::create(out_path).map_err(|e| e.to_string())?;
    let w = BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, CANVAS_W, CANVAS_H);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&img).map_err(|e| e.to_string())?;
    Ok(())
}

fn fill_rect(img: &mut [u8], x: u32, y: u32, w: u32, h: u32, rgb: [u8; 3]) {
    let x_end = (x + w).min(CANVAS_W);
    let y_end = (y + h).min(CANVAS_H);
    for py in y..y_end {
        for px in x..x_end {
            let idx = ((py * CANVAS_W + px) * 3) as usize;
            img[idx..idx + 3].copy_from_slice(&rgb);
        }
    }
}

fn draw_hline(img: &mut [u8], x0: u32, x1: u32, y: u32, rgb: [u8; 3]) {
    if y >= CANVAS_H {
        return;
    }
    for px in x0.min(CANVAS_W)..x1.min(CANVAS_W) {
        let idx = ((y * CANVAS_W + px) * 3) as usize;
        img[idx..idx + 3].copy_from_slice(&rgb);
    }
}

fn draw_text(img: &mut [u8], start_x: u32, start_y: u32, text: &str, rgb: [u8; 3], scale: u32) {
    let mut cursor_x = start_x;
    for ch in text.chars() {
        if cursor_x + 6 * scale >= CANVAS_W {
            break;
        }
        let glyph = glyph_5x7(ch);
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5u32 {
                if (bits >> (4 - col)) & 1 == 1 {
                    fill_rect(
                        img,
                        cursor_x + col * scale,
                        start_y + (row as u32) * scale,
                        scale,
                        scale,
                        rgb,
                    );
                }
            }
        }
        cursor_x += 6 * scale + if scale == 1 { 1 } else { 2 };
    }
}

fn fold_ascii(input: &str) -> String {
    input
        .chars()
        .map(|c| match c {
            'à' | 'á' | 'ạ' | 'ả' | 'ã' | 'â' | 'ầ' | 'ấ' | 'ậ' | 'ẩ' | 'ẫ' | 'ă' | 'ằ' | 'ắ'
            | 'ặ' | 'ẳ' | 'ẵ' => 'a',
            'À' | 'Á' | 'Ạ' | 'Ả' | 'Ã' | 'Â' | 'Ầ' | 'Ấ' | 'Ậ' | 'Ẩ' | 'Ẫ' | 'Ă' | 'Ằ' | 'Ắ'
            | 'Ặ' | 'Ẳ' | 'Ẵ' => 'A',
            'è' | 'é' | 'ẹ' | 'ẻ' | 'ẽ' | 'ê' | 'ề' | 'ế' | 'ệ' | 'ể' | 'ễ' => {
                'e'
            }
            'È' | 'É' | 'Ẹ' | 'Ẻ' | 'Ẽ' | 'Ê' | 'Ề' | 'Ế' | 'Ệ' | 'Ể' | 'Ễ' => {
                'E'
            }
            'ì' | 'í' | 'ị' | 'ỉ' | 'ĩ' => 'i',
            'Ì' | 'Í' | 'Ị' | 'Ỉ' | 'Ĩ' => 'I',
            'ò' | 'ó' | 'ọ' | 'ỏ' | 'õ' | 'ô' | 'ồ' | 'ố' | 'ộ' | 'ổ' | 'ỗ' | 'ơ' | 'ờ' | 'ớ'
            | 'ợ' | 'ở' | 'ỡ' => 'o',
            'Ò' | 'Ó' | 'Ọ' | 'Ỏ' | 'Õ' | 'Ô' | 'Ồ' | 'Ố' | 'Ộ' | 'Ổ' | 'Ỗ' | 'Ơ' | 'Ờ' | 'Ớ'
            | 'Ợ' | 'Ở' | 'Ỡ' => 'O',
            'ù' | 'ú' | 'ụ' | 'ủ' | 'ũ' | 'ư' | 'ừ' | 'ứ' | 'ự' | 'ử' | 'ữ' => {
                'u'
            }
            'Ù' | 'Ú' | 'Ụ' | 'Ủ' | 'Ũ' | 'Ư' | 'Ừ' | 'Ứ' | 'Ự' | 'Ử' | 'Ữ' => {
                'U'
            }
            'ỳ' | 'ý' | 'ỵ' | 'ỷ' | 'ỹ' => 'y',
            'Ỳ' | 'Ý' | 'Ỵ' | 'Ỷ' | 'Ỹ' => 'Y',
            'đ' => 'd',
            'Đ' => 'D',
            '–' | '—' => '-',
            c if c.is_ascii() => c,
            _ => '?',
        })
        .collect()
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x08],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        ';' => [0x00, 0x0C, 0x0C, 0x00, 0x04, 0x04, 0x08],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '#' => [0x0A, 0x0A, 0x1F, 0x0A, 0x1F, 0x0A, 0x0A],
        '*' => [0x00, 0x15, 0x0E, 0x1F, 0x0E, 0x15, 0x00],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        ' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        _ => [0x00, 0x0E, 0x0A, 0x0A, 0x0A, 0x0E, 0x00],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_markdown_prose_and_fenced_pipes_do_not_false_positive() {
        let long_para = "Đây là một đoạn văn bản tiếng Việt hoàn toàn bình thường dài hơn hai trăm mười hai ký tự để kiểm tra rằng visual verifier không báo lỗi tràn trang giả mạo khi người dùng viết báo cáo dài trong file Markdown.";
        let doc = format!(
            "# Report\n\n{long_para}\n\n```bash\n| grep foo\necho ok\n```\n"
        );
        let audit = inspect_layout(&doc, "md");
        assert!(
            audit.messages.is_empty(),
            "unexpected layout issues: {:?}",
            audit.messages
        );
    }
}
