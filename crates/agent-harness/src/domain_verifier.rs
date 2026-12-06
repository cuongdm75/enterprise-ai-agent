use crate::verifier::VerificationIssue;

pub const SVG_CHAR_WIDTH_RATIO: f64 = 0.6;
pub const SRT_MAX_LINE_CHARS: usize = 42;

pub fn verify_domain_file(file_path: &str, ext: &str, content: &str) -> Vec<VerificationIssue> {
    match ext {
        "svg" => verify_svg(file_path, content),
        "srt" => verify_srt(file_path, content),
        "csv" => verify_csv(file_path, content),
        _ => Vec::new(),
    }
}

fn issue(file_path: &str, message: impl Into<String>) -> VerificationIssue {
    VerificationIssue {
        file_path: file_path.to_string(),
        message: message.into(),
    }
}

fn extract_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    for quote in ['"', '\''] {
        let needle = format!("{name}={quote}");
        if let Some(pos) = tag.find(&needle) {
            let rest = &tag[pos + needle.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(&rest[..end]);
            }
        }
    }
    None
}

fn unescape_xml(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn strip_inner_xml_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn extract_font_size(open_tag: &str) -> f64 {
    if let Some(fs) = extract_attr(open_tag, "font-size")
        .map(|s| s.trim().trim_end_matches("px"))
        .and_then(|s| s.parse::<f64>().ok())
    {
        return fs;
    }
    if let Some(style) = extract_attr(open_tag, "style") {
        for decl in style.split(';') {
            if let Some((k, v)) = decl.split_once(':')
                && k.trim().eq_ignore_ascii_case("font-size")
                && let Ok(fs) = v.trim().trim_end_matches("px").parse::<f64>()
            {
                return fs;
            }
        }
    }
    16.0
}

fn split_csv_row(line: &str) -> Vec<String> {
    let mut cols = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                if in_quotes && chars.peek() == Some(&'"') {
                    cur.push('"');
                    chars.next();
                } else {
                    in_quotes = !in_quotes;
                }
            }
            ',' if !in_quotes => {
                cols.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    cols.push(cur.trim().to_string());
    cols
}

fn parse_svg_dim(raw: Option<&str>) -> Result<Option<f64>, ()> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if s.ends_with('%') {
        let num = s.trim_end_matches('%').trim().parse::<f64>().map_err(|_| ())?;
        return if num.is_finite() && num > 0.0 {
            Ok(None)
        } else {
            Err(())
        };
    }
    let cleaned = s
        .trim_end_matches("px")
        .trim_end_matches("pt")
        .trim_end_matches("pc")
        .trim_end_matches("cm")
        .trim_end_matches("mm")
        .trim_end_matches("in")
        .trim();
    let val = cleaned.parse::<f64>().map_err(|_| ())?;
    if val.is_finite() && val > 0.0 {
        Ok(Some(val))
    } else {
        Err(())
    }
}

fn split_tspan_segments(inner_xml: &str, parent_font_size: f64) -> Vec<(String, f64)> {
    if !inner_xml.contains("<tspan") {
        let text = unescape_xml(strip_inner_xml_tags(inner_xml).trim());
        return vec![(text, parent_font_size)];
    }
    let mut segments = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = inner_xml[cursor..].find("<tspan") {
        let start = cursor + rel;
        let Some(gt_rel) = inner_xml[start..].find('>') else {
            break;
        };
        let open = &inner_xml[start..start + gt_rel + 1];
        let body_start = start + gt_rel + 1;
        if open.trim_end().ends_with("/>") {
            cursor = body_start;
            continue;
        }
        let Some(close_rel) = inner_xml[body_start..].find("</tspan>") else {
            break;
        };
        let seg_fs = if extract_attr(open, "font-size").is_some()
            || extract_attr(open, "style").is_some_and(|s| s.contains("font-size"))
        {
            extract_font_size(open)
        } else {
            parent_font_size
        };
        let seg_text = unescape_xml(strip_inner_xml_tags(&inner_xml[body_start..body_start + close_rel]).trim());
        if !seg_text.is_empty() {
            segments.push((seg_text, seg_fs));
        }
        cursor = body_start + close_rel + "</tspan>".len();
    }
    if segments.is_empty() {
        let fallback = unescape_xml(strip_inner_xml_tags(inner_xml).trim());
        vec![(fallback, parent_font_size)]
    } else {
        segments
    }
}

