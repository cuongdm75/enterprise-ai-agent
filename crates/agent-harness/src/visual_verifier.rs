use std::fs::{self, File};
use std::io::{BufWriter, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use agent_llm::{ChatRequest, LlmProvider};
use agent_types::Message;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use resvg::tiny_skia::{Color, Pixmap, Transform};
use resvg::usvg::{self, FontdbResolver, Resolvers, fontdb};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::verifier::{
    MAX_TEXT_VERIFY_BYTES, VerificationIssue, read_bounded_utf8,
    validate_binary_office_or_pdf_file,
};

const MAX_PNG_READ_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CONCURRENT_VISION_CHECKS: usize = 2;
const MAX_SVG_READ_BYTES: u64 = 16 * 1024 * 1024;
const SVG_MIN_DIM: u32 = 32;
const SVG_MAX_DIM: u32 = 2400;
const SVG_DEFAULT_DIM: f32 = 1200.0;
const CLI_RENDER_TIMEOUT: Duration = Duration::from_secs(30);
const CAD_FONT_FALLBACK: &str = "Arial,Segoe UI,Noto Sans,DejaVu Sans";
const PDF_RENDER_DPI: u32 = 150;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const CANVAS_W: u32 = 800;
const CANVAS_H: u32 = 600;
const MARGIN_X: u32 = 28;
const HEADER_H: u32 = 44;
const LINE_HEIGHT: u32 = 14;
const CHAR_ADVANCE: u32 = 7;

static SVG_FONT_RESOLVER: OnceLock<FontdbResolver> = OnceLock::new();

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
    pub warnings: Vec<String>,
}

struct VisionJob {
    raw_path: String,
    prompt: String,
    b64_png: String,
}

#[derive(Clone, Copy)]
enum CliLookup {
    Auto,
    #[cfg(test)]
    Disabled,
}

/// Renders text/markdown/csv/office/pdf/cad/svg/png artifacts into PNG previews inside
/// `<workspace>/.previews/` (or validates `.png` directly) and performs deterministic layout
/// checks + optional Vision LLM verification.
pub async fn verify_visual(
    workspace: &Path,
    touched_files: &[String],
    vision_llm: Option<&dyn LlmProvider>,
    vision_model_enabled: bool,
) -> VisualVerifyOutcome {
    verify_visual_with_apps_dir(workspace, None, touched_files, vision_llm, vision_model_enabled)
        .await
}

/// Same as [`verify_visual`], with an optional explicit `apps_dir` override for locating
/// `cadcraft-cli` and `pdfcraft-cli`.
pub async fn verify_visual_with_apps_dir(
    workspace: &Path,
    apps_dir: Option<&Path>,
    touched_files: &[String],
    vision_llm: Option<&dyn LlmProvider>,
    vision_model_enabled: bool,
) -> VisualVerifyOutcome {
    verify_visual_inner(
        workspace,
        apps_dir,
        touched_files,
        vision_llm,
        vision_model_enabled,
        CliLookup::Auto,
    )
    .await
}

