//! Pure-Rust PDF fast-path extractor powered by `pdf_oxide`.
//!
//! Extracts per-page Markdown/layout/tables + outline bookmarks, normalizes Vietnamese text to
//! Unicode NFC, and detects scanned or garbled/legacy-font pages so [`crate::CraftDocumentIngestor`]
//! can route those pages to `pdfcraft-cli` (or report a clear `needs_ocr` warning).

use std::path::Path;

use pdf_oxide::converters::ConversionOptions;
use pdf_oxide::outline::{Destination, OutlineItem};
use pdf_oxide::PdfDocument;
use unicode_normalization::UnicodeNormalization;

use crate::chunker::{ChunkerConfig, PdfBookmark, PdfPageInput, StructuredChunk, chunk_pdf_pages};

/// Minimum non-whitespace character count before a page is suspected of being scanned/image-only.
pub const MIN_MEANINGFUL_PAGE_CHARS: usize = 40;

/// Maximum tolerated ratio of Unicode replacement characters (`\u{FFFD}`) per page.
pub const MAX_REPLACEMENT_CHAR_RATIO: f32 = 0.05;

/// Maximum tolerated ratio of Private Use Area codepoints (`U+E000..=U+F8FF`) per page.
pub const MAX_PUA_CHAR_RATIO: f32 = 0.05;

/// Maximum tolerated ratio of non-whitespace ISO control characters per page.
pub const MAX_CONTROL_CHAR_RATIO: f32 = 0.05;

/// Maximum PDF file size accepted for pure-Rust fast-path extraction (64 MiB).
pub const MAX_PDF_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Result of attempting pure-Rust PDF extraction via `pdf_oxide`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfFastOutcome {
    /// All pages yielded clean Unicode text and were chunked via `chunker::chunk_pdf_pages`.
    Extracted(Vec<StructuredChunk>),
    /// One or more pages appear scanned or have broken/garbled font encodings (e.g. legacy
    /// TCVN3/VNI fonts missing `ToUnicode` CMaps). Callers should fall back to `pdfcraft-cli`
    /// if installed, or surface `reason` as a `needs_ocr` warning.
    ///
    /// `partial_chunks` contains chunks extracted from any readable non-flagged pages so callers
    /// can optionally preserve readable content if no OCR engine is available.
    NeedsOcrFallback {
        reason: String,
        flagged_pages: Vec<usize>,
        partial_chunks: Vec<StructuredChunk>,
    },
    /// Pure-Rust extraction could not open or parse the file (corrupt, encrypted, too large,
    /// or unsupported extension). Callers may fall back to `pdfcraft-cli`.
    Unavailable(String),
}

/// Returns `true` if `path` has a `.pdf` extension eligible for pure-Rust extraction.
pub fn is_pdf_fast_path_eligible(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
}

/// Normalizes extracted PDF text (especially Vietnamese decomposed combining marks) to Unicode NFC.
pub fn normalize_vietnamese_nfc(text: &str) -> String {
    text.nfc().collect()
}

/// Checks whether a single normalized PDF page looks scanned or garbled.
///
/// Returns `Some(reason)` when the page should be routed to OCR fallback, or `None` when healthy.
pub fn detect_page_needs_ocr(text: &str) -> Option<String> {
    let mut non_ws: usize = 0;
    let mut replacement: usize = 0;
    let mut pua: usize = 0;
    let mut control: usize = 0;

    for ch in text.chars() {
        if ch.is_whitespace() {
            continue;
        }
        non_ws += 1;
        if ch == '\u{FFFD}' {
            replacement += 1;
        } else if ('\u{E000}'..='\u{F8FF}').contains(&ch) {
            pua += 1;
        } else if ch.is_control() {
            control += 1;
        }
    }

    if non_ws < MIN_MEANINGFUL_PAGE_CHARS {
        return Some(format!(
            "low extractable text ({non_ws} non-whitespace chars < {MIN_MEANINGFUL_PAGE_CHARS})"
        ));
    }

    let denom = non_ws as f32;
    let repl_ratio = replacement as f32 / denom;
    if repl_ratio > MAX_REPLACEMENT_CHAR_RATIO {
        return Some(format!(
            "high replacement character ratio ({:.1}% U+FFFD)",
            repl_ratio * 100.0
        ));
    }

    let pua_ratio = pua as f32 / denom;
    if pua_ratio > MAX_PUA_CHAR_RATIO {
        return Some(format!(
            "high Private Use Area glyph ratio ({:.1}% PUA — likely legacy non-Unicode font)",
            pua_ratio * 100.0
        ));
    }

    let ctrl_ratio = control as f32 / denom;
    if ctrl_ratio > MAX_CONTROL_CHAR_RATIO {
        return Some(format!(
            "high control-character ratio ({:.1}% — likely broken CMap)",
            ctrl_ratio * 100.0
        ));
    }

    None
}