pub fn verify_svg(file_path: &str, content: &str) -> Vec<VerificationIssue> {
    let mut issues = Vec::new();
    if content.contains("[TODO]") || content.contains("{{") {
        issues.push(issue(
            file_path,
            "SVG contains unresolved placeholder ([TODO] or {{)",
        ));
    }

    let Some(svg_start) = content.find("<svg") else {
        issues.push(issue(file_path, "SVG missing opening <svg> tag"));
        return issues;
    };
    if !content.contains("</svg>") {
        issues.push(issue(file_path, "SVG missing closing </svg> tag"));
    }
    let Some(tag_end_rel) = content[svg_start..].find('>') else {
        issues.push(issue(file_path, "SVG malformed <svg> opening tag"));
        return issues;
    };
    let root_tag = &content[svg_start..svg_start + tag_end_rel + 1];

    let parsed_width = parse_svg_dim(extract_attr(root_tag, "width"));
    if parsed_width.is_err() {
        issues.push(issue(file_path, "SVG root `width` must be numeric and > 0"));
    }
    let parsed_height = parse_svg_dim(extract_attr(root_tag, "height"));
    if parsed_height.is_err() {
        issues.push(issue(
            file_path,
            "SVG root `height` must be numeric and > 0",
        ));
    }

    let width = parsed_width.ok().flatten();
    let height = parsed_height.ok().flatten();
    let mut vb_width = width.unwrap_or(0.0);
    let mut has_valid_vb = false;
    match extract_attr(root_tag, "viewBox") {
        None => issues.push(issue(file_path, "SVG missing required `viewBox` attribute")),
        Some(vb) => {
            let nums: Vec<f64> = vb
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|p| !p.is_empty())
                .filter_map(|p| p.parse::<f64>().ok())
                .collect();
            if nums.len() != 4 || nums[2] <= 0.0 || nums[3] <= 0.0 {
                issues.push(issue(file_path, format!("SVG invalid viewBox `{vb}`")));
            } else {
                vb_width = nums[2];
                has_valid_vb = true;
            }
        }
    }
    if width.is_none() && !has_valid_vb && parsed_width.is_ok() {
        issues.push(issue(file_path, "SVG root `width` must be numeric and > 0"));
    }
    if height.is_none() && !has_valid_vb && parsed_height.is_ok() {
        issues.push(issue(
            file_path,
            "SVG root `height` must be numeric and > 0",
        ));
    }

    let mut search_from = 0usize;
    while let Some(rel) = content[search_from..].find("<text") {
        let start = search_from + rel;
        let Some(gt_rel) = content[start..].find('>') else {
            issues.push(issue(file_path, "SVG malformed <text> opening tag"));
            break;
        };
        let open_tag = &content[start..start + gt_rel + 1];
        if open_tag.trim_end().ends_with("/>") {
            search_from = start + gt_rel + 1;
            continue;
        }
        let body_start = start + gt_rel + 1;
        let Some(close_rel) = content[body_start..].find("</text>") else {
            issues.push(issue(file_path, "SVG <text> missing closing </text>"));
            break;
        };
        let inner_slice = &content[body_start..body_start + close_rel];
        let parent_fs = extract_font_size(open_tag);
        let skip_fit_check = open_tag.contains("textLength=") || open_tag.contains("scale(");
        let segments = split_tspan_segments(inner_slice, parent_fs);
        if segments.iter().all(|(t, _)| t.is_empty()) {
            issues.push(issue(file_path, "SVG contains empty <text> element"));
        } else if vb_width > 0.0 && !skip_fit_check {
            for (seg_text, seg_fs) in segments {
                if seg_text.is_empty() {
                    continue;
                }
                let est_width = (seg_text.chars().count() as f64) * seg_fs * SVG_CHAR_WIDTH_RATIO;
                if est_width > vb_width * 0.95 {
                    issues.push(issue(
                        file_path,
                        format!(
                            "SVG text tràn khung: `{seg_text}` (~{est_width:.1}px > {:.1}px)",
                            vb_width * 0.95
                        ),
                    ));
                }
            }
        }
        search_from = body_start + close_rel + "</text>".len();
    }

    issues
}