async fn verify_visual_inner(
    workspace: &Path,
    apps_dir: Option<&Path>,
    touched_files: &[String],
    vision_llm: Option<&dyn LlmProvider>,
    vision_model_enabled: bool,
    cli_lookup: CliLookup,
) -> VisualVerifyOutcome {
    let previews_dir = workspace.join(".previews");
    let mut unique = Vec::new();
    for p in touched_files {
        if !unique.contains(p) {
            unique.push(p.clone());
        }
    }
    let need_vision = vision_model_enabled && vision_llm.is_some();

    let mut outcome = VisualVerifyOutcome::default();
    let mut vision_jobs: Vec<VisionJob> = Vec::new();

    if let Err(e) = tokio::fs::create_dir_all(&previews_dir).await {
        tracing::warn!(error = %e, "failed to create .previews dir");
        return outcome;
    }

    let cad_cli: Option<PathBuf> = match cli_lookup {
        CliLookup::Auto => {
            let needs_cad = unique.iter().any(|p| {
                matches!(
                    file_ext_lower(Path::new(p)).as_str(),
                    "dwg" | "dxf" | "svg"
                )
            });
            if needs_cad {
                find_craft_cli(apps_dir, workspace, "cad", &platform_cli_name("cadcraft-cli"))
            } else {
                None
            }
        }
        #[cfg(test)]
        CliLookup::Disabled => None,
    };

    let pdf_cli: Option<PathBuf> = match cli_lookup {
        CliLookup::Auto => {
            let needs_pdf = unique
                .iter()
                .any(|p| file_ext_lower(Path::new(p)) == "pdf");
            if needs_pdf {
                find_craft_cli(apps_dir, workspace, "pdf", &platform_cli_name("pdfcraft-cli"))
            } else {
                None
            }
        }
        #[cfg(test)]
        CliLookup::Disabled => None,
    };

    for raw in unique {
        let path = Path::new(&raw);
        if !path.exists() || !path.is_file() {
            continue;
        }
        let ext = file_ext_lower(path);
        if !matches!(
            ext.as_str(),
            "md" | "txt" | "csv" | "docx" | "xlsx" | "pptx" | "pdf" | "dwg" | "dxf" | "svg" | "png"
        ) {
            continue;
        }

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("preview")
            .to_string();
        let png_path = previews_dir.join(preview_png_filename(workspace, path, &file_name));

        match ext.as_str() {
            "png" => {
                let p = path.to_path_buf();
                let raw_clone = raw.clone();
                let res = tokio::task::spawn_blocking(move || {
                    let (w, h) = validate_png_file(&p)?;
                    let b64 = if need_vision {
                        read_bounded_png(&p).ok().map(|b| BASE64.encode(&b))
                    } else {
                        None
                    };
                    Ok::<_, String>((w, h, b64))
                })
                .await;

                match res {
                    Ok(Ok((width, height, b64_opt))) => {
                        outcome.previews.push(RenderedPreview {
                            source_path: raw.clone(),
                            png_path: raw.clone(),
                            width,
                            height,
                            overflow_lines: 0,
                            broken_tables: 0,
                        });
                        if let Some(b64_png) = b64_opt {
                            vision_jobs.push(VisionJob {
                                raw_path: raw_clone,
                                prompt: image_vision_prompt(&file_name),
                                b64_png,
                            });
                        }
                    }
                    Ok(Err(e)) => {
                        outcome.issues.push(VerificationIssue {
                            file_path: raw,
                            message: format!("PNG image validation failed: {e}"),
                        });
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "png validation blocking task failed");
                    }
                }
            }
            "svg" => {
                let src_path = path.to_path_buf();
                let out_png = png_path.clone();
                let raw_check = raw.clone();
                let ext_check = ext.clone();
                let prep = tokio::task::spawn_blocking(move || {
                    if let Err(issue) =
                        validate_binary_office_or_pdf_file(&raw_check, &ext_check, &src_path)
                    {
                        return Err(Some(issue));
                    }
                    let svg_text = match read_bounded_utf8(&src_path, MAX_SVG_READ_BYTES) {
                        Ok(Some(s)) => s,
                        Ok(None) => {
                            return Err(Some(VerificationIssue {
                                file_path: raw_check,
                                message: "SVG file exceeds size cap or is not valid UTF-8"
                                    .to_string(),
                            }));
                        }
                        Err(e) => {
                            return Err(Some(VerificationIssue {
                                file_path: raw_check,
                                message: format!("Failed to read SVG file: {e}"),
                            }));
                        }
                    };
                    match render_svg_to_png(&svg_text, &src_path, &out_png) {
                        Ok(_) => Ok(Ok(())),
                        Err(e) => Ok(Err(e)),
                    }
                })
                .await;

                let resvg_ok = match prep {
                    Ok(Err(Some(issue))) => {
                        outcome.issues.push(issue);
                        continue;
                    }
                    Ok(Err(None)) => continue,
                    Ok(Ok(Ok(()))) => true,
                    Ok(Ok(Err(resvg_err))) => {
                        if let Some(ref cli) = cad_cli {
                            tracing::debug!(error = %resvg_err, path = %raw, "resvg render failed; falling back to cadcraft-cli convert");
                            match render_svg_via_cad_cli(cli, path, &png_path).await {
                                Ok(()) => true,
                                Err(cli_err) => {
                                    outcome.issues.push(VerificationIssue {
                                        file_path: raw,
                                        message: format!(
                                            "Visual preview render failed for SVG (resvg: {resvg_err}; cadcraft-cli: {cli_err})"
                                        ),
                                    });
                                    continue;
                                }
                            }
                        } else {
                            outcome.issues.push(VerificationIssue {
                                file_path: raw,
                                message: format!("Visual preview render failed for SVG: {resvg_err}"),
                            });
                            continue;
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "svg render blocking task failed");
                        continue;
                    }
                };
                if !resvg_ok {
                    continue;
                }

                finalize_rendered_preview(
                    &raw,
                    &file_name,
                    &png_path,
                    need_vision,
                    svg_vision_prompt(&file_name),
                    &mut outcome,
                    &mut vision_jobs,
                )
                .await;
            }
            "dwg" | "dxf" => {
                let src_path = path.to_path_buf();
                let raw_check = raw.clone();
                let ext_check = ext.clone();
                let check = tokio::task::spawn_blocking(move || {
                    validate_binary_office_or_pdf_file(&raw_check, &ext_check, &src_path)
                })
                .await;
                match check {
                    Ok(Err(issue)) => {
                        outcome.issues.push(issue);
                        continue;
                    }
                    Ok(Ok(_)) => {}
                    Err(e) => {
                        tracing::warn!(error = %e, "cad validation blocking task failed");
                        continue;
                    }
                }

                let Some(ref cli) = cad_cli else {
                    tracing::debug!(
                        path = %raw,
                        "cadcraft-cli not found; gracefully skipping CAD visual preview"
                    );
                    continue;
                };

                if let Err(e) = render_cad_to_png(cli, path, &png_path).await {
                    outcome.issues.push(VerificationIssue {
                        file_path: raw,
                        message: format!("CAD visual preview render failed: {e}"),
                    });
                    continue;
                }

                finalize_rendered_preview(
                    &raw,
                    &file_name,
                    &png_path,
                    need_vision,
                    cad_vision_prompt(&file_name),
                    &mut outcome,
                    &mut vision_jobs,
                )
                .await;
            }
            "pdf" => {
                let src_path = path.to_path_buf();
                let raw_check = raw.clone();
                let ext_check = ext.clone();
                let check = tokio::task::spawn_blocking(move || {
                    validate_binary_office_or_pdf_file(&raw_check, &ext_check, &src_path)
                })
                .await;
                let summary = match check {
                    Ok(Err(issue)) => {
                        outcome.issues.push(issue);
                        continue;
                    }
                    Ok(Ok(Some(s))) => s,
                    Ok(Ok(None)) => continue,
                    Err(e) => {
                        tracing::warn!(error = %e, "pdf validation blocking task failed");
                        continue;
                    }
                };

                if let Some(ref cli) = pdf_cli {
                    if let Err(e) = render_pdf_page1_to_png(cli, path, &png_path).await {
                        outcome.issues.push(VerificationIssue {
                            file_path: raw,
                            message: format!("PDF page-1 preview render failed: {e}"),
                        });
                        continue;
                    }
                    finalize_rendered_preview(
                        &raw,
                        &file_name,
                        &png_path,
                        need_vision,
                        pdf_vision_prompt(&file_name),
                        &mut outcome,
                        &mut vision_jobs,
                    )
                    .await;
                } else {
                    // Fallback to ASCII glyph_5x7 summary ONLY when pdfcraft-cli is unavailable.
                    let out_png = png_path.clone();
                    let name_clone = file_name.clone();
                    let raw_clone = raw.clone();
                    let res = tokio::task::spawn_blocking(move || {
                        render_text_to_png(&name_clone, &summary, &out_png)?;
                        validate_png_file(&out_png)
                    })
                    .await;
                    match res {
                        Ok(Ok((width, height))) => {
                            outcome.previews.push(RenderedPreview {
                                source_path: raw_clone,
                                png_path: png_path.to_string_lossy().to_string(),
                                width,
                                height,
                                overflow_lines: 0,
                                broken_tables: 0,
                            });
                        }
                        Ok(Err(e)) => {
                            outcome.issues.push(VerificationIssue {
                                file_path: raw_clone,
                                message: format!("Visual preview render failed: {e}"),
                            });
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "pdf summary render blocking task failed");
                        }
                    }
                }
            }
            _ => {
                // md, txt, csv, docx, xlsx, pptx
                let src_path = path.to_path_buf();
                let out_png = png_path.clone();
                let raw_clone = raw.clone();
                let ext_clone = ext.clone();
                let name_clone = file_name.clone();
                let res = tokio::task::spawn_blocking(move || {
                    let mut is_binary_summary = false;
                    let content = if matches!(ext_clone.as_str(), "docx" | "xlsx" | "pptx") {
                        match validate_binary_office_or_pdf_file(&raw_clone, &ext_clone, &src_path)
                        {
                            Err(issue) => return Err(Some(issue)),
                            Ok(Some(summary)) => {
                                is_binary_summary = true;
                                summary
                            }
                            Ok(None) => match read_bounded_utf8(&src_path, MAX_TEXT_VERIFY_BYTES) {
                                Ok(Some(s)) => s,
                                _ => return Err(None),
                            },
                        }
                    } else {
                        match read_bounded_utf8(&src_path, MAX_TEXT_VERIFY_BYTES) {
                            Ok(Some(s)) => s,
                            _ => return Err(None),
                        }
                    };

                    let layout = if is_binary_summary {
                        LayoutAudit {
                            overflow_lines: 0,
                            broken_tables: 0,
                            messages: Vec::new(),
                        }
                    } else {
                        inspect_layout(&content, &ext_clone)
                    };
                    if let Err(e) = render_text_to_png(&name_clone, &content, &out_png) {
                        return Err(Some(VerificationIssue {
                            file_path: raw_clone,
                            message: format!("Visual preview render failed: {e}"),
                        }));
                    }

                    let (width, height) = match validate_png_file(&out_png) {
                        Ok(dims) => dims,
                        Err(e) => {
                            return Err(Some(VerificationIssue {
                                file_path: raw_clone,
                                message: format!("Rendered PNG preview is invalid: {e}"),
                            }));
                        }
                    };

                    let b64 = if !is_binary_summary && need_vision {
                        read_bounded_png(&out_png).ok().map(|b| BASE64.encode(&b))
                    } else {
                        None
                    };
                    Ok((layout, width, height, b64))
                })
                .await;

                match res {
                    Ok(Err(Some(issue))) => outcome.issues.push(issue),
                    Ok(Err(None)) => continue,
                    Ok(Ok((layout, width, height, b64_opt))) => {
                        for msg in &layout.messages {
                            outcome.issues.push(VerificationIssue {
                                file_path: raw.clone(),
                                message: msg.clone(),
                            });
                        }
                        outcome.previews.push(RenderedPreview {
                            source_path: raw.clone(),
                            png_path: png_path.to_string_lossy().to_string(),
                            width,
                            height,
                            overflow_lines: layout.overflow_lines,
                            broken_tables: layout.broken_tables,
                        });
                        if let Some(b64_png) = b64_opt {
                            vision_jobs.push(VisionJob {
                                raw_path: raw,
                                prompt: document_vision_prompt(&file_name),
                                b64_png,
                            });
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "visual verifier blocking task failed");
                    }
                }
            }
        }
    }

    // Run Vision LLM checks with bounded concurrency, dropping each b64_png promptly after send.
    if !vision_jobs.is_empty()
        && let Some(llm) = vision_llm
    {
        let sem = tokio::sync::Semaphore::new(MAX_CONCURRENT_VISION_CHECKS);
        let futs = vision_jobs.into_iter().map(|job| {
            let sem_ref = &sem;
            async move {
                let _permit = sem_ref.acquire().await.ok();
                let VisionJob {
                    raw_path,
                    prompt,
                    b64_png,
                } = job;
                let res = llm
                    .chat(ChatRequest {
                        messages: vec![Message::user_with_images(prompt, vec![b64_png])],
                        tools: Vec::new(),
                    })
                    .await;
                (raw_path, res)
            }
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
                    tracing::warn!(
                        file = %raw,
                        error = %e,
                        "vision model check failed (non-fatal warning)"
                    );
                    outcome.warnings.push(format!(
                        "Visual Verifier (Vision) warning for `{raw}`: {e}"
                    ));
                }
            }
        }
    }

    outcome
}