/// Attempts pure-Rust PDF extraction with layout, Markdown tables, bookmarks, and Vietnamese NFC
/// normalization using `pdf_oxide`.
pub fn try_extract_pdf_chunks(path: &Path, config: &ChunkerConfig) -> PdfFastOutcome {
    if !is_pdf_fast_path_eligible(path) {
        return PdfFastOutcome::Unavailable("not a .pdf file".to_string());
    }

    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(err) => return PdfFastOutcome::Unavailable(format!("cannot stat pdf: {err}")),
    };
    if meta.len() == 0 {
        return PdfFastOutcome::Unavailable("pdf file is empty".to_string());
    }
    if meta.len() > MAX_PDF_FILE_BYTES {
        return PdfFastOutcome::Unavailable(format!(
            "pdf file exceeds {MAX_PDF_FILE_BYTES} bytes fast-path limit"
        ));
    }

    let doc = match PdfDocument::open(path) {
        Ok(d) => d,
        Err(err) => return PdfFastOutcome::Unavailable(format!("pdf_oxide open failed: {err}")),
    };

    let page_count = match doc.page_count() {
        Ok(n) => n,
        Err(err) => {
            return PdfFastOutcome::Unavailable(format!("pdf_oxide page_count failed: {err}"));
        }
    };
    if page_count == 0 {
        return PdfFastOutcome::NeedsOcrFallback {
            reason: "needs_ocr: PDF contains 0 pages".to_string(),
            flagged_pages: Vec::new(),
            partial_chunks: Vec::new(),
        };
    }

    let bookmarks = collect_bookmarks(&doc);

    let mut md_opts = ConversionOptions::default();
    md_opts.preserve_layout = false;
    md_opts.detect_headings = true;
    md_opts.extract_tables = true;

    let mut readable_pages: Vec<PdfPageInput> = Vec::with_capacity(page_count);
    let mut flagged_pages: Vec<usize> = Vec::new();
    let mut first_flag_reason: Option<String> = None;

    for page_idx in 0..page_count {
        let page_num = page_idx + 1;
        let raw_text = extract_single_page_text(&doc, page_idx, &md_opts);
        let normalized = normalize_vietnamese_nfc(&raw_text);
        let trimmed = normalized.trim();

        if let Some(reason) = detect_page_needs_ocr(trimmed) {
            flagged_pages.push(page_num);
            if first_flag_reason.is_none() {
                first_flag_reason = Some(format!("page {page_num}: {reason}"));
            }
            // Keep partially readable text only if it's genuinely non-empty and not mostly garbled
            if !trimmed.is_empty() && !trimmed.contains('\u{FFFD}') && trimmed.chars().count() >= 15
            {
                readable_pages.push(PdfPageInput {
                    page_number: page_num,
                    text: trimmed.to_string(),
                });
            }
        } else {
            readable_pages.push(PdfPageInput {
                page_number: page_num,
                text: trimmed.to_string(),
            });
        }
    }

    let chunks = chunk_pdf_pages(&readable_pages, &bookmarks, config);

    if flagged_pages.is_empty() && !chunks.is_empty() {
        return PdfFastOutcome::Extracted(chunks);
    }

    let reason = if let Some(first) = first_flag_reason {
        format!(
            "needs_ocr: {} of {page_count} page(s) require OCR or legacy font fallback ({first})",
            flagged_pages.len()
        )
    } else {
        "needs_ocr: no readable text extracted from PDF".to_string()
    };

    PdfFastOutcome::NeedsOcrFallback {
        reason,
        flagged_pages,
        partial_chunks: chunks,
    }
}

fn extract_single_page_text(
    doc: &PdfDocument,
    page_idx: usize,
    md_opts: &ConversionOptions,
) -> String {
    match doc.to_markdown(page_idx, md_opts) {
        Ok(md) if !md.trim().is_empty() => md,
        _ => doc.extract_text(page_idx).unwrap_or_default(),
    }
}

fn collect_bookmarks(doc: &PdfDocument) -> Vec<PdfBookmark> {
    let Ok(Some(items)) = doc.get_outline() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    flatten_outline_items(doc, &items, &mut out);
    out
}

fn flatten_outline_items(doc: &PdfDocument, items: &[OutlineItem], out: &mut Vec<PdfBookmark>) {
    for item in items {
        let title = normalize_vietnamese_nfc(item.title.trim());
        if !title.is_empty()
            && let Some(page_idx) = resolve_outline_page_index(doc, item.dest.as_ref())
        {
            out.push(PdfBookmark {
                title,
                page_number: page_idx + 1,
            });
        }
        if !item.children.is_empty() {
            flatten_outline_items(doc, &item.children, out);
        }
    }
}

fn resolve_outline_page_index(doc: &PdfDocument, dest: Option<&Destination>) -> Option<usize> {
    match dest? {
        Destination::PageIndex(idx) => Some(*idx),
        Destination::Named(name) => doc.resolve_named_destination(name).ok().flatten(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_decomposed_vietnamese_to_nfc() {
        // "tiếng Việt" in NFD (decomposed combining marks)
        let nfd = "tie\u{0302}\u{0301}ng Vie\u{0323}\u{0302}t";
        let nfc = normalize_vietnamese_nfc(nfd);
        assert_eq!(nfc, "tiếng Việt");
        assert_eq!(nfc.chars().count(), "tiếng Việt".chars().count());
    }

    #[test]
    fn detects_scanned_and_garbled_pages() {
        assert!(detect_page_needs_ocr("   ").is_some());
        assert!(detect_page_needs_ocr("Short scan").is_some());

        let healthy = "Quy định kiểm soát nội bộ yêu cầu phê duyệt chứng từ thanh toán trong vòng 24 giờ.";
        assert!(detect_page_needs_ocr(healthy).is_none());

        let fffd = format!("{} {}", "\u{FFFD}".repeat(10), "a".repeat(50));
        assert!(detect_page_needs_ocr(&fffd).is_some());

        let pua = format!("{} {}", "\u{E010}".repeat(10), "a".repeat(50));
        assert!(detect_page_needs_ocr(&pua).is_some());
    }
}