fn parse_srt_timestamp(s: &str) -> Option<u64> {
    let s = s.trim();
    let (hms, ms_str) = s.split_once(',').or_else(|| s.split_once('.'))?;
    if ms_str.len() != 3 {
        return None;
    }
    let ms: u64 = ms_str.parse().ok()?;
    let parts: Vec<&str> = hms.split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    let h: u64 = parts[0].parse().ok()?;
    let m: u64 = parts[1].parse().ok()?;
    let sec: u64 = parts[2].parse().ok()?;
    if m >= 60 || sec >= 60 || ms >= 1000 {
        return None;
    }
    Some(((h * 3600 + m * 60 + sec) * 1000) + ms)
}

pub fn verify_srt(file_path: &str, content: &str) -> Vec<VerificationIssue> {
    let mut issues = Vec::new();
    let cleaned = content.trim_start_matches('\u{FEFF}');
    let mut blocks: Vec<Vec<&str>> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in cleaned.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.trim().is_empty() {
            if !current.is_empty() {
                blocks.push(current);
                current = Vec::new();
            }
        } else {
            current.push(trimmed);
        }
    }
    if !current.is_empty() {
        blocks.push(current);
    }

    if blocks.is_empty() {
        issues.push(issue(file_path, "SRT file contains no subtitle cues"));
        return issues;
    }

    let mut prev_end_ms: Option<u64> = None;
    for (idx, lines) in blocks.iter().enumerate() {
        let expected_no = idx + 1;
        if lines.len() < 3 {
            issues.push(issue(
                file_path,
                format!("SRT cue #{expected_no} incomplete (requires index, timecode, text)"),
            ));
            continue;
        }
        match lines[0].trim().parse::<usize>() {
            Ok(n) if n == expected_no => {}
            _ => issues.push(issue(
                file_path,
                format!(
                    "SRT cue number mismatch: expected {expected_no}, found `{}`",
                    lines[0].trim()
                ),
            )),
        }

        let Some((start_raw, end_raw)) = lines[1].split_once("-->") else {
            issues.push(issue(
                file_path,
                format!("SRT cue #{expected_no} invalid timecode separator"),
            ));
            continue;
        };
        let (Some(start_ms), Some(end_ms)) =
            (parse_srt_timestamp(start_raw), parse_srt_timestamp(end_raw))
        else {
            issues.push(issue(
                file_path,
                format!(
                    "SRT cue #{expected_no} invalid timecode format `{}`",
                    lines[1].trim()
                ),
            ));
            continue;
        };
        if start_ms >= end_ms {
            issues.push(issue(
                file_path,
                format!("SRT cue #{expected_no} start >= end"),
            ));
        }
        if let Some(prev) = prev_end_ms
            && start_ms < prev
        {
            issues.push(issue(
                file_path,
                format!("SRT cue #{expected_no} overlaps previous cue ({start_ms}ms < {prev}ms)"),
            ));
        }
        prev_end_ms = Some(end_ms);

        let text_lines = &lines[2..];
        let all_empty = text_lines.iter().all(|l| l.trim().is_empty());
        if all_empty {
            issues.push(issue(
                file_path,
                format!("SRT cue #{expected_no} has empty subtitle text"),
            ));
        }
        for tl in text_lines {
            let count = tl.trim().chars().count();
            if count > SRT_MAX_LINE_CHARS {
                issues.push(issue(
                    file_path,
                    format!(
                        "SRT cue #{expected_no} line exceeds {SRT_MAX_LINE_CHARS} chars ({count} chars)"
                    ),
                ));
            }
        }
    }

    issues
}