fn preview_png_filename(workspace: &Path, path: &Path, file_name: &str) -> String {
    let rel = path.strip_prefix(workspace).unwrap_or(path);
    let normalized = rel.to_string_lossy().replace('\\', "/");
    let hash = blake3::hash(normalized.as_bytes()).to_hex();
    let short_hash = &hash.as_str()[..8];
    format!("{short_hash}_{file_name}.png")
}

fn file_ext_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default()
}

fn platform_cli_name(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_string()
    }
}

fn document_vision_prompt(file_name: &str) -> String {
    format!(
        "Inspect this rendered document preview PNG (`{file_name}`) for severe layout issues such as broken tables, overlapping text, or blank output. Reply strictly as JSON: {{\"pass\": true/false, \"issues\": [\"...\"]}}."
    )
}

fn cad_vision_prompt(file_name: &str) -> String {
    format!(
        "Inspect this rendered monochrome CAD drawing preview PNG (`{file_name}`) for defects: text overlap, stray entities, blank canvas, unreadable annotations, missing or disconnected geometry, or clipped content. Reply strictly as JSON: {{\"pass\": true/false, \"issues\": [\"...\"]}}."
    )
}

fn svg_vision_prompt(file_name: &str) -> String {
    format!(
        "Inspect this rendered SVG graphic preview PNG (`{file_name}`) for defects: text overlap, clipped labels, stray elements, blank canvas, or unreadable annotations. Reply strictly as JSON: {{\"pass\": true/false, \"issues\": [\"...\"]}}."
    )
}

fn pdf_vision_prompt(file_name: &str) -> String {
    format!(
        "Inspect this rendered PDF page-1 preview PNG (`{file_name}`) for drawing or layout defects: overlapping text, clipped margins, blank canvas, broken tables, stray geometry, or unreadable annotations. Reply strictly as JSON: {{\"pass\": true/false, \"issues\": [\"...\"]}}."
    )
}

fn image_vision_prompt(file_name: &str) -> String {
    format!(
        "Inspect this PNG image (`{file_name}`) for visual defects: blank canvas, overlapping or cut-off text, corrupted rendering, or unreadable annotations. Reply strictly as JSON: {{\"pass\": true/false, \"issues\": [\"...\"]}}."
    )
}

