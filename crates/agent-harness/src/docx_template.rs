//! Run-coalescing OOXML `.docx`/`.dotx` template placeholder engine and anti-skeleton guard.
//!
//! Word processors frequently fragment placeholder tokens such as `{{CLIENT_NAME}}` or
//! `<<Giá WTI>>` across multiple `<w:r>` runs due to `w:rsidR` revision tracking and
//! `<w:proofErr/>` spell-check markers. This module coalesces contiguous simple text runs
//! across `<w:proofErr/>` boundaries before performing deterministic placeholder substitution,
//! preserving run formatting (`<w:rPr>`) and rejecting any unresolved skeleton/placeholder text.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const CT_DOCUMENT_MAIN: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml";
const CT_TEMPLATE_MAIN: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.template.main+xml";

/// Summary returned after filling placeholders in a `.docx` or `.dotx` template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateFillReport {
    pub output_path: PathBuf,
    pub bytes_written: usize,
    pub replacements_applied: usize,
    pub parts_modified: usize,
}

#[derive(Debug, Clone)]
struct SimpleRun {
    rpr_xml: String,
    text: String,
}

#[derive(Debug, Clone)]
struct MatchSpan {
    start: usize,
    end: usize,
    replacement: String,
}

/// Expands a user-supplied `placeholders` map into ordered `(pattern, replacement)` pairs.
///
/// A key like `"CLIENT_NAME"` or `"{{CLIENT_NAME}}"` expands to match `{{ CLIENT_NAME }}`,
/// `{{CLIENT_NAME}}`, `<< CLIENT_NAME >>`, `<<CLIENT_NAME>>`, `${CLIENT_NAME}`, and `[CLIENT_NAME]`.
/// Longer patterns are ordered first for deterministic leftmost-longest matching.
pub fn expand_placeholder_pairs(placeholders: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    for (raw_key, value) in placeholders {
        let trimmed = raw_key.trim();
        if trimmed.is_empty() {
            continue;
        }
        let bare = strip_placeholder_delimiters(trimmed);
        if !bare.is_empty() {
            for candidate in [
                format!("{{{{ {bare} }}}}"),
                format!("{{{{{bare}}}}}"),
                format!("<< {bare} >>"),
                format!("<<{bare}>>"),
                format!("${{{bare}}}"),
                format!("[{bare}]"),
            ] {
                map.entry(candidate).or_insert_with(|| value.clone());
            }
        }
        if has_explicit_delimiters(trimmed) {
            map.insert(trimmed.to_string(), value.clone());
        }
    }

    let mut pairs: Vec<(String, String)> = map.into_iter().collect();
    pairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
    pairs
}

fn strip_placeholder_delimiters(s: &str) -> &str {
    if let Some(inner) = s.strip_prefix("{{").and_then(|r| r.strip_suffix("}}")) {
        inner.trim()
    } else if let Some(inner) = s.strip_prefix("<<").and_then(|r| r.strip_suffix(">>")) {
        inner.trim()
    } else if let Some(inner) = s.strip_prefix("${").and_then(|r| r.strip_suffix('}')) {
        inner.trim()
    } else if let Some(inner) = s.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        inner.trim()
    } else if s.len() > 4
        && let Some(inner) = s.strip_prefix("__").and_then(|r| r.strip_suffix("__"))
    {
        inner.trim()
    } else {
        s.trim()
    }
}

fn has_explicit_delimiters(s: &str) -> bool {
    (s.starts_with("{{") && s.ends_with("}}"))
        || (s.starts_with("<<") && s.ends_with(">>"))
        || (s.starts_with("${") && s.ends_with('}'))
        || (s.starts_with('[') && s.ends_with(']'))
        || (s.len() > 4 && s.starts_with("__") && s.ends_with("__"))
        || (s.len() > 2 && s.starts_with('%') && s.ends_with('%'))
}