pub fn verify_csv(file_path: &str, content: &str) -> Vec<VerificationIssue> {
    let mut issues = Vec::new();
    let cleaned = content.trim_start_matches('\u{FEFF}');
    let mut lines = cleaned.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(header) = lines.next() else {
        return issues;
    };
    let header_lower = header.to_ascii_lowercase();

    if header_lower.starts_with("item,qty,price,total") {
        let mut sum_totals = 0.0_f64;
        let mut row_count = 0usize;
        let mut found_grand: Option<f64> = None;

        for (idx, line) in lines.enumerate() {
            let line_no = idx + 2;
            let cols = split_csv_row(line);
            if cols.len() < 4 {
                issues.push(issue(
                    file_path,
                    format!("CSV line {line_no} malformed (expected at least 4 columns)"),
                ));
                continue;
            }
            let item_str = cols[0].trim();
            let qty_str = cols[1].trim();
            let price_str = cols[2].trim();
            let total_str = cols[3].trim();

            if item_str.eq_ignore_ascii_case("GRAND_TOTAL") {
                match total_str.parse::<f64>() {
                    Ok(gt) if gt.is_finite() => found_grand = Some(gt),
                    _ => issues.push(issue(
                        file_path,
                        format!("CSV GRAND_TOTAL invalid `{total_str}`"),
                    )),
                }
                continue;
            }

            let item_lower = item_str.to_ascii_lowercase();
            let is_adjustment_row = matches!(
                item_lower.as_str(),
                "discount" | "tax" | "vat" | "shipping" | "subtotal" | "fee"
            );
            if is_adjustment_row && qty_str.is_empty() && price_str.is_empty() {
                if let Ok(adj) = total_str.parse::<f64>()
                    && adj.is_finite()
                {
                    if item_lower != "subtotal" {
                        sum_totals += adj;
                    }
                    row_count += 1;
                }
                continue;
            }

            let Ok(qty) = qty_str.parse::<f64>() else {
                issues.push(issue(
                    file_path,
                    format!("CSV line {line_no} invalid qty `{qty_str}`"),
                ));
                continue;
            };
            let Ok(price) = price_str.parse::<f64>() else {
                issues.push(issue(
                    file_path,
                    format!("CSV line {line_no} invalid price `{price_str}`"),
                ));
                continue;
            };
            let Ok(total) = total_str.parse::<f64>() else {
                issues.push(issue(
                    file_path,
                    format!("CSV line {line_no} invalid total `{total_str}`"),
                ));
                continue;
            };

            if qty < 0.0 {
                issues.push(issue(
                    file_path,
                    format!("CSV line {line_no} negative qty {qty}"),
                ));
            }
            if (total - qty * price).abs() > 0.01 {
                issues.push(issue(
                    file_path,
                    format!("CSV line {line_no} total mismatch: {total} != {qty} * {price}"),
                ));
            }
            sum_totals += total;
            row_count += 1;
        }

        if let Some(gt) = found_grand {
            let tol = 0.01 * (row_count.max(1) as f64);
            if (gt - sum_totals).abs() > tol {
                issues.push(issue(
                    file_path,
                    format!("CSV GRAND_TOTAL mismatch: expected {sum_totals:.2}, found {gt:.2}"),
                ));
            }
        }
    } else if header_lower == "part,material,qty,mass_kg" {
        for (idx, line) in lines.enumerate() {
            let line_no = idx + 2;
            let cols = split_csv_row(line);
            if cols.len() != 4 {
                issues.push(issue(
                    file_path,
                    format!("BOM CSV line {line_no} malformed (expected 4 columns)"),
                ));
                continue;
            }
            match cols[2].trim().parse::<u64>() {
                Ok(q) if q > 0 => {}
                _ => issues.push(issue(
                    file_path,
                    format!("BOM CSV line {line_no} qty must be positive integer"),
                )),
            }
            match cols[3].trim().parse::<f64>() {
                Ok(m) if m.is_finite() && m >= 0.0 => {}
                _ => issues.push(issue(
                    file_path,
                    format!("BOM CSV line {line_no} mass_kg must be >= 0"),
                )),
            }
        }
    }

    issues
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_pass_and_overflow_fail() {
        let good = r##"<svg width="1080" height="1080" viewBox="0 0 1080 1080" xmlns="http://www.w3.org/2000/svg"><rect width="1080" height="1080" fill="#C8102E"/><text x="540" y="500" font-size="60">Tet Sum Vay 2027</text></svg>"##;
        assert!(verify_svg("good.svg", good).is_empty());

        let overflow = r#"<svg width="400" height="400" viewBox="0 0 400 400"><text font-size="96">This Headline Is Way Too Wide</text></svg>"#;
        let errs = verify_svg("bad.svg", overflow);
        assert!(
            errs.iter()
                .any(|e| e.message.contains("SVG text tràn khung"))
        );
    }

    #[test]
    fn srt_pass_and_overlap_fail() {
        let good = "1\n00:00:00,000 --> 00:00:04,500\nTet nay sum vay tron ven\n\n2\n00:00:05,000 --> 00:00:09,500\nUu dai 30% cho moi don hang\n";
        assert!(verify_srt("good.srt", good).is_empty());

        let overlap = "1\n00:00:00,000 --> 00:00:06,000\nLine one\n\n2\n00:00:05,000 --> 00:00:09,000\nLine two\n";
        let errs = verify_srt("bad.srt", overlap);
        assert!(errs.iter().any(|e| e.message.contains("overlaps")));
    }

    #[test]
    fn quote_and_bom_csv_pass_and_fail() {
        let flow1 = "item,qty,price,total\nServer License,2,1500,3000.00\nSetup Service,1,800,800.00\nAnnual Support,3,300,900.00\nGRAND_TOTAL,,,4700.00\n";
        assert!(verify_csv("quote.csv", flow1).is_empty());

        let bad_grand =
            "item,qty,price,total\nServer License,2,1500,3000.00\nGRAND_TOTAL,,,9999.00\n";
        let errs = verify_csv("bad.csv", bad_grand);
        assert!(
            errs.iter()
                .any(|e| e.message.contains("GRAND_TOTAL mismatch"))
        );

        let bom_ok = "part,material,qty,mass_kg\nBase Plate,SS400,2,4.500\n";
        assert!(verify_csv("bom.csv", bom_ok).is_empty());

        let bom_bad = "part,material,qty,mass_kg\nBase Plate,SS400,0,-1.0\n";
        assert_eq!(verify_csv("bom_bad.csv", bom_bad).len(), 2);

        // Quoted comma inside item & adjustment row
        let quoted_csv = "item,qty,price,total\n\"Server, Dual CPU\",2,1500,3000.00\nDiscount,,,-200.00\nGRAND_TOTAL,,,2800.00\n";
        assert!(verify_csv("quoted.csv", quoted_csv).is_empty());
    }

    #[test]
    fn svg_tspan_multiline_and_percentage_width_do_not_false_positive() {
        let multiline = r#"<svg width="100%" height="100%" viewBox="0 0 600 400" xmlns="http://www.w3.org/2000/svg"><text x="20" y="60" font-size="24"><tspan x="20" dy="0">Quarterly Revenue Overview</tspan><tspan x="20" dy="30">APAC &amp; Enterprise Segment</tspan></text></svg>"#;
        assert!(verify_svg("multi.svg", multiline).is_empty());
    }

    #[test]
    fn srt_handles_bom_and_whitespace_blank_lines() {
        let srt = "\u{FEFF}1\r\n00:00:00.000 --> 00:00:02.500\r\nXin chao\r\n \r\n2\r\n00:00:03,000 --> 00:00:05,000\r\nTam biet\r\n";
        assert!(verify_srt("bom.srt", srt).is_empty());
    }
}