async fn finalize_rendered_preview(
    raw: &str,
    _file_name: &str,
    png_path: &Path,
    need_vision: bool,
    prompt: String,
    outcome: &mut VisualVerifyOutcome,
    vision_jobs: &mut Vec<VisionJob>,
) {
    let p = png_path.to_path_buf();
    let res = tokio::task::spawn_blocking(move || {
        let (w, h) = validate_png_file(&p)?;
        let b64 = if need_vision {
            read_bounded_png(&p).ok().map(|b| BASE64.encode(&b))
        } else {
            None
        };
        Ok::<_, String>((w, h, b64))
    })
    .await;

    match res {
        Ok(Ok((width, height, b64_opt))) => {
            outcome.previews.push(RenderedPreview {
                source_path: raw.to_string(),
                png_path: png_path.to_string_lossy().to_string(),
                width,
                height,
                overflow_lines: 0,
                broken_tables: 0,
            });
            if let Some(b64_png) = b64_opt {
                vision_jobs.push(VisionJob {
                    raw_path: raw.to_string(),
                    prompt,
                    b64_png,
                });
            }
        }
        Ok(Err(e)) => {
            outcome.issues.push(VerificationIssue {
                file_path: raw.to_string(),
                message: format!("Rendered PNG preview is invalid: {e}"),
            });
        }
        Err(e) => {
            tracing::warn!(error = %e, "rendered preview validation blocking task failed");
        }
    }
}

/// Locates a Craft CLI binary (`<app>/*/<binary_name>`):
/// - When `apps_dir` is `Some(dir)` (explicitly scoped by caller/test harness), searches **ONLY**
///   `dir/<app>/*/<bin>` (strictly isolated — never leaks into `<workspace>/../apps`,
///   `<workspace>/../../apps`, `%LOCALAPPDATA%`, `ProgramFiles\ArtCraft`, or `PATH`).
/// - When `apps_dir` is `None`, searches in order:
///   1. `<workspace>/../../apps/<app>/*/<bin>`
///   2. `<workspace>/../apps/<app>/*/<bin>`
///   3. `%LOCALAPPDATA%/EnterpriseAIAgent/data/apps/<app>/*/<bin>`
///   4. `%ProgramFiles%\ArtCraft\<AppSubdir|app>\[ver\]\<bin>` (and `ProgramFiles(x86)`)
///   5. `PATH`
///
/// Hidden/staging directories (names starting with `.`) are skipped, and the highest semver
/// directory wins within each apps root.
pub fn find_craft_cli(
    apps_dir: Option<&Path>,
    workspace: &Path,
    app: &str,
    binary_name: &str,
) -> Option<PathBuf> {
    if let Some(dir) = apps_dir {
        return find_highest_version_cli_in_root(dir, app, binary_name);
    }

    let mut roots: Vec<PathBuf> = vec![
        workspace.join("..").join("..").join("apps"),
        workspace.join("..").join("apps"),
    ];
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        roots.push(
            PathBuf::from(local_app_data)
                .join("EnterpriseAIAgent")
                .join("data")
                .join("apps"),
        );
    }

    for root in &roots {
        if let Some(found) = find_highest_version_cli_in_root(root, app, binary_name) {
            return Some(found);
        }
    }

    let pf_roots = crate::cli_discovery::program_files_roots();
    if let Some(found) = find_craft_cli_in_program_files_roots(&pf_roots, app, binary_name) {
        return Some(found);
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if let Some(found) = crate::cli_discovery::find_binary_in_dir(&dir, binary_name) {
                return Some(found);
            }
        }
    }

    None
}

fn program_files_artcraft_subdir(app: &str) -> Option<&'static str> {
    match app.to_ascii_lowercase().as_str() {
        "cad" => Some("CADCraft"),
        "pdf" => Some("PdfCraft"),
        "word" => Some("WordCraft"),
        "grid" => Some("GridCraft"),
        "deck" => Some("DeckCraft"),
        "fig" => Some("FigCraft"),
        "photo" => Some("PhotoCraft"),
        "vector" => Some("VectorCraft"),
        "solid" => Some("SolidCraft"),
        "film" => Some("FilmCraft"),
        "effect" => Some("EffectCraft"),
        _ => None,
    }
}

fn find_craft_cli_in_program_files_roots(
    pf_roots: &[PathBuf],
    app: &str,
    binary_name: &str,
) -> Option<PathBuf> {
    for pf_root in pf_roots {
        let artcraft = pf_root.join("ArtCraft");
        if let Some(found) =
            crate::cli_discovery::discover_highest_semver_cli(&artcraft.join(app), binary_name)
        {
            return Some(found);
        }
        if let Some(subdir) = program_files_artcraft_subdir(app)
            && let Some(found) = crate::cli_discovery::discover_highest_semver_cli(
                &artcraft.join(subdir),
                binary_name,
            )
        {
            return Some(found);
        }
        if let Some(found) = crate::cli_discovery::find_binary_in_dir(&artcraft, binary_name) {
            return Some(found);
        }
    }
    None
}

fn find_highest_version_cli_in_root(root: &Path, app: &str, binary_name: &str) -> Option<PathBuf> {
    crate::cli_discovery::discover_highest_semver_cli(&root.join(app), binary_name)
}

fn absolutize_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