/// Applies `placeholders` across Markdown source text outside fenced code blocks.
pub fn apply_placeholders_to_markdown(
    markdown: &str,
    placeholders: &BTreeMap<String, String>,
) -> (String, usize) {
    let pairs = expand_placeholder_pairs(placeholders);
    if pairs.is_empty() {
        return (markdown.to_string(), 0);
    }

    let mut out = String::with_capacity(markdown.len() + 128);
    let mut total_replaced = 0usize;
    let mut in_fence = false;

    for chunk in markdown.split_inclusive('\n') {
        let trimmed = chunk.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            out.push_str(chunk);
            continue;
        }
        if in_fence {
            out.push_str(chunk);
            continue;
        }
        let (replaced_line, cnt) = replace_all_leftmost_longest(chunk, &pairs);
        total_replaced += cnt;
        out.push_str(&replaced_line);
    }

    (out, total_replaced)
}

fn replace_all_leftmost_longest(input: &str, pairs: &[(String, String)]) -> (String, usize) {
    let matches = find_non_overlapping_matches(input, pairs);
    if matches.is_empty() {
        return (input.to_string(), 0);
    }
    let mut out = String::with_capacity(input.len() + 64);
    let mut cursor = 0usize;
    for m in &matches {
        out.push_str(&input[cursor..m.start]);
        out.push_str(&m.replacement);
        cursor = m.end;
    }
    out.push_str(&input[cursor..]);
    (out, matches.len())
}

fn find_non_overlapping_matches(text: &str, pairs: &[(String, String)]) -> Vec<MatchSpan> {
    if text.is_empty() || pairs.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let mut search_from = 0usize;

    while search_from < text.len() {
        let slice = &text[search_from..];
        let mut best: Option<(usize, usize, &str)> = None;
        for (pat, rep) in pairs {
            if pat.is_empty() {
                continue;
            }
            if let Some(rel) = slice.find(pat.as_str()) {
                let abs_start = search_from + rel;
                let pat_len = pat.len();
                let is_better = match best {
                    None => true,
                    Some((b_start, b_len, _)) => {
                        abs_start < b_start || (abs_start == b_start && pat_len > b_len)
                    }
                };
                if is_better {
                    best = Some((abs_start, pat_len, rep.as_str()));
                }
            }
        }
        if let Some((start, len, rep)) = best {
            let end = start + len;
            spans.push(MatchSpan {
                start,
                end,
                replacement: rep.to_string(),
            });
            search_from = end;
        } else {
            break;
        }
    }

    spans
}

/// Validates that no unresolved template placeholders (`<<...>>`, `{{...}}`, `${...}`) or
/// data-free skeleton phrases (`[Giá]`, `DD/MM/YYYY`, `chưa có dữ liệu công bố`, `Dữ liệu mẫu`)
/// remain in prose/tables before writing a `.docx` deliverable.
///
/// When `is_markdown` is `true`, fenced code blocks (` ``` ` / ` ~~~ `) and inline backtick
/// code spans (`` `...` ``) are skipped so technical documentation snippets do not false-positive.
pub fn validate_no_unresolved_placeholders(
    text: &str,
    is_markdown: bool,
) -> std::result::Result<(), String> {
    let mut in_fence = false;
    let mut fence_char = '`';
    let mut fence_len = 0usize;

    for raw_line in text.lines() {
        if is_markdown {
            let trimmed = raw_line.trim();
            if !in_fence {
                if let Some((ch, len)) = detect_fence_open(trimmed) {
                    in_fence = true;
                    fence_char = ch;
                    fence_len = len;
                    continue;
                }
            } else {
                let close_cnt = trimmed.chars().take_while(|&c| c == fence_char).count();
                if close_cnt >= fence_len && trimmed[close_cnt..].trim().is_empty() {
                    in_fence = false;
                }
                continue;
            }
        }

        let clean_line = if is_markdown {
            strip_inline_code_spans(raw_line)
        } else {
            raw_line.to_string()
        };

        if let Some(tok) = find_delimited_placeholder_token(&clean_line, "<<", ">>", true) {
            return Err(placeholder_rejection_message(&tok));
        }
        if let Some(tok) = find_delimited_placeholder_token(&clean_line, "{{", "}}", false) {
            return Err(placeholder_rejection_message(&tok));
        }
        if let Some(tok) = find_dollar_brace_placeholder(&clean_line) {
            return Err(placeholder_rejection_message(&tok));
        }

        let lower = clean_line.to_lowercase();

        for bracket_stub in [
            "[giá]",
            "[lãi suất]",
            "[tỷ giá]",
            "[điền sau]",
            "[điền vào]",
            "[cập nhật sau]",
            "[todo]",
            "[tbd]",
            "[fixme]",
            "[placeholder]",
            "[insert ",
            "[điền ",
            "[tên khách hàng]",
            "[tên công ty]",
            "[số hợp đồng]",
        ] {
            if let Some(pos) = lower.find(bracket_stub) {
                let snippet = extract_case_preserving_token(&clean_line, &lower, pos, bracket_stub);
                return Err(placeholder_rejection_message(&snippet));
            }
        }

        for date_stub in ["dd/mm/yyyy", "mm/dd/yyyy"] {
            if lower.contains(date_stub) {
                return Err(placeholder_rejection_message("DD/MM/YYYY"));
            }
        }

        for skeleton_phrase in [
            "chưa có dữ liệu công bố",
            "dữ liệu mẫu – vui lòng cập nhật",
            "dữ liệu mẫu - vui lòng cập nhật",
            "vui lòng cập nhật giá thực tế",
            "vui lòng thay thế bằng dữ liệu cập nhật",
            "sao chép vào microsoft word hoặc google docs",
            "lorem ipsum dolor sit amet",
        ] {
            if lower.contains(skeleton_phrase) {
                return Err(placeholder_rejection_message(skeleton_phrase));
            }
        }
    }

    Ok(())
}

fn placeholder_rejection_message(found: &str) -> String {
    format!(
        "refusing to write .docx containing unresolved placeholder or skeleton text `{found}`; replace all placeholders with real, verified data or pass values in `placeholders`"
    )
}

fn extract_case_preserving_token(
    original: &str,
    lower: &str,
    lower_byte_pos: usize,
    matched_lower: &str,
) -> String {
    let char_offset = lower[..lower_byte_pos].chars().count();
    let char_len = matched_lower.chars().count();
    if matched_lower.ends_with(' ') {
        // Capture up to closing `]` on the same line if present.
        let rest: String = original.chars().skip(char_offset).take(60).collect();
        if let Some(close_idx) = rest.find(']') {
            return rest[..=close_idx].to_string();
        }
    }
    original
        .chars()
        .skip(char_offset)
        .take(char_len)
        .collect()
}

fn detect_fence_open(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    if first == '`' && trimmed[count..].contains('`') {
        return None;
    }
    Some((first, count))
}

fn strip_inline_code_spans(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < line.len() {
        if bytes[i] == b'`' {
            let ticks = line[i..].bytes().take_while(|&b| b == b'`').count();
            let delim = &line[i..i + ticks];
            let after = &line[i + ticks..];
            if let Some(close_rel) = after.find(delim) {
                i += ticks + close_rel + ticks;
                continue;
            }
        }
        let Some(ch) = line[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn find_delimited_placeholder_token(
    line: &str,
    open: &str,
    close: &str,
    require_letters_or_dots: bool,
) -> Option<String> {
    let mut cursor = 0usize;
    while let Some(rel) = line[cursor..].find(open) {
        let start = cursor + rel;
        let after_open = &line[start + open.len()..];
        if let Some(close_rel) = after_open.find(close) {
            let inner = &after_open[..close_rel];
            let inner_trim = inner.trim();
            let char_len = inner.chars().count();
            let valid = !inner_trim.is_empty()
                && char_len <= 80
                && !inner.contains(open)
                && (!require_letters_or_dots
                    || inner_trim == "..."
                    || inner_trim == "…"
                    || inner_trim.chars().filter(|c| c.is_alphabetic()).count() >= 2);
            if valid {
                let end = start + open.len() + close_rel + close.len();
                return Some(line[start..end].to_string());
            }
        }
        cursor = start + open.len();
    }
    None
}

fn find_dollar_brace_placeholder(line: &str) -> Option<String> {
    let mut cursor = 0usize;
    while let Some(rel) = line[cursor..].find("${") {
        let start = cursor + rel;
        let after_open = &line[start + 2..];
        if let Some(close_rel) = after_open.find('}') {
            let inner = after_open[..close_rel].trim();
            let valid = !inner.is_empty()
                && inner.chars().count() <= 60
                && inner.chars().filter(|c| c.is_alphabetic()).count() >= 2
                && inner.chars().all(|c| {
                    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ' ')
                });
            if valid {
                let end = start + 2 + close_rel + 1;
                return Some(line[start..end].to_string());
            }
        }
        cursor = start + 2;
    }
    None
}

// ============================================================================
// Run-Coalescing OOXML Template Placeholder Replacement
// ============================================================================

/// Coalesces fragmented `<w:r>` text runs across `<w:proofErr/>` markers inside OOXML story XML
/// (`word/document.xml`, `word/header*.xml`, `word/footer*.xml`) and applies `pairs` replacements.
///
/// Chains of runs that contain no matching placeholders are preserved byte-for-byte.
pub fn coalesce_and_replace_story_xml(
    xml: &str,
    pairs: &[(String, String)],
) -> (String, usize) {
    if pairs.is_empty() || xml.is_empty() {
        return (xml.to_string(), 0);
    }

    let mut out = String::with_capacity(xml.len() + 128);
    let mut total_replacements = 0usize;
    let mut cursor = 0usize;

    while cursor < xml.len() {
        let Some(rel_r) = find_next_run_open(&xml[cursor..]) else {
            out.push_str(&xml[cursor..]);
            break;
        };
        let chain_start = cursor + rel_r;
        out.push_str(&xml[cursor..chain_start]);

        if let Some((first_run, first_len)) = parse_simple_run_at(&xml[chain_start..]) {
            let mut runs = vec![first_run];
            let mut chain_end = chain_start + first_len;

            loop {
                let gap_len = skip_run_bridge_whitespace_and_prooferr(&xml[chain_end..]);
                let candidate_pos = chain_end + gap_len;
                if candidate_pos < xml.len()
                    && let Some((next_run, next_len)) = parse_simple_run_at(&xml[candidate_pos..])
                {
                    runs.push(next_run);
                    chain_end = candidate_pos + next_len;
                } else {
                    break;
                }
            }

            let mut combined = String::new();
            let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(runs.len());
            for r in &runs {
                let s = combined.len();
                combined.push_str(&r.text);
                ranges.push((s, combined.len()));
            }

            let matches = find_non_overlapping_matches(&combined, pairs);
            if matches.is_empty() {
                out.push_str(&xml[chain_start..chain_end]);
            } else {
                total_replacements += matches.len();
                let rebuilt = rebuild_runs_with_replacements(&runs, &ranges, &matches);
                out.push_str(&rebuilt);
            }
            cursor = chain_end;
        } else {
            // Not a simple text run (e.g. contains <w:drawing>, <w:fldChar>, <w:tab/>); advance past `<w:r`.
            let step = 4.min(xml.len() - chain_start);
            out.push_str(&xml[chain_start..chain_start + step]);
            cursor = chain_start + step;
        }
    }

    (out, total_replacements)
}

fn find_next_run_open(slice: &str) -> Option<usize> {
    let mut off = 0usize;
    while let Some(rel) = slice[off..].find("<w:r") {
        let pos = off + rel;
        let next_b = slice.as_bytes().get(pos + 4).copied();
        if matches!(next_b, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')) {
            return Some(pos);
        }
        off = pos + 4;
    }
    None
}

fn skip_run_bridge_whitespace_and_prooferr(slice: &str) -> usize {
    let mut pos = 0usize;
    let bytes = slice.as_bytes();
    loop {
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
            pos += 1;
        }
        if slice[pos..].starts_with("<w:proofErr")
            && let Some(end_rel) = find_tag_close_gt(&slice[pos..])
            && slice[pos..pos + end_rel + 1].ends_with("/>")
        {
            pos += end_rel + 1;
            continue;
        }
        break;
    }
    pos
}

fn find_tag_close_gt(slice: &str) -> Option<usize> {
    let mut in_quote: Option<u8> = None;
    for (idx, &b) in slice.as_bytes().iter().enumerate() {
        match in_quote {
            Some(q) if b == q => in_quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => in_quote = Some(b),
            None if b == b'>' => return Some(idx),
            None => {}
        }
    }
    None
}

fn parse_simple_run_at(slice: &str) -> Option<(SimpleRun, usize)> {
    if !slice.starts_with("<w:r") {
        return None;
    }
    let next_b = slice.as_bytes().get(4).copied()?;
    if !matches!(next_b, b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/') {
        return None;
    }
    let open_gt = find_tag_close_gt(slice)?;
    if slice[..=open_gt].ends_with("/>") {
        return None;
    }
    let inner_start = open_gt + 1;
    let close_rel = slice[inner_start..].find("</w:r>")?;
    let inner = &slice[inner_start..inner_start + close_rel];
    let total_len = inner_start + close_rel + "</w:r>".len();

    // Reject if a nested `<w:r>` somehow appeared before `</w:r>`.
    if find_next_run_open(inner).is_some() {
        return None;
    }

    let mut pos = 0usize;
    let inner_bytes = inner.as_bytes();
    while pos < inner_bytes.len() && matches!(inner_bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
        pos += 1;
    }

    let mut rpr_xml = String::new();
    if inner[pos..].starts_with("<w:rPr")
        && matches!(
            inner.as_bytes().get(pos + 6).copied(),
            Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')
        )
    {
        let rpr_gt = find_tag_close_gt(&inner[pos..])?;
        if inner[pos..=pos + rpr_gt].ends_with("/>") {
            pos += rpr_gt + 1;
        } else {
            let rpr_close = inner[pos + rpr_gt + 1..].find("</w:rPr>")?;
            let rpr_end = pos + rpr_gt + 1 + rpr_close + "</w:rPr>".len();
            rpr_xml = inner[pos..rpr_end].to_string();
            pos = rpr_end;
        }
    }

    let mut text = String::new();
    let mut saw_text_child = false;

    while pos < inner.len() {
        while pos < inner_bytes.len() && matches!(inner_bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
            pos += 1;
        }
        if pos >= inner.len() {
            break;
        }
        let rest = &inner[pos..];
        if rest.starts_with("<w:t")
            && matches!(
                rest.as_bytes().get(4).copied(),
                Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')
            )
        {
            let t_gt = find_tag_close_gt(rest)?;
            saw_text_child = true;
            if rest[..=t_gt].ends_with("/>") {
                pos += t_gt + 1;
            } else {
                let t_text_start = t_gt + 1;
                let t_close = rest[t_text_start..].find("</w:t>")?;
                let raw_t = &rest[t_text_start..t_text_start + t_close];
                text.push_str(&decode_xml_entities(raw_t));
                pos += t_text_start + t_close + "</w:t>".len();
            }
        } else if rest.starts_with("<w:noBreakHyphen")
            && matches!(
                rest.as_bytes().get(16).copied(),
                Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')
            )
        {
            let h_gt = find_tag_close_gt(rest)?;
            if !rest[..=h_gt].ends_with("/>") {
                return None;
            }
            saw_text_child = true;
            text.push('-');
            pos += h_gt + 1;
        } else {
            return None;
        }
    }

    if !saw_text_child {
        return None;
    }

    Some((SimpleRun { rpr_xml, text }, total_len))
}

fn rebuild_runs_with_replacements(
    runs: &[SimpleRun],
    ranges: &[(usize, usize)],
    matches: &[MatchSpan],
) -> String {
    let total_len = ranges.last().map(|&(_, e)| e).unwrap_or(0);
    let mut segments: Vec<(String, String)> = Vec::new();
    let mut push_seg = |rpr: &str, txt: &str| {
        if txt.is_empty() {
            return;
        }
        if let Some(last) = segments.last_mut()
            && last.0 == rpr
        {
            last.1.push_str(txt);
            return;
        }
        segments.push((rpr.to_string(), txt.to_string()));
    };

    let push_original_slice =
        |slice_start: usize, slice_end: usize, push: &mut dyn FnMut(&str, &str)| {
            if slice_start >= slice_end {
                return;
            }
            for (r, &(rs, re)) in runs.iter().zip(ranges.iter()) {
                let ov_start = slice_start.max(rs);
                let ov_end = slice_end.min(re);
                if ov_start < ov_end {
                    let local_s = ov_start - rs;
                    let local_e = ov_end - rs;
                    push(&r.rpr_xml, &r.text[local_s..local_e]);
                }
            }
        };

    let mut cursor = 0usize;
    for m in matches {
        push_original_slice(cursor, m.start, &mut push_seg);
        let style_run_idx = ranges
            .iter()
            .position(|&(rs, re)| m.start >= rs && m.start < re)
            .or_else(|| ranges.iter().rposition(|&(rs, _)| rs <= m.start))
            .unwrap_or(0);
        let rpr = runs
            .get(style_run_idx)
            .map(|r| r.rpr_xml.as_str())
            .unwrap_or("");
        push_seg(rpr, &m.replacement);
        cursor = m.end;
    }
    push_original_slice(cursor, total_len, &mut push_seg);

    let mut xml = String::new();
    for (rpr, text) in segments {
        xml.push_str("<w:r>");
        xml.push_str(&rpr);
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        for (idx, line) in normalized.split('\n').enumerate() {
            if idx > 0 {
                xml.push_str("<w:br/>");
            }
            if !line.is_empty() {
                xml.push_str("<w:t xml:space=\"preserve\">");
                xml.push_str(&encode_xml_text(line));
                xml.push_str("</w:t>");
            }
        }
        xml.push_str("</w:r>");
    }
    xml
}

pub(crate) fn decode_xml_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    while let Some(rel) = raw[cursor..].find('&') {
        let amp = cursor + rel;
        out.push_str(&raw[cursor..amp]);
        if let Some(semi_rel) = raw[amp + 1..].find(';') {
            let entity = &raw[amp + 1..amp + 1 + semi_rel];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                cursor = amp + 1 + semi_rel + 1;
                continue;
            }
        }
        out.push('&');
        cursor = amp + 1;
    }
    out.push_str(&raw[cursor..]);
    out
}