fn build_cli_command(cli: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(cli);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

async fn run_cli_with_timeout(
    mut cmd: tokio::process::Command,
    label: &str,
) -> Result<(), String> {
    let output = tokio::time::timeout(CLI_RENDER_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("{label} timed out after {}s", CLI_RENDER_TIMEOUT.as_secs()))?
        .map_err(|e| format!("failed to spawn {label}: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if !stderr.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        let snippet: String = detail.chars().take(400).collect();
        return Err(format!(
            "{label} exited with status {}{}",
            output.status,
            if snippet.is_empty() {
                String::new()
            } else {
                format!(": {snippet}")
            }
        ));
    }
    Ok(())
}

/// Renders a `.dwg` or `.dxf` drawing to a high-contrast monochrome PNG on a white background
/// using `cadcraft-cli run` + `pagesetup monochrome.ctb` + `plot "CADCraft PNG"`.
async fn render_cad_to_png(cli: &Path, input: &Path, out_png: &Path) -> Result<(), String> {
    let _ = tokio::fs::remove_file(out_png).await;
    let abs_in = absolutize_path(input);
    let abs_out = absolutize_path(out_png);
    let plot_params = json!({
        "layout": "Model",
        "device": "CADCraft PNG",
        "plotArea": "extents",
        "fit": true,
        "landscape": true,
        "path": abs_out.to_string_lossy(),
    });

    let mut cmd = build_cli_command(cli);
    cmd.arg("run")
        .arg(&abs_in)
        .arg("--fontfallback")
        .arg(CAD_FONT_FALLBACK)
        .arg("--cmd")
        .arg(r#"pagesetup {"layout":"Model","plotStyleTable":"monochrome.ctb"}"#)
        .arg("--cmd")
        .arg(format!("plot {plot_params}"));

    run_cli_with_timeout(cmd, "cadcraft-cli").await
}

/// Fallback SVG->PNG render via `cadcraft-cli convert` when `resvg` cannot render an SVG.
async fn render_svg_via_cad_cli(cli: &Path, input: &Path, out_png: &Path) -> Result<(), String> {
    let _ = tokio::fs::remove_file(out_png).await;
    let abs_in = absolutize_path(input);
    let abs_out = absolutize_path(out_png);

    let mut cmd = build_cli_command(cli);
    cmd.arg("convert")
        .arg(&abs_in)
        .arg(&abs_out)
        .arg("--fontfallback")
        .arg(CAD_FONT_FALLBACK)
        .arg("--view")
        .arg("extents");

    run_cli_with_timeout(cmd, "cadcraft-cli convert").await
}

/// Renders page 1 of a PDF to PNG at 150 DPI using `pdfcraft-cli render`.
async fn render_pdf_page1_to_png(cli: &Path, input: &Path, out_png: &Path) -> Result<(), String> {
    let _ = tokio::fs::remove_file(out_png).await;
    let abs_in = absolutize_path(input);
    let abs_out = absolutize_path(out_png);

    let mut cmd = build_cli_command(cli);
    cmd.arg("render")
        .arg(&abs_in)
        .arg("--page")
        .arg("1")
        .arg("--dpi")
        .arg(PDF_RENDER_DPI.to_string())
        .arg("--out")
        .arg(&abs_out);

    run_cli_with_timeout(cmd, "pdfcraft-cli render").await
}

fn svg_font_resolver() -> &'static FontdbResolver {
    SVG_FONT_RESOLVER.get_or_init(|| {
        FontdbResolver::new(|| {
            let mut db = fontdb::Database::new();
            db.load_system_fonts();
            for (setter, candidates) in [
                (
                    fontdb::Database::set_sans_serif_family as fn(&mut fontdb::Database, String),
                    &[
                        "Segoe UI",
                        "Arial",
                        "Noto Sans",
                        "DejaVu Sans",
                        "Liberation Sans",
                    ][..],
                ),
                (
                    fontdb::Database::set_serif_family as fn(&mut fontdb::Database, String),
                    &["Times New Roman", "Georgia", "Noto Serif", "DejaVu Serif"][..],
                ),
                (
                    fontdb::Database::set_monospace_family as fn(&mut fontdb::Database, String),
                    &["Consolas", "Courier New", "DejaVu Sans Mono"][..],
                ),
            ] {
                if let Some(&family) = candidates.iter().find(|&&name| {
                    let q = fontdb::Query {
                        families: &[fontdb::Family::Name(name)],
                        ..fontdb::Query::default()
                    };
                    db.query(&q).is_some()
                }) {
                    setter(&mut db, family.to_string());
                }
            }
            db
        })
    })
}

fn render_svg_to_png(svg_text: &str, src_path: &Path, out_path: &Path) -> Result<(u32, u32), String> {
    let mut opt = usvg::Options {
        font_family: if cfg!(windows) {
            "Segoe UI".to_string()
        } else {
            "DejaVu Sans".to_string()
        },
        ..usvg::Options::default()
    };
    if let Some(parent) = src_path.parent() {
        opt.resources_dir = Some(parent.to_path_buf());
    }
    let resolvers = Resolvers {
        font: svg_font_resolver(),
        ..Resolvers::default()
    };
    let tree = usvg::Tree::from_str(svg_text, &opt, &resolvers)
        .map_err(|e| format!("SVG parse failed: {e}"))?;

    let intrinsic = tree.size();
    let src_w = if intrinsic.width().is_finite() && intrinsic.width() > 0.0 {
        intrinsic.width()
    } else {
        SVG_DEFAULT_DIM
    };
    let src_h = if intrinsic.height().is_finite() && intrinsic.height() > 0.0 {
        intrinsic.height()
    } else {
        SVG_DEFAULT_DIM
    };

    let max_side = src_w.max(src_h);
    let scale = if max_side > SVG_MAX_DIM as f32 {
        SVG_MAX_DIM as f32 / max_side
    } else if max_side < 400.0 {
        (800.0 / max_side).min(4.0)
    } else {
        1.0
    };
    let target_w = ((src_w * scale).round() as u32).clamp(SVG_MIN_DIM, SVG_MAX_DIM);
    let target_h = ((src_h * scale).round() as u32).clamp(SVG_MIN_DIM, SVG_MAX_DIM);

    let mut pixmap = Pixmap::new(target_w, target_h)
        .ok_or_else(|| format!("failed to allocate {target_w}x{target_h} canvas for SVG"))?;
    pixmap.fill(Color::WHITE);

    let sx = target_w as f32 / src_w;
    let sy = target_h as f32 / src_h;
    let uniform = sx.min(sy);
    let tx = (target_w as f32 - src_w * uniform) * 0.5;
    let ty = (target_h as f32 - src_h * uniform) * 0.5;
    let transform = Transform::from_row(uniform, 0.0, 0.0, uniform, tx, ty);

    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let png_bytes = pixmap
        .encode_png()
        .map_err(|e| format!("failed to encode SVG preview PNG: {e}"))?;
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(out_path, &png_bytes).map_err(|e| e.to_string())?;
    Ok((target_w, target_h))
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

fn validate_png_file(path: &Path) -> Result<(u32, u32), String> {
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() == 0 {
        return Err("PNG file is empty (0 bytes)".to_string());
    }
    if meta.len() > MAX_PNG_READ_BYTES {
        return Err(format!("PNG exceeds {} bytes cap", MAX_PNG_READ_BYTES));
    }
    let file = File::open(path).map_err(|e| e.to_string())?;
    let decoder = png::Decoder::new(std::io::BufReader::new(file.take(MAX_PNG_READ_BYTES)));
    let reader = decoder.read_info().map_err(|e| e.to_string())?;
    let info = reader.info();
    if info.width == 0 || info.height == 0 {
        return Err("PNG dimensions are zero".to_string());
    }
    Ok((info.width, info.height))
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
    use agent_llm::{ChatResponse, TokenUsage};
    use async_trait::async_trait;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct MockVisionLlm {
        captured_prompts: Arc<Mutex<Vec<(String, usize)>>>,
        reply: String,
    }

    #[async_trait]
    impl LlmProvider for MockVisionLlm {
        async fn chat(&self, req: ChatRequest) -> agent_llm::Result<ChatResponse> {
            for msg in &req.messages {
                self.captured_prompts
                    .lock()
                    .unwrap()
                    .push((msg.content.clone(), msg.images.len()));
            }
            Ok(ChatResponse {
                content: self.reply.clone(),
                tool_calls: Vec::new(),
                usage: TokenUsage::default(),
            })
        }

        fn model_name(&self) -> &str {
            "mock-vision"
        }
    }

    fn write_tiny_png(path: &Path, width: u32, height: u32) {
        let img = vec![255u8; (width * height * 3) as usize];
        let file = File::create(path).unwrap();
        let mut encoder = png::Encoder::new(BufWriter::new(file), width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&img).unwrap();
    }

    fn minimal_valid_pdf() -> Vec<u8> {
        b"%PDF-1.4\n1 0 obj<< /Type /Catalog /Pages 2 0 R >>endobj\n2 0 obj<< /Type /Pages /Count 1 /Kids [3 0 R] >>endobj\n3 0 obj<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>endobj\ntrailer<< /Root 1 0 R >>\n%%EOF\n".to_vec()
    }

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

    #[test]
    fn find_craft_cli_skips_staging_and_picks_highest_version() {
        let tmp = tempfile::tempdir().unwrap();
        let apps = tmp.path().join("apps");
        let bin_name = platform_cli_name("pdfcraft-cli");

        for ver in ["0.9.0", "0.22.1", "0.23.1-vector.1", ".staging-12345"] {
            let dir = apps.join("pdf").join(ver);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(&bin_name), b"stub").unwrap();
        }

        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        let found = find_craft_cli(Some(&apps), &ws, "pdf", &bin_name).unwrap();
        assert!(
            found.to_string_lossy().contains("0.23.1-vector.1"),
            "expected 0.23.1-vector.1, got {}",
            found.display()
        );

        // Verify 0.10.0 beats 0.9.0 and newer-mtime .staging-99.0.0
        let cad_bin = platform_cli_name("cadcraft-cli");
        for ver in ["0.10.0", "0.9.0", ".staging-99.0.0"] {
            let dir = apps.join("cad").join(ver);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join(&cad_bin), format!("stub-{ver}")).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        let found_cad = find_craft_cli(Some(&apps), &ws, "cad", &cad_bin).unwrap();
        assert_eq!(found_cad, apps.join("cad").join("0.10.0").join(&cad_bin));
    }

    #[test]
    fn find_craft_cli_isolated_apps_dir_does_not_leak_global() {
        let tmp = tempfile::tempdir().unwrap();
        let empty_apps = tmp.path().join("isolated_apps");
        fs::create_dir_all(&empty_apps).unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        let cad_bin = platform_cli_name("cadcraft-cli");
        let pdf_bin = platform_cli_name("pdfcraft-cli");
        assert!(
            find_craft_cli(Some(&empty_apps), &ws, "cad", &cad_bin).is_none(),
            "explicit empty apps_dir must not leak into global %LOCALAPPDATA% or PATH for cad"
        );
        assert!(
            find_craft_cli(Some(&empty_apps), &ws, "pdf", &pdf_bin).is_none(),
            "explicit empty apps_dir must not leak into global %LOCALAPPDATA% or PATH for pdf"
        );
    }

    #[tokio::test]
    async fn png_valid_and_corrupt_verification_and_vision_enqueue() {
        let tmp = tempfile::tempdir().unwrap();
        let valid_png = tmp.path().join("diagram.png");
        write_tiny_png(&valid_png, 37, 23);
        let corrupt_png = tmp.path().join("broken.png");
        fs::write(&corrupt_png, b"not a real png").unwrap();

        let mock = MockVisionLlm {
            captured_prompts: Arc::new(Mutex::new(Vec::new())),
            reply: r#"{"pass": false, "issues": ["blank canvas"]}"#.to_string(),
        };
        let files = vec![
            valid_png.to_string_lossy().to_string(),
            corrupt_png.to_string_lossy().to_string(),
        ];
        let out = verify_visual_with_apps_dir(tmp.path(), None, &files, Some(&mock), true).await;

        assert_eq!(out.previews.len(), 1);
        assert_eq!(out.previews[0].width, 37);
        assert_eq!(out.previews[0].height, 23);
        assert_eq!(out.previews[0].png_path, valid_png.to_string_lossy());
        assert!(
            out.issues
                .iter()
                .any(|i| i.file_path.contains("broken.png") && i.message.contains("PNG image validation failed")),
            "expected corrupt PNG issue, got {:?}",
            out.issues
        );
        assert!(
            out.issues
                .iter()
                .any(|i| i.file_path.contains("diagram.png") && i.message.contains("blank canvas")),
            "expected vision issue for diagram.png, got {:?}",
            out.issues
        );
        let prompts = mock.captured_prompts.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].1, 1);
    }

    #[tokio::test]
    async fn svg_renders_with_resvg_without_cli_and_enqueues_vision() {
        let tmp = tempfile::tempdir().unwrap();
        let svg_path = tmp.path().join("plan.svg");
        fs::write(
            &svg_path,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 240 120" width="240" height="120"><rect x="10" y="10" width="220" height="100" fill="none" stroke="black" stroke-width="2"/><text x="30" y="65" font-size="18" fill="black">Phòng bơm</text></svg>"#,
        )
        .unwrap();

        let mock = MockVisionLlm {
            captured_prompts: Arc::new(Mutex::new(Vec::new())),
            reply: r#"{"pass": true, "issues": []}"#.to_string(),
        };
        let files = vec![svg_path.to_string_lossy().to_string()];
        let out =
            verify_visual_inner(tmp.path(), None, &files, Some(&mock), true, CliLookup::Disabled)
                .await;

        assert!(out.issues.is_empty(), "unexpected issues: {:?}", out.issues);
        assert_eq!(out.previews.len(), 1);
        assert!(out.previews[0].width >= SVG_MIN_DIM && out.previews[0].height >= SVG_MIN_DIM);
        let (w, h) = validate_png_file(Path::new(&out.previews[0].png_path)).unwrap();
        assert_eq!((w, h), (out.previews[0].width, out.previews[0].height));
        assert_eq!(mock.captured_prompts.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn dxf_dwg_gracefully_skip_and_pdf_falls_back_when_cli_unavailable() {
        let tmp = tempfile::tempdir().unwrap();
        let dxf = tmp.path().join("floor.dxf");
        fs::write(&dxf, "0\nSECTION\n2\nENTITIES\n0\nENDSEC\n0\nEOF\n").unwrap();
        let dwg = tmp.path().join("floor.dwg");
        fs::write(&dwg, b"AC1032\x00\x00\x00\x00").unwrap();
        let pdf = tmp.path().join("sheet.pdf");
        fs::write(&pdf, minimal_valid_pdf()).unwrap();

        let mock = MockVisionLlm {
            captured_prompts: Arc::new(Mutex::new(Vec::new())),
            reply: r#"{"pass": true, "issues": []}"#.to_string(),
        };
        let files = vec![
            dxf.to_string_lossy().to_string(),
            dwg.to_string_lossy().to_string(),
            pdf.to_string_lossy().to_string(),
        ];
        let out =
            verify_visual_inner(tmp.path(), None, &files, Some(&mock), true, CliLookup::Disabled)
                .await;

        assert!(
            out.issues.is_empty(),
            "expected graceful skip without issues, got {:?}",
            out.issues
        );
        // Only PDF fallback summary preview should be emitted when CLIs are unavailable.
        assert_eq!(out.previews.len(), 1);
        assert!(out.previews[0].source_path.ends_with("sheet.pdf"));
        assert_eq!(out.previews[0].width, CANVAS_W);
        assert_eq!(out.previews[0].height, CANVAS_H);
        // ASCII PDF fallback summary is NOT enqueued to Vision LLM.
        assert!(mock.captured_prompts.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn live_mep_floorplan_dxf_and_pdf_render_and_enqueue_vision() {
        let scratch = Path::new(
            r"C:\Users\cuong\.gemini\antigravity\brain\ba2ede87-587e-4c90-b209-364a98164b8f\scratch\cad_work",
        );
        let dxf = scratch.join("mep_floorplan.dxf");
        let pdf = scratch.join("mep_floorplan.pdf");
        if !dxf.is_file() || !pdf.is_file() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let has_cad =
            find_craft_cli(None, tmp.path(), "cad", &platform_cli_name("cadcraft-cli")).is_some();
        let has_pdf =
            find_craft_cli(None, tmp.path(), "pdf", &platform_cli_name("pdfcraft-cli")).is_some();
        if !has_cad && !has_pdf {
            return;
        }

        let mock = MockVisionLlm {
            captured_prompts: Arc::new(Mutex::new(Vec::new())),
            reply: r#"{"pass": true, "issues": []}"#.to_string(),
        };
        let files = vec![
            dxf.to_string_lossy().to_string(),
            pdf.to_string_lossy().to_string(),
        ];
        let out = verify_visual_with_apps_dir(tmp.path(), None, &files, Some(&mock), true).await;
        assert!(out.issues.is_empty(), "live render issues: {:?}", out.issues);

        if has_cad {
            let dxf_prev = out
                .previews
                .iter()
                .find(|p| p.source_path.ends_with("mep_floorplan.dxf"))
                .expect("missing DXF preview");
            assert!(dxf_prev.width > 1000 && dxf_prev.height > 1000);
            let (w, h) = validate_png_file(Path::new(&dxf_prev.png_path)).unwrap();
            assert_eq!((w, h), (dxf_prev.width, dxf_prev.height));
        }

        if has_pdf {
            let pdf_prev = out
                .previews
                .iter()
                .find(|p| p.source_path.ends_with("mep_floorplan.pdf"))
                .expect("missing PDF preview");
            assert_ne!(
                (pdf_prev.width, pdf_prev.height),
                (CANVAS_W, CANVAS_H),
                "expected real PDF page-1 render dims, not ASCII fallback"
            );
        }

        let prompts = mock.captured_prompts.lock().unwrap();
        let expected_jobs = usize::from(has_cad) + usize::from(has_pdf);
        assert_eq!(prompts.len(), expected_jobs);
        if has_cad {
            assert!(
                prompts
                    .iter()
                    .any(|(p, n)| *n == 1 && p.contains("monochrome CAD") && p.contains("stray entities"))
            );
        }
        if has_pdf {
            assert!(
                prompts
                    .iter()
                    .any(|(p, n)| *n == 1 && p.contains("PDF page-1"))
            );
        }
    }

    #[tokio::test]
    async fn same_basename_files_in_different_subdirs_produce_distinct_previews() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_a = tmp.path().join("floor_1");
        let dir_b = tmp.path().join("floor_2");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        let svg_a = dir_a.join("plan.svg");
        let svg_b = dir_b.join("plan.svg");
        let body = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 120 80" width="120" height="80"><rect x="4" y="4" width="112" height="72" fill="white" stroke="black"/></svg>"#;
        fs::write(&svg_a, body).unwrap();
        fs::write(&svg_b, body).unwrap();

        let files = vec![
            svg_a.to_string_lossy().to_string(),
            svg_b.to_string_lossy().to_string(),
        ];
        let out =
            verify_visual_inner(tmp.path(), None, &files, None, false, CliLookup::Disabled).await;

        assert!(out.issues.is_empty(), "unexpected issues: {:?}", out.issues);
        assert_eq!(out.previews.len(), 2);
        assert_ne!(
            out.previews[0].png_path, out.previews[1].png_path,
            "same-basename files in different subdirs must not collide in .previews/"
        );
        for prev in &out.previews {
            let p = Path::new(&prev.png_path);
            assert!(p.is_file(), "expected preview file to exist: {}", p.display());
            assert!(
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with("_plan.svg.png") && n.len() > "_plan.svg.png".len()),
                "expected short hash prefix in preview filename: {}",
                p.display()
            );
        }
    }

    #[test]
    fn find_craft_cli_isolated_apps_dir_does_not_leak_parent_apps() {
        let tmp = tempfile::tempdir().unwrap();
        let parent_apps = tmp.path().join("apps");
        let cad_bin = platform_cli_name("cadcraft-cli");
        let parent_cad_dir = parent_apps.join("cad").join("0.22.1");
        fs::create_dir_all(&parent_cad_dir).unwrap();
        let parent_cad_path = parent_cad_dir.join(&cad_bin);
        fs::write(&parent_cad_path, b"stub").unwrap();

        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        let empty_apps = tmp.path().join("isolated_apps");
        fs::create_dir_all(&empty_apps).unwrap();

        // Isolated Some(empty_apps) must NOT leak into `<workspace>/../apps`.
        assert!(
            find_craft_cli(Some(&empty_apps), &ws, "cad", &cad_bin).is_none(),
            "explicit apps_dir must remain strictly isolated from ../apps"
        );
        // Unisolated None still discovers `<workspace>/../apps`.
        let unisolated = find_craft_cli(None, &ws, "cad", &cad_bin)
            .expect("unisolated lookup should discover <workspace>/../apps");
        assert_eq!(
            fs::canonicalize(&unisolated).unwrap(),
            fs::canonicalize(&parent_cad_path).unwrap()
        );
    }

    #[test]
    fn find_craft_cli_discovers_binaries_in_program_files_artcraft_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let pf = tmp.path().join("ProgramFiles");
        let cad_bin = platform_cli_name("cadcraft-cli");
        let pdf_bin = platform_cli_name("pdfcraft-cli");

        let cad_dir = pf.join("ArtCraft").join("CADCraft");
        fs::create_dir_all(&cad_dir).unwrap();
        let cad_exe = cad_dir.join(&cad_bin);
        fs::write(&cad_exe, b"cad").unwrap();

        let pdf_dir = pf.join("ArtCraft").join("pdf").join("0.23.1");
        fs::create_dir_all(&pdf_dir).unwrap();
        let pdf_exe = pdf_dir.join(&pdf_bin);
        fs::write(&pdf_exe, b"pdf").unwrap();

        assert_eq!(
            find_craft_cli_in_program_files_roots(std::slice::from_ref(&pf), "cad", &cad_bin),
            Some(cad_exe)
        );
        assert_eq!(
            find_craft_cli_in_program_files_roots(std::slice::from_ref(&pf), "pdf", &pdf_bin),
            Some(pdf_exe)
        );
    }

    #[tokio::test]
    async fn vision_llm_errors_surface_as_non_fatal_warnings() {
        struct FailingVisionLlm;
        #[async_trait]
        impl LlmProvider for FailingVisionLlm {
            async fn chat(&self, _req: ChatRequest) -> agent_llm::Result<ChatResponse> {
                Err(agent_llm::LlmError::Api {
                    status: 503,
                    body: "vision endpoint unavailable".to_string(),
                })
            }
            fn model_name(&self) -> &str {
                "failing-vision"
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let png = tmp.path().join("chart.png");
        write_tiny_png(&png, 40, 20);
        let files = vec![png.to_string_lossy().to_string()];

        let out = verify_visual_inner(
            tmp.path(),
            None,
            &files,
            Some(&FailingVisionLlm),
            true,
            CliLookup::Disabled,
        )
        .await;

        assert_eq!(out.previews.len(), 1);
        assert!(
            out.issues.is_empty(),
            "vision LLM errors must remain non-fatal (not push into issues): {:?}",
            out.issues
        );
        assert_eq!(out.warnings.len(), 1);
        assert!(
            out.warnings[0].contains("vision endpoint unavailable"),
            "expected warning to include vision error text, got {:?}",
            out.warnings
        );
    }

    #[tokio::test]
    async fn vision_checks_are_bounded_by_semaphore_and_png_validation_uses_header_only() {
        struct CountingVisionLlm {
            in_flight: AtomicUsize,
            max_in_flight: AtomicUsize,
            calls: AtomicUsize,
        }
        #[async_trait]
        impl LlmProvider for CountingVisionLlm {
            async fn chat(&self, _req: ChatRequest) -> agent_llm::Result<ChatResponse> {
                let cur = self.in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                self.max_in_flight
                    .fetch_max(cur, std::sync::atomic::Ordering::SeqCst);
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(25)).await;
                self.in_flight.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                Ok(ChatResponse {
                    content: r#"{"pass": true, "issues": []}"#.to_string(),
                    tool_calls: Vec::new(),
                    usage: TokenUsage::default(),
                })
            }
            fn model_name(&self) -> &str {
                "counting-vision"
            }
        }

        use std::sync::atomic::AtomicUsize;
        let tmp = tempfile::tempdir().unwrap();
        let mut files = Vec::new();
        for i in 0..8 {
            let p = tmp.path().join(format!("img_{i}.png"));
            write_tiny_png(&p, 32, 24);
            files.push(p.to_string_lossy().to_string());
        }

        // Metadata-only validation reads dimensions from header without decoding IDAT pixel payload.
        let header_only = tmp.path().join("header_only.png");
        write_tiny_png(&header_only, 64, 48);
        let mut raw_png = fs::read(&header_only).unwrap();
        // Find IDAT chunk and corrupt its compressed payload bytes (after 4-byte length + "IDAT").
        if let Some(idat_pos) = raw_png.windows(4).position(|w| w == b"IDAT") {
            let data_start = idat_pos + 4;
            for b in raw_png.iter_mut().skip(data_start).take(16) {
                *b ^= 0xFF;
            }
        }
        let corrupt_idat_path = tmp.path().join("corrupt_idat.png");
        fs::write(&corrupt_idat_path, &raw_png).unwrap();
        assert_eq!(validate_png_file(&corrupt_idat_path), Ok((64, 48)));

        let llm = CountingVisionLlm {
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            calls: AtomicUsize::new(0),
        };
        let out = verify_visual_inner(
            tmp.path(),
            None,
            &files,
            Some(&llm),
            true,
            CliLookup::Disabled,
        )
        .await;
        assert_eq!(out.previews.len(), 8);
        assert_eq!(llm.calls.load(std::sync::atomic::Ordering::SeqCst), 8);
        assert!(
            llm.max_in_flight.load(std::sync::atomic::Ordering::SeqCst)
                <= MAX_CONCURRENT_VISION_CHECKS,
            "expected peak concurrency <= {MAX_CONCURRENT_VISION_CHECKS}, got {}",
            llm.max_in_flight.load(std::sync::atomic::Ordering::SeqCst)
        );
    }
}