fn encode_xml_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' => out.push_str("    "),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

/// Extracts plain text from an OOXML story XML part (`word/document.xml`, `word/header*.xml`,
/// `word/footer*.xml`), ignoring `<w:del>` deleted tracked-change runs.
pub fn extract_story_plain_text(xml: &str) -> String {
    let slice = if let Some(b_start) = xml.find("<w:body")
        && let Some(b_gt) = xml[b_start..].find('>')
    {
        let start = b_start + b_gt + 1;
        let end = xml.rfind("</w:body>").unwrap_or(xml.len());
        if start <= end { &xml[start..end] } else { xml }
    } else {
        xml
    };

    let mut out = String::new();
    let mut cursor = 0usize;
    let mut del_depth = 0usize;

    while let Some(rel_lt) = slice[cursor..].find('<') {
        let lt = cursor + rel_lt;
        let rest = &slice[lt..];

        if rest.starts_with("</w:del>") {
            del_depth = del_depth.saturating_sub(1);
            cursor = lt + "</w:del>".len();
            continue;
        }
        if rest.starts_with("<w:del")
            && matches!(
                rest.as_bytes().get(6).copied(),
                Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')
            )
            && let Some(gt) = find_tag_close_gt(rest)
        {
            if !rest[..=gt].ends_with("/>") {
                del_depth += 1;
            }
            cursor = lt + gt + 1;
            continue;
        }
        if rest.starts_with("</w:p>") || rest.starts_with("</w:tr>") {
            out.push('\n');
            cursor = lt + 6;
            continue;
        }
        if del_depth == 0
            && rest.starts_with("<w:t")
            && matches!(
                rest.as_bytes().get(4).copied(),
                Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')
            )
            && let Some(gt) = find_tag_close_gt(rest)
        {
            if rest[..=gt].ends_with("/>") {
                cursor = lt + gt + 1;
                continue;
            }
            let t_start = gt + 1;
            if let Some(close_rel) = rest[t_start..].find("</w:t>") {
                out.push_str(&decode_xml_entities(&rest[t_start..t_start + close_rel]));
                cursor = lt + t_start + close_rel + "</w:t>".len();
                continue;
            }
        }
        if del_depth == 0 && rest.starts_with("<w:noBreakHyphen/>") {
            out.push('-');
            cursor = lt + "<w:noBreakHyphen/>".len();
            continue;
        }

        if let Some(gt) = find_tag_close_gt(rest) {
            cursor = lt + gt + 1;
        } else {
            break;
        }
    }

    out
}

pub fn is_replaceable_story_part(name: &str) -> bool {
    name == "word/document.xml"
        || (name.starts_with("word/header") && name.ends_with(".xml"))
        || (name.starts_with("word/footer") && name.ends_with(".xml"))
        || name == "word/footnotes.xml"
        || name == "word/endnotes.xml"
}

/// Fills placeholders in an existing `.docx` or `.dotx` template (coalescing fragmented `<w:r>`
/// runs across body, tables, headers, footers, and notes), validates that zero unresolved
/// placeholders remain, and writes the resulting `.docx` atomically to `output_path`.
pub fn fill_docx_template_file(
    template_path: &Path,
    output_path: &Path,
    placeholders: &BTreeMap<String, String>,
) -> std::result::Result<TemplateFillReport, String> {
    if !template_path.is_file() {
        return Err(format!(
            "template file not found: `{}`",
            template_path.display()
        ));
    }
    let pairs = expand_placeholder_pairs(placeholders);
    if pairs.is_empty() {
        return Err(
            "template `fill` mode requires a non-empty `placeholders` object mapping placeholder keys to values"
                .to_string(),
        );
    }
    for val in placeholders.values() {
        validate_no_unresolved_placeholders(val, false)?;
    }

    let file = File::open(template_path)
        .map_err(|e| format!("failed to open template `{}`: {e}", template_path.display()))?;
    let mut archive = ZipArchive::new(file).map_err(|e| {
        format!(
            "template `{}` is not a valid .docx/.dotx ZIP archive: {e}",
            template_path.display()
        )
    })?;

    let mut entries: Vec<(String, Vec<u8>)> = Vec::with_capacity(archive.len());
    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| format!("failed to read template entry #{idx}: {e}"))?;
        let name = entry.name().to_string();
        if entry.is_dir() || name.ends_with('/') {
            continue;
        }
        let mut data = Vec::with_capacity(entry.size().min(4 * 1024 * 1024) as usize);
        entry
            .read_to_end(&mut data)
            .map_err(|e| format!("failed reading template entry `{name}`: {e}"))?;
        entries.push((name, data));
    }

    if !entries.iter().any(|(n, _)| n == "word/document.xml") {
        return Err(format!(
            "template `{}` is missing required `word/document.xml`",
            template_path.display()
        ));
    }

    let mut replacements_applied = 0usize;
    let mut parts_modified = 0usize;
    let mut all_story_plain = String::new();

    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        let zopts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        for (name, bytes) in entries {
            if is_replaceable_story_part(&name) {
                let raw_xml = std::str::from_utf8(&bytes)
                    .map_err(|e| format!("template part `{name}` is not valid UTF-8: {e}"))?;
                let (updated_xml, cnt) = coalesce_and_replace_story_xml(raw_xml, &pairs);
                if cnt > 0 {
                    replacements_applied += cnt;
                    parts_modified += 1;
                }
                let plain = extract_story_plain_text(&updated_xml);
                if !plain.trim().is_empty() {
                    all_story_plain.push_str(&plain);
                    all_story_plain.push('\n');
                }
                zip.start_file(&name, zopts)
                    .map_err(|e| format!("failed to start zip entry `{name}`: {e}"))?;
                zip.write_all(updated_xml.as_bytes())
                    .map_err(|e| format!("failed to write zip entry `{name}`: {e}"))?;
            } else if name == "[Content_Types].xml" {
                let ct_str = String::from_utf8_lossy(&bytes);
                let final_ct = ct_str.replace(CT_TEMPLATE_MAIN, CT_DOCUMENT_MAIN);
                zip.start_file(&name, zopts)
                    .map_err(|e| format!("failed to start zip entry `{name}`: {e}"))?;
                zip.write_all(final_ct.as_bytes())
                    .map_err(|e| format!("failed to write zip entry `{name}`: {e}"))?;
            } else {
                zip.start_file(&name, zopts)
                    .map_err(|e| format!("failed to start zip entry `{name}`: {e}"))?;
                zip.write_all(&bytes)
                    .map_err(|e| format!("failed to write zip entry `{name}`: {e}"))?;
            }
        }

        zip.finish()
            .map_err(|e| format!("failed to finalize filled template .docx zip: {e}"))?;
    }

    if all_story_plain.trim().is_empty() {
        return Err(
            "filled template .docx has an empty document body; refusing to write an empty deliverable"
                .to_string(),
        );
    }
    validate_no_unresolved_placeholders(&all_story_plain, false)?;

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

    let out_bytes = cursor.into_inner();
    write_atomic_docx(output_path, &out_bytes)?;

    Ok(TemplateFillReport {
        output_path: output_path.to_path_buf(),
        bytes_written: out_bytes.len(),
        replacements_applied,
        parts_modified,
    })
}

pub(crate) fn write_atomic_docx(path: &Path, bytes: &[u8]) -> std::result::Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("output.docx");
    let tmp_path = parent.join(format!(
        ".{file_name}.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let mut f = File::create(&tmp_path)
        .map_err(|e| format!("failed to create temp file `{}`: {e}", tmp_path.display()))?;
    if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "failed to write temp docx `{}`: {e}",
            tmp_path.display()
        ));
    }
    drop(f);
    if let Err(rename_err) = fs::rename(&tmp_path, path) {
        if path.exists() {
            let _ = fs::remove_file(path);
            if let Err(e2) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!(
                    "failed to move generated docx into `{}`: {e2} (initial: {rename_err})",
                    path.display()
                ));
            }
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "failed to move generated docx into `{}`: {rename_err}",
                path.display()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_split_runs_across_rsid_and_prooferr_while_preserving_rpr() {
        let xml = concat!(
            "<w:p>",
            "<w:r w:rsidR=\"001\"><w:rPr><w:b/></w:rPr><w:t xml:space=\"preserve\">Kính gửi: {{</w:t></w:r>",
            "<w:proofErr w:type=\"spellStart\"/>",
            "<w:r w:rsidR=\"002\"><w:rPr><w:b/></w:rPr><w:t>TEN_KHACH</w:t></w:r>",
            "<w:proofErr w:type=\"spellEnd\"/>",
            "<w:r w:rsidR=\"003\"><w:rPr><w:b/></w:rPr><w:t>_HANG}}, mã </w:t></w:r>",
            "<w:r w:rsidR=\"004\"><w:rPr><w:i/></w:rPr><w:t>&lt;&lt;MA</w:t><w:noBreakHyphen/><w:t>HD&gt;&gt;</w:t></w:r>",
            "</w:p>",
        );

        let mut map = BTreeMap::new();
        map.insert(
            "TEN_KHACH_HANG".to_string(),
            "Công ty Cổ phần FPT & Đối tác".to_string(),
        );
        map.insert("MA-HD".to_string(), "HĐ-2026/12-EAA".to_string());
        let pairs = expand_placeholder_pairs(&map);

        let (updated, count) = coalesce_and_replace_story_xml(xml, &pairs);
        assert_eq!(count, 2);
        assert!(updated.contains("Kính gửi: Công ty Cổ phần FPT &amp; Đối tác, mã "));
        assert!(updated.contains("<w:rPr><w:i/></w:rPr><w:t xml:space=\"preserve\">HĐ-2026/12-EAA</w:t>"));
        assert!(!updated.contains("TEN_KHACH"));
        assert!(!updated.contains("MA</w:t>"));
    }

    #[test]
    fn guard_rejects_skeleton_and_placeholders_but_allows_code_spans_and_real_vietnamese() {
        assert!(validate_no_unresolved_placeholders(
            "# Báo cáo vĩ mô\n\nGiá dầu WTI đạt **81,73 USD/thùng** ngày 21/12/2026.\n\n```rust\nlet tpl = \"{{allowed_in_code}}\";\n```\nDùng biến `{{inline_code}}` trong mẫu.",
            true
        ).is_ok());

        for bad in [
            "Giá dầu Brent: [Giá] USD/bbl",
            "Nguồn 1: Tiêu đề – ngày đăng DD/MM/YYYY",
            "1. Tóm tắt điều hành\nchưa có dữ liệu công bố",
            "Báo cáo (Ngày 22-12-2026 – Dữ liệu mẫu – Vui lòng cập nhật giá thực tế)",
            "Dự báo quý IV: <<Giá WTI Tháng 9>> USD",
            "Kính gửi {{TEN_DOANH_NGHIEP}},",
            "Tổng giá trị hợp đồng: ${CONTRACT_VALUE}",
        ] {
            assert!(
                validate_no_unresolved_placeholders(bad, true).is_err(),
                "expected placeholder rejection for: {bad}"
            );
        }
    }
}
