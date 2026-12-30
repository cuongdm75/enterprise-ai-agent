use dom_smoothie::{Config, Readability, dom_query::Document};
use htmd::{
    HtmlToMarkdown,
    options::{BulletListMarker, CodeBlockStyle, HeadingStyle, Options},
};
use scraper::{Html, Selector};
use url::Url;

use crate::error::{ResearchError, Result};
use crate::types::PageMetadata;
use crate::url_utils::extract_domain;

const CORE_NOISE_SELECTORS: &[&str] = &[
    "script",
    "style",
    "nav",
    "aside",
    "footer",
    "noscript",
    "iframe",
    "svg",
    "[role=\"banner\"]",
    "[role=\"navigation\"]",
    "[role=\"contentinfo\"]",
    "[role=\"dialog\"]",
    "[aria-label*=\"breadcrumb\"]",
    "[aria-label*=\"Breadcrumb\"]",
    "[aria-label*=\"cookie\"]",
    "[aria-label*=\"Cookie\"]",
    "[aria-label*=\"consent\"]",
    "[aria-label*=\"Consent\"]",
    ".cookie-banner",
    ".cookie-consent",
    ".cookie-notice",
    ".cookie-popup",
    "#cookie-banner",
    "#cookie-consent",
    "#cookie-notice",
    "#onetrust-consent-sdk",
    ".onetrust-pc-dark-filter",
    ".qc-cmp2-container",
    ".gdpr-banner",
    ".consent-banner",
    ".cc-window",
    ".breadcrumb",
    ".breadcrumbs",
    ".skip-link",
    ".sr-only",
    ".visually-hidden",
];

const HEADER_TAG_SELECTOR: &str = "header";

fn strip_noise_elements(doc: &Document, strip_headers: bool) {
    for selector in CORE_NOISE_SELECTORS {
        doc.select(selector).remove();
    }
    if strip_headers {
        // Strip site-level headers when dedicated main/article content exists,
        // or when removing <header> leaves non-empty body text.
        let has_semantic_main =
            doc.select("main").exists() || doc.select("article").exists();
        if has_semantic_main {
            let main_has_text = doc.select("main").text().trim().len() > 0
                || doc.select("article").text().trim().len() > 0;
            if main_has_text {
                doc.select(HEADER_TAG_SELECTOR).remove();
                return;
            }
        }
        // Compare non-whitespace text length without cloning/re-parsing the full DOM.
        let body = doc.select("body");
        if body.exists() {
            let body_non_ws = body.text().chars().filter(|c| !c.is_whitespace()).count();
            if body_non_ws > 0 {
                let header_non_ws: usize = doc
                    .select("header:not(header header)")
                    .iter()
                    .map(|h| h.text().chars().filter(|c| !c.is_whitespace()).count())
                    .sum();
                if body_non_ws > header_non_ws {
                    doc.select(HEADER_TAG_SELECTOR).remove();
                }
            }
        }
    }
}

/// Extracts the `charset` parameter from an HTTP `Content-Type` header value.
pub fn extract_charset_from_content_type(header: &str) -> Option<String> {
    for part in header.split(';').skip(1) {
        let trimmed = part.trim();
        let Some((name, value)) = trimmed.split_once('=') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("charset") {
            let cleaned = value
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .trim()
                .to_ascii_lowercase();
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
    }
    None
}

/// Scans the leading bytes of an HTML document for `<meta charset="...">` or
/// `<meta http-equiv="content-type" content="...; charset=...">`.
pub fn detect_html_meta_charset(bytes: &[u8]) -> Option<String> {
    let sample_len = bytes.len().min(4096);
    let sample = String::from_utf8_lossy(&bytes[..sample_len]);
    let lower = sample.to_ascii_lowercase();

    let mut search_from = 0usize;
    while let Some(rel_idx) = lower[search_from..].find("<meta") {
        let start = search_from + rel_idx;
        let Some(end_rel) = lower[start..].find('>') else {
            break;
        };
        let end = start + end_rel + 1;
        let tag_lower = &lower[start..end];
        let tag_orig = &sample[start..end];
        search_from = end;

        if let Some(val) = extract_attr_value(tag_lower, tag_orig, "charset") {
            let cleaned = val.trim().to_ascii_lowercase();
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
        if tag_lower.contains("content-type") {
            if let Some(content) = extract_attr_value(tag_lower, tag_orig, "content") {
                if let Some(cs) = extract_charset_from_content_type(&content) {
                    return Some(cs);
                }
            }
        }
    }

    None
}

fn extract_attr_value<'a>(tag_lower: &str, tag_orig: &'a str, attr: &str) -> Option<&'a str> {
    let mut pos = 0usize;
    while let Some(rel) = tag_lower[pos..].find(attr) {
        let idx = pos + rel;
        let before_ok = idx == 0
            || matches!(
                tag_lower.as_bytes()[idx - 1],
                b' ' | b'\t' | b'\r' | b'\n' | b'/'
            );
        let after_idx = idx + attr.len();
        pos = after_idx;
        if !before_ok {
            continue;
        }
        let rest = tag_lower[after_idx..].trim_start();
        if !rest.starts_with('=') {
            continue;
        }
        let eq_offset = tag_lower.len() - rest.len() + 1;
        let val_start_ws = &tag_orig[eq_offset..];
        let trimmed_len = val_start_ws.len() - val_start_ws.trim_start().len();
        let val_slice = &val_start_ws[trimmed_len..];
        if val_slice.is_empty() {
            return None;
        }
        let first = val_slice.as_bytes()[0];
        if first == b'"' || first == b'\'' {
            let quote = first as char;
            let inner = &val_slice[1..];
            let end = inner.find(quote).unwrap_or(inner.len());
            return Some(&inner[..end]);
        }
        let end = val_slice
            .find(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/')
            .unwrap_or(val_slice.len());
        return Some(&val_slice[..end]);
    }
    None
}

/// Decodes raw response bytes into UTF-8 honoring BOMs, the HTTP `Content-Type`
/// header charset parameter, and HTML `<meta charset>` declarations.
pub fn decode_bytes_with_charset(bytes: &[u8], content_type_header: Option<&str>) -> String {
    if bytes.is_empty() {
        return String::new();
    }

    // BOM checks take precedence per the Encoding Standard.
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16_le(rest);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16_be(rest);
    }

    let charset = content_type_header
        .and_then(extract_charset_from_content_type)
        .or_else(|| detect_html_meta_charset(bytes));

    match charset.as_deref() {
        Some("utf-16") | Some("utf-16le") | Some("utf16le") => decode_utf16_le(bytes),
        Some("utf-16be") | Some("utf16be") => decode_utf16_be(bytes),
        Some("windows-1252") | Some("cp1252") | Some("iso-8859-1") | Some("iso_8859-1")
        | Some("iso8859-1") | Some("latin1") | Some("latin-1") => decode_windows_1252(bytes),
        _ => match std::str::from_utf8(bytes) {
            Ok(s) => s.to_string(),
            Err(_) => String::from_utf8_lossy(bytes).into_owned(),
        },
    }
}

fn decode_utf16_le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_utf16_be(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|chunk| u16::from_be_bytes([chunk[0], chunk[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_windows_1252(bytes: &[u8]) -> String {
    const HIGH_MAP: [char; 32] = [
        '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}',
        '\u{017D}', '\u{008F}', '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}',
        '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}',
        '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
    ];
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if (0x80..=0x9F).contains(&b) {
            out.push(HIGH_MAP[(b - 0x80) as usize]);
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Detects anti-bot challenges, CAPTCHAs, JS-required shells, login walls, and soft-404
/// pages while avoiding false positives on legitimate long-form articles.
pub fn detect_page_challenge(
    html: &str,
    markdown: &str,
    title: Option<&str>,
) -> Option<&'static str> {
    let html_lower = html.to_ascii_lowercase();
    let md_trimmed = markdown.trim();
    let md_len = md_trimmed.len();
    let md_lower = md_trimmed.to_ascii_lowercase();
    let title_lower = title.unwrap_or("").trim().to_ascii_lowercase();

    // Strong anti-bot / Cloudflare / WAF signatures.
    if html_lower.contains("cf-turnstile")
        || html_lower.contains("challenges.cloudflare.com/turnstile")
    {
        return Some("cloudflare_turnstile");
    }
    if html_lower.contains("cf-browser-verification")
        || html_lower.contains("/cdn-cgi/challenge-platform")
        || html_lower.contains("__cf_chl_")
        || title_lower.contains("just a moment...")
        || title_lower.contains("attention required! | cloudflare")
        || (md_len < 900
            && (md_lower.contains("checking your browser before accessing")
                || md_lower.contains("performing security verification")
                || md_lower.contains("enable javascript and cookies to continue")))
    {
        return Some("cloudflare_challenge");
    }

    if html_lower.contains("datadome") || html_lower.contains("captcha-delivery.com") {
        return Some("datadome");
    }
    if html_lower.contains("px-captcha") || html_lower.contains("perimeterx") {
        return Some("perimeterx");
    }
    if html_lower.contains("_incapsula_resource") || html_lower.contains("incapsula incident id") {
        return Some("incapsula");
    }

    if (html_lower.contains("g-recaptcha")
        || html_lower.contains("h-captcha")
        || html_lower.contains("/sorry/index"))
        && md_len < 700
    {
        return Some("captcha");
    }

    if md_len < 700
        && (md_lower.contains("pardon our interruption")
            || md_lower.contains("verify you are human")
            || md_lower.contains("are you a robot")
            || md_lower.contains("unusual traffic from your computer network")
            || md_lower.contains("automated requests"))
    {
        return Some("bot_block");
    }

    if md_len < 450
        && (title_lower == "access denied"
            || title_lower.starts_with("access denied")
            || title_lower.contains("403 forbidden")
            || md_lower.contains("you don't have permission to access"))
    {
        return Some("access_denied");
    }

    // JS-required empty shells.
    if md_len < 500
        && (md_lower.contains("please enable javascript")
            || md_lower.contains("you need to enable javascript to run this app")
            || md_lower.contains("javascript is required")
            || html_lower.contains("http-equiv=\"refresh\" content=\"0;url=/sorry"))
    {
        return Some("js_required");
    }

    // Login / paywall gates (only when visible body is short).
    if md_len < 800
        && (md_lower.contains("sign in to continue")
            || md_lower.contains("log in to continue")
            || md_lower.contains("create a free account to continue")
            || md_lower.contains("subscribe to continue reading")
            || md_lower.contains("this content is for subscribers only")
            || md_lower.contains("members-only story")
            || (md_len < 400
                && (title_lower == "sign in"
                    || title_lower == "log in"
                    || title_lower == "login"
                    || title_lower.starts_with("sign in -")
                    || title_lower.starts_with("log in -"))))
    {
        return Some("login_wall");
    }

    // Soft-404 pages (short body + explicit not-found cues).
    if md_len < 700
        && (title_lower.starts_with("404")
            || title_lower.contains("404 not found")
            || title_lower.contains("page not found")
            || title_lower.contains("không tìm thấy trang")
            || md_lower.contains("the page you requested could not be found")
            || md_lower.contains("this page doesn't exist")
            || md_lower.contains("page you are looking for doesn't exist")
            || (md_len < 250 && md_lower.contains("404") && md_lower.contains("not found")))
    {
        return Some("soft_404");
    }

    None
}

/// Extracts structured metadata from raw HTML, resolving relative URLs against `page_url`.
pub fn extract_metadata(html: &str, page_url: &Url) -> PageMetadata {
    let doc = Html::parse_document(html);

    let title = select_first_text(&doc, "title")
        .or_else(|| select_first_attr(&doc, r#"meta[property="og:title"]"#, "content"));

    let author = select_first_attr(&doc, r#"meta[name="author"]"#, "content")
        .or_else(|| select_first_attr(&doc, r#"meta[property="article:author"]"#, "content"));

    let published_at =
        select_first_attr(&doc, r#"meta[property="article:published_time"]"#, "content")
            .or_else(|| select_first_attr(&doc, r#"meta[name="date"]"#, "content"))
            .or_else(|| select_first_attr(&doc, "time[datetime]", "datetime"));

    let description = select_first_attr(&doc, r#"meta[name="description"]"#, "content")
        .or_else(|| select_first_attr(&doc, r#"meta[property="og:description"]"#, "content"));

    let canonical_url = select_first_attr(&doc, r#"link[rel="canonical"]"#, "href")
        .and_then(|href| resolve_relative_url(page_url, &href));

    let favicon_url = select_first_attr(&doc, r#"link[rel*="icon"]"#, "href")
        .and_then(|href| resolve_relative_url(page_url, &href));

    PageMetadata {
        title,
        author,
        published_at,
        description,
        canonical_url,
        favicon_url,
        domain: extract_domain(page_url),
    }
}

/// Extracts page metadata and converts the main readable content of `html` to clean Markdown.
///
/// Runs `dom_smoothie::Readability` first; if Readability declines minimal or tabular pages,
/// falls back to `<main>`, `<article>`, or `<body>` after stripping non-content noise tags.
pub fn html_to_clean_markdown(html: &str, page_url: &Url) -> Result<(PageMetadata, String)> {
    let mut metadata = extract_metadata(html, page_url);

    // Pre-strip cookie/consent/banner/breadcrumb/SVG/site-header noise before Readability
    // so Readability cannot mistake banners or chrome headers for article content.
    let preclean_doc = Document::from(html);
    strip_noise_elements(&preclean_doc, true);
    let preclean_html = preclean_doc.html().to_string();

    let cleaned_html = match extract_with_readability(&preclean_html, page_url, &mut metadata) {
        Some(article_html) => article_html,
        None => extract_fallback_html(&preclean_html),
    };

    let converter = HtmlToMarkdown::builder()
        .options(Options {
            heading_style: HeadingStyle::Atx,
            code_block_style: CodeBlockStyle::Fenced,
            bullet_list_marker: BulletListMarker::Dash,
            ..Options::default()
        })
        .skip_tags(vec![
            "script", "style", "noscript", "iframe", "nav", "aside", "footer", "svg",
        ])
        .build();

    let raw_markdown = converter.convert(&cleaned_html).map_err(|err| {
        ResearchError::ParseError(format!("HTML to Markdown conversion failed: {err}"))
    })?;

    let markdown = collapse_excessive_blank_lines(&raw_markdown);
    Ok((metadata, markdown))
}

fn extract_with_readability(
    html: &str,
    page_url: &Url,
    metadata: &mut PageMetadata,
) -> Option<String> {
    let cfg = Config {
        disable_json_ld: false,
        ..Config::default()
    };
    let mut readability = Readability::new(html, Some(page_url.as_str()), Some(cfg)).ok()?;
    let article = readability.parse().ok()?;

    if metadata.title.is_none() {
        let trimmed = article.title.trim();
        if !trimmed.is_empty() {
            metadata.title = Some(trimmed.to_string());
        }
    }
    if metadata.author.is_none() {
        metadata.author = clean_opt(article.byline);
    }
    if metadata.published_at.is_none() {
        metadata.published_at = clean_opt(article.published_time);
    }
    if metadata.description.is_none() {
        metadata.description = clean_opt(article.excerpt);
    }
    if metadata.favicon_url.is_none() {
        metadata.favicon_url = article
            .favicon
            .and_then(|fav| resolve_relative_url(page_url, &fav));
    }

    let content_html = article.content.trim().to_string();
    if content_html.is_empty() || article.text_content.trim().is_empty() {
        return None;
    }

    // Strip any residual noise tags inside the extracted article fragment.
    let doc = Document::from(content_html);
    strip_noise_elements(&doc, false);
    let final_html = doc.select("body").html().to_string();
    if final_html.trim().is_empty() {
        Some(doc.html().to_string())
    } else {
        Some(final_html)
    }
}

fn extract_fallback_html(html: &str) -> String {
    let doc = Document::from(html);
    strip_noise_elements(&doc, true);

    // Prefer semantic main/article containers first so site-level <header> chrome is excluded.
    for selector in ["main", "article"] {
        let selection = doc.select(selector);
        if selection.exists() {
            let text = selection.text();
            if !text.trim().is_empty() {
                return selection.html().to_string();
            }
        }
    }

    let body = doc.select("body");
    if body.exists() && !body.text().trim().is_empty() {
        return body.html().to_string();
    }

    doc.html().to_string()
}

/// Converts RSS 2.0, Atom 1.0, or generic XML payloads into `(title, markdown)`.
///
/// Uses a dedicated lightweight XML scanner (rather than an HTML5 parser) so
/// RSS `<link>https://...</link>` elements are never treated as void tags.
pub fn extract_xml_feed_markdown(xml: &str, url: &str) -> (String, String) {
    let base_url = Url::parse(url).ok();

    // Try RSS 2.0 (<item>...</item>).
    let rss_items = extract_xml_blocks(xml, "item");
    if !rss_items.is_empty() {
        let channel_title = extract_xml_channel_title(xml)
            .or_else(|| base_url.as_ref().map(extract_domain))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "RSS Feed".to_string());

        let mut lines = vec![format!("# {channel_title}")];
        if let Some(desc) = extract_xml_header_field(xml, "item", "description") {
            let clean = xml_fragment_to_text(&desc);
            if !clean.is_empty() {
                lines.push(String::new());
                lines.push(clean);
            }
        }

        for (idx, block) in rss_items.iter().enumerate() {
            let title = extract_xml_tag_text(block, "title")
                .map(|t| xml_fragment_to_text(&t))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Item {}", idx + 1));
            let link = extract_xml_tag_text(block, "link")
                .map(|l| l.trim().to_string())
                .filter(|s| !s.is_empty());
            let pub_date = extract_xml_tag_text(block, "pubDate")
                .or_else(|| extract_xml_tag_text(block, "dc:date"))
                .map(|d| d.trim().to_string())
                .filter(|s| !s.is_empty());
            let summary = extract_xml_tag_text(block, "content:encoded")
                .or_else(|| extract_xml_tag_text(block, "description"))
                .map(|s| xml_fragment_to_text(&s))
                .filter(|s| !s.is_empty());

            lines.push(String::new());
            match link {
                Some(href) => lines.push(format!("### [{title}]({href})")),
                None => lines.push(format!("### {title}")),
            }
            if let Some(date) = pub_date {
                lines.push(format!("*{date}*"));
            }
            if let Some(text) = summary {
                lines.push(text);
            }
        }

        return (channel_title, lines.join("\n"));
    }

    // Try Atom 1.0 (<entry>...</entry>).
    let atom_entries = extract_xml_blocks(xml, "entry");
    if !atom_entries.is_empty() {
        let feed_title = extract_xml_header_field(xml, "entry", "title")
            .map(|t| xml_fragment_to_text(&t))
            .filter(|s| !s.is_empty())
            .or_else(|| base_url.as_ref().map(extract_domain))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Atom Feed".to_string());

        let mut lines = vec![format!("# {feed_title}")];
        for (idx, block) in atom_entries.iter().enumerate() {
            let title = extract_xml_tag_text(block, "title")
                .map(|t| xml_fragment_to_text(&t))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Entry {}", idx + 1));
            let link = extract_atom_link(block)
                .or_else(|| extract_xml_tag_text(block, "id").filter(|id| id.starts_with("http")));
            let updated = extract_xml_tag_text(block, "updated")
                .or_else(|| extract_xml_tag_text(block, "published"))
                .map(|d| d.trim().to_string())
                .filter(|s| !s.is_empty());
            let summary = extract_xml_tag_text(block, "content")
                .or_else(|| extract_xml_tag_text(block, "summary"))
                .map(|s| xml_fragment_to_text(&s))
                .filter(|s| !s.is_empty());

            lines.push(String::new());
            match link {
                Some(href) => lines.push(format!("### [{title}]({href})")),
                None => lines.push(format!("### {title}")),
            }
            if let Some(date) = updated {
                lines.push(format!("*{date}*"));
            }
            if let Some(text) = summary {
                lines.push(text);
            }
        }

        return (feed_title, lines.join("\n"));
    }

    // Generic XML fallback (handles attribute-heavy data feeds like Vietcombank Exrate XML).
    let fallback_title = extract_xml_tag_text(xml, "title")
        .map(|t| xml_fragment_to_text(&t))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            base_url
                .as_ref()
                .map(extract_domain)
                .filter(|d| !d.is_empty())
        })
        .unwrap_or_else(|| "XML Document".to_string());

    let attr_rows = extract_self_closing_attr_records(xml);
    let text_lines = extract_generic_xml_text_lines(xml);

    let mut md_lines: Vec<String> = Vec::new();
    if !attr_rows.is_empty() {
        md_lines.push(format!("# {fallback_title}"));
        md_lines.push(String::new());
        for (tag, attrs) in attr_rows.iter().take(200) {
            let pairs: Vec<String> = attrs.iter().map(|(k, v)| format!("{k}={v}")).collect();
            md_lines.push(format!("- **{tag}**: {}", pairs.join(", ")));
        }
        return (fallback_title, md_lines.join("\n"));
    }

    if !text_lines.is_empty() {
        md_lines.push(format!("# {fallback_title}"));
        md_lines.push(String::new());
        md_lines.extend(text_lines);
        return (fallback_title, md_lines.join("\n"));
    }

    (fallback_title, format!("```xml\n{}\n```", xml.trim()))
}

fn extract_xml_channel_title(xml: &str) -> Option<String> {
    extract_xml_header_field(xml, "item", "title")
        .map(|t| xml_fragment_to_text(&t))
        .filter(|s| !s.is_empty())
}

fn extract_xml_header_field(xml: &str, entry_tag: &str, field: &str) -> Option<String> {
    let lower = xml.to_ascii_lowercase();
    let needle = format!("<{entry_tag}");
    let header_end = find_tag_start(&lower, &needle, 0).unwrap_or(xml.len());
    extract_xml_tag_text(&xml[..header_end], field)
}

fn find_tag_start(haystack_lower: &str, open_prefix: &str, from: usize) -> Option<usize> {
    let mut pos = from;
    while let Some(rel) = haystack_lower[pos..].find(open_prefix) {
        let idx = pos + rel;
        let next_idx = idx + open_prefix.len();
        let next_byte = haystack_lower.as_bytes().get(next_idx).copied();
        if matches!(
            next_byte,
            Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/') | None
        ) {
            return Some(idx);
        }
        pos = next_idx;
    }
    None
}

fn extract_xml_blocks(xml: &str, tag: &str) -> Vec<String> {
    let lower = xml.to_ascii_lowercase();
    let open_prefix = format!("<{}", tag.to_ascii_lowercase());
    let close_tag = format!("</{}>", tag.to_ascii_lowercase());
    let mut blocks = Vec::new();
    let mut pos = 0usize;

    while let Some(start) = find_tag_start(&lower, &open_prefix, pos) {
        let Some(open_end_rel) = lower[start..].find('>') else {
            break;
        };
        let open_end = start + open_end_rel;
        if lower.as_bytes().get(open_end.saturating_sub(1)) == Some(&b'/') {
            pos = open_end + 1;
            continue;
        }
        let body_start = open_end + 1;
        let Some(close_rel) = lower[body_start..].find(&close_tag) else {
            break;
        };
        let body_end = body_start + close_rel;
        blocks.push(xml[body_start..body_end].to_string());
        pos = body_end + close_tag.len();
    }

    blocks
}

fn extract_xml_tag_text(xml: &str, tag: &str) -> Option<String> {
    let lower = xml.to_ascii_lowercase();
    let open_prefix = format!("<{}", tag.to_ascii_lowercase());
    let close_tag = format!("</{}>", tag.to_ascii_lowercase());

    let start = find_tag_start(&lower, &open_prefix, 0)?;
    let open_end_rel = lower[start..].find('>')?;
    let open_end = start + open_end_rel;
    if lower.as_bytes().get(open_end.saturating_sub(1)) == Some(&b'/') {
        return None;
    }
    let body_start = open_end + 1;
    let close_rel = lower[body_start..].find(&close_tag)?;
    let raw_inner = xml[body_start..body_start + close_rel].trim();
    if raw_inner.is_empty() {
        return None;
    }
    Some(strip_cdata_and_unescape(raw_inner))
}

fn extract_atom_link(entry: &str) -> Option<String> {
    let lower = entry.to_ascii_lowercase();
    let mut pos = 0usize;
    let mut fallback: Option<String> = None;

    while let Some(start) = find_tag_start(&lower, "<link", pos) {
        let Some(end_rel) = lower[start..].find('>') else {
            break;
        };
        let end = start + end_rel + 1;
        let tag_lower = &lower[start..end];
        let tag_orig = &entry[start..end];
        pos = end;

        let Some(href) = extract_attr_value(tag_lower, tag_orig, "href") else {
            continue;
        };
        let href = unescape_xml_entities(href.trim());
        if href.is_empty() {
            continue;
        }
        let rel = extract_attr_value(tag_lower, tag_orig, "rel")
            .unwrap_or("alternate")
            .to_ascii_lowercase();
        if rel == "alternate" {
            return Some(href);
        }
        if fallback.is_none() {
            fallback = Some(href);
        }
    }

    fallback
}

fn extract_self_closing_attr_records(xml: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut records = Vec::new();
    let mut pos = 0usize;

    while let Some(rel) = xml[pos..].find('<') {
        let start = pos + rel;
        if xml[start..].starts_with("<?")
            || xml[start..].starts_with("<!--")
            || xml[start..].starts_with("<![")
            || xml[start..].starts_with("</")
        {
            pos = start + 2;
            continue;
        }
        let Some(end_rel) = xml[start..].find('>') else {
            break;
        };
        let end = start + end_rel;
        pos = end + 1;

        let tag_body = xml[start + 1..end].trim();
        let Some(stripped) = tag_body.strip_suffix('/') else {
            continue;
        };
        let stripped = stripped.trim();
        let Some((name, rest)) = stripped.split_once(char::is_whitespace) else {
            continue;
        };
        let attrs = parse_xml_attributes(rest);
        if !attrs.is_empty() {
            records.push((name.to_string(), attrs));
        }
    }

    records
}

fn parse_xml_attributes(raw: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let mut rest = raw.trim();
    while !rest.is_empty() {
        let Some((k, after_eq)) = rest.split_once('=') else {
            break;
        };
        let key = k.trim();
        let after_eq = after_eq.trim_start();
        if key.is_empty() || after_eq.is_empty() {
            break;
        }
        let quote = after_eq.as_bytes()[0];
        if quote == b'"' || quote == b'\'' {
            let inner = &after_eq[1..];
            let Some(close_idx) = inner.find(quote as char) else {
                break;
            };
            let val = unescape_xml_entities(inner[..close_idx].trim());
            if !val.is_empty() {
                attrs.push((key.to_string(), val));
            }
            rest = inner[close_idx + 1..].trim_start();
        } else {
            let end = after_eq.find(char::is_whitespace).unwrap_or(after_eq.len());
            let val = unescape_xml_entities(after_eq[..end].trim());
            if !val.is_empty() {
                attrs.push((key.to_string(), val));
            }
            rest = after_eq[end..].trim_start();
        }
    }
    attrs
}

fn extract_generic_xml_text_lines(xml: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut rest = xml;
    while !rest.is_empty() {
        if let Some(cdata_start) = rest.find("<![CDATA[") {
            let next_lt = rest.find('<').unwrap_or(cdata_start);
            if next_lt == cdata_start {
                let after = &rest[cdata_start + 9..];
                let end = after.find("]]>").unwrap_or(after.len());
                let text = after[..end].trim();
                if !text.is_empty() {
                    lines.push(xml_fragment_to_text(text));
                }
                rest = if end + 3 <= after.len() {
                    &after[end + 3..]
                } else {
                    ""
                };
                continue;
            }
        }

        if let Some(lt) = rest.find('<') {
            let before = unescape_xml_entities(rest[..lt].trim());
            if !before.is_empty() {
                lines.push(before);
            }
            let after_lt = &rest[lt..];
            if after_lt.starts_with("<!--") {
                if let Some(end) = after_lt.find("-->") {
                    rest = &after_lt[end + 3..];
                } else {
                    break;
                }
            } else if let Some(gt) = after_lt.find('>') {
                rest = &after_lt[gt + 1..];
            } else {
                break;
            }
        } else {
            let tail = unescape_xml_entities(rest.trim());
            if !tail.is_empty() {
                lines.push(tail);
            }
            break;
        }
    }
    lines.into_iter().filter(|l| !l.trim().is_empty()).collect()
}

fn strip_cdata_and_unescape(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
    {
        return inner.trim().to_string();
    }
    unescape_xml_entities(trimmed)
}

fn unescape_xml_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push('&');
            rest = after;
            continue;
        };
        let entity = &after[..semi];
        if entity.len() > 12 {
            out.push('&');
            rest = after;
            continue;
        }
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            e if e.starts_with("#x") || e.starts_with("#X") => {
                u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32)
            }
            e if e.starts_with('#') => e[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match decoded {
            Some(ch) => {
                out.push(ch);
                rest = &after[semi + 1..];
            }
            None => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
                rest = &after[semi + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn xml_fragment_to_text(fragment: &str) -> String {
    let trimmed = fragment.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if !trimmed.contains('<') {
        return unescape_xml_entities(trimmed)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
    }
    let parsed = Html::parse_fragment(trimmed);
    let text: String = parsed.root_element().text().collect();
    unescape_xml_entities(&text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn select_first_text(doc: &Html, selector: &str) -> Option<String> {
    let parsed = Selector::parse(selector).ok()?;
    for element in doc.select(&parsed) {
        let text: String = element.text().collect();
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn select_first_attr(doc: &Html, selector: &str, attr: &str) -> Option<String> {
    let parsed = Selector::parse(selector).ok()?;
    for element in doc.select(&parsed) {
        if let Some(value) = element.value().attr(attr) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn resolve_relative_url(base: &Url, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    base.join(trimmed).ok().map(|u| u.to_string())
}

fn clean_opt(value: Option<String>) -> Option<String> {
    value.and_then(|v| {
        let trimmed = v.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn collapse_excessive_blank_lines(input: &str) -> String {
    let normalized = input.replace("\r\n", "\n");
    let mut out = String::with_capacity(normalized.len());
    let mut blank_run = 0usize;
    let mut in_code_fence = false;

    for raw_line in normalized.lines() {
        let trimmed_start = raw_line.trim_start();
        let is_fence = trimmed_start.starts_with("```") || trimmed_start.starts_with("~~~");

        if in_code_fence || is_fence {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(raw_line);
            if is_fence {
                in_code_fence = !in_code_fence;
            }
            blank_run = 0;
            continue;
        }

        if raw_line.trim().is_empty() {
            blank_run += 1;
            if blank_run == 1 && !out.is_empty() {
                out.push('\n');
            }
        } else {
            blank_run = 0;
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(raw_line.trim_end());
        }
    }

    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_metadata_and_resolves_relative_urls() {
        let html = r#"<!doctype html>
        <html>
          <head>
            <title>Quarterly Revenue Report</title>
            <meta property="og:title" content="OG Title">
            <meta name="author" content="Nguyen Van A">
            <meta property="article:published_time" content="2026-03-01T10:00:00Z">
            <meta name="description" content="Financial summary for Q1">
            <link rel="canonical" href="/reports/q1-2026">
            <link rel="shortcut icon" href="/assets/favicon.ico">
          </head>
          <body><p>Hello</p></body>
        </html>"#;

        let url = Url::parse("https://docs.example.com/blog/post.html").expect("valid URL");
        let meta = extract_metadata(html, &url);

        assert_eq!(meta.title.as_deref(), Some("Quarterly Revenue Report"));
        assert_eq!(meta.author.as_deref(), Some("Nguyen Van A"));
        assert_eq!(meta.published_at.as_deref(), Some("2026-03-01T10:00:00Z"));
        assert_eq!(meta.description.as_deref(), Some("Financial summary for Q1"));
        assert_eq!(
            meta.canonical_url.as_deref(),
            Some("https://docs.example.com/reports/q1-2026")
        );
        assert_eq!(
            meta.favicon_url.as_deref(),
            Some("https://docs.example.com/assets/favicon.ico")
        );
        assert_eq!(meta.domain, "docs.example.com");
    }

    #[test]
    fn converts_noisy_html_with_table_code_and_vietnamese_utf8() {
        let html = r#"<!doctype html>
        <html lang="vi">
          <head>
            <title>Báo cáo Thị trường 2026</title>
            <script>console.log("tracking ad");</script>
            <style>.ad { display: block; }</style>
          </head>
          <body>
            <header class="site-header">Logo Menu Search</header>
            <nav><a href="/">Trang chủ</a> | <a href="/login">Đăng nhập</a></nav>
            <div class="cookie-banner">Chấp nhận cookie để tiếp tục</div>
            <div class="breadcrumb">Trang chủ &gt; Báo cáo</div>
            <svg><text>SVG_NOISE_TOKEN</text></svg>
            <aside class="sidebar">Quảng cáo nổi bật</aside>
            <main>
              <article>
                <h1>Báo cáo Thị trường Việt Nam</h1>
                <p>Tăng trưởng GDP quý 1 đạt <strong>6.5%</strong> với xuất khẩu tăng mạnh.</p>
                <p>Các chỉ số ngành công nghệ thông tin và năng lượng tái tạo tiếp tục dẫn đầu đà phục hồi trong năm tài chính mới.</p>
                <h2>Bảng số liệu</h2>
                <table>
                  <thead>
                    <tr><th>Ngành</th><th>Tăng trưởng</th></tr>
                  </thead>
                  <tbody>
                    <tr><td>Phần mềm</td><td>12.4%</td></tr>
                    <tr><td>Năng lượng</td><td>8.1%</td></tr>
                  </tbody>
                </table>
                <pre><code class="language-rust">fn main() {
    println!("Xin chào");
}</code></pre>
              </article>
            </main>
            <footer>Bản quyền 2026</footer>
          </body>
        </html>"#;

        let url = Url::parse("https://example.vn/bao-cao").expect("valid URL");
        let (meta, md) = html_to_clean_markdown(html, &url).expect("markdown conversion ok");

        assert_eq!(meta.domain, "example.vn");
        assert!(md.contains("Báo cáo Thị trường Việt Nam"), "md={md}");
        assert!(md.contains("6.5%"), "md={md}");
        assert!(md.contains("Phần mềm"), "md={md}");
        assert!(md.contains("12.4%"), "md={md}");
        assert!(md.contains("```"), "code fence preserved: md={md}");
        assert!(md.contains("fn main()"), "code body preserved: md={md}");
        assert!(md.contains("|"), "markdown table pipes preserved: md={md}");
        assert!(md.contains("Xin chào"), "md={md}");
        assert!(!md.contains("tracking ad"), "script leaked into md={md}");
        assert!(!md.contains("Đăng nhập"), "nav leaked into md={md}");
        assert!(!md.contains("Quảng cáo nổi bật"), "aside leaked into md={md}");
        assert!(!md.contains("Bản quyền 2026"), "footer leaked into md={md}");
        assert!(!md.contains("Chấp nhận cookie"), "cookie leaked into md={md}");
        assert!(!md.contains("SVG_NOISE_TOKEN"), "svg leaked into md={md}");
        assert!(!md.contains("Logo Menu Search"), "site header leaked into md={md}");
        assert!(!md.contains("\n\n\n"), "excessive blank lines in md={md}");
    }

    #[test]
    fn falls_back_cleanly_on_minimal_tabular_page() {
        let html = r#"<!doctype html>
        <html>
          <head><title>Metrics Table</title></head>
          <body>
            <header>Top Chrome</header>
            <nav>Menu</nav>
            <div id="onetrust-consent-sdk">Manage Cookies</div>
            <main>
              <table>
                <thead><tr><th>Metric</th><th>Value</th></tr></thead>
                <tbody><tr><td>Latency</td><td>12ms</td></tr></tbody>
              </table>
            </main>
            <footer>Copyright</footer>
          </body>
        </html>"#;

        let url = Url::parse("https://status.example.org/metrics").expect("valid URL");
        let (meta, md) = html_to_clean_markdown(html, &url).expect("fallback markdown ok");

        assert_eq!(meta.title.as_deref(), Some("Metrics Table"));
        assert!(md.contains("Latency"), "md={md}");
        assert!(md.contains("12ms"), "md={md}");
        assert!(md.contains("|"), "markdown table pipes preserved: md={md}");
        assert!(!md.contains("Menu"), "nav should be stripped: md={md}");
        assert!(!md.contains("Top Chrome"), "header should be stripped: md={md}");
        assert!(!md.contains("Manage Cookies"), "consent should be stripped: md={md}");
        assert!(!md.contains("Copyright"), "footer should be stripped: md={md}");
    }

    #[test]
    fn decodes_header_charset_meta_charset_and_boms() {
        // Windows-1252 euro sign + curly quotes via HTTP Content-Type.
        let bytes = [0x80u8, b' ', 0x93, b'O', b'K', 0x94];
        let decoded = decode_bytes_with_charset(&bytes, Some("text/html; charset=windows-1252"));
        assert_eq!(decoded, "€ “OK”");

        // HTML meta charset sniffing when header omits charset.
        let mut html_bytes = b"<meta charset=\"iso-8859-1\"><p>caf".to_vec();
        html_bytes.push(0xE9); // é in Latin-1 / Windows-1252
        html_bytes.extend_from_slice(b"</p>");
        let decoded_meta = decode_bytes_with_charset(&html_bytes, Some("text/html"));
        assert!(decoded_meta.contains("café"), "decoded={decoded_meta}");

        // UTF-8 BOM stripped cleanly.
        let utf8_bom = b"\xEF\xBB\xBFXin ch\xC3\xA0o";
        assert_eq!(decode_bytes_with_charset(utf8_bom, None), "Xin chào");
    }

    #[test]
    fn extracts_rss_atom_and_generic_xml_feeds() {
        let rss = r#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0">
          <channel>
            <title>Google News - Fed Rates</title>
            <description>Latest central bank headlines</description>
            <item>
              <title>Fed Holds Rates Steady &amp; Signals Patience</title>
              <link>https://news.example.com/fed-holds</link>
              <pubDate>Mon, 28 Dec 2026 01:00:00 GMT</pubDate>
              <description><![CDATA[<p>Policy rate unchanged at <b>4.25%</b>.</p>]]></description>
            </item>
          </channel>
        </rss>"#;

        let (title, md) = extract_xml_feed_markdown(rss, "https://news.google.com/rss/search?q=fed");
        assert_eq!(title, "Google News - Fed Rates");
        assert!(md.contains("[Fed Holds Rates Steady & Signals Patience](https://news.example.com/fed-holds)"), "md={md}");
        assert!(md.contains("Policy rate unchanged at 4.25%."), "md={md}");

        let atom = r#"<?xml version="1.0" encoding="UTF-8"?>
        <feed xmlns="http://www.w3.org/2005/Atom">
          <title>Rust Releases</title>
          <entry>
            <title>Rust 1.90</title>
            <link rel="self" href="https://blog.rust-lang.org/feed"/>
            <link rel="alternate" href="https://blog.rust-lang.org/rust-1-90"/>
            <updated>2026-12-01T00:00:00Z</updated>
            <summary>Release highlights &amp; performance notes.</summary>
          </entry>
        </feed>"#;

        let (atom_title, atom_md) = extract_xml_feed_markdown(atom, "https://blog.rust-lang.org/feed.xml");
        assert_eq!(atom_title, "Rust Releases");
        assert!(atom_md.contains("[Rust 1.90](https://blog.rust-lang.org/rust-1-90)"), "md={atom_md}");
        assert!(atom_md.contains("Release highlights & performance notes."), "md={atom_md}");

        // Attribute-heavy XML (Vietcombank Exrate style).
        let vcb = r#"<?xml version="1.0" encoding="utf-8"?>
        <ExrateList>
          <Exrate CurrencyCode="USD" CurrencyName="US DOLLAR" Buy="25,100.00" Sell="25,450.00" />
        </ExrateList>"#;
        let (_t, vcb_md) = extract_xml_feed_markdown(vcb, "https://portal.vietcombank.com.vn/exrate.xml");
        assert!(vcb_md.contains("CurrencyCode=USD"), "md={vcb_md}");
        assert!(vcb_md.contains("Sell=25,450.00"), "md={vcb_md}");
    }

    #[test]
    fn detects_challenges_without_flagging_legitimate_articles() {
        assert_eq!(
            detect_page_challenge(
                "<div class=\"cf-turnstile\"></div>",
                "Verify you are human",
                Some("Just a moment...")
            ),
            Some("cloudflare_turnstile")
        );
        assert_eq!(
            detect_page_challenge(
                "<html><body><div class=\"g-recaptcha\"></div></body></html>",
                "Please verify you are not a robot.",
                Some("Security Check")
            ),
            Some("captcha")
        );
        assert_eq!(
            detect_page_challenge(
                "<html><body><p>Sign in to continue reading this article.</p></body></html>",
                "Sign in to continue reading this article.",
                Some("MarketWatch")
            ),
            Some("login_wall")
        );
        assert_eq!(
            detect_page_challenge(
                "<html><title>404 Page Not Found</title></html>",
                "Sorry, the page you requested could not be found.",
                Some("404 Page Not Found")
            ),
            Some("soft_404")
        );

        // Long legitimate article mentioning captcha / 404 / login must NOT be flagged.
        let long_article = "This engineering retrospective explains how we reduced 404 errors, \
            improved sign in flows, and evaluated whether CAPTCHA widgets hurt conversion. ".repeat(15);
        assert_eq!(
            detect_page_challenge(
                &format!("<html><article><p>{long_article}</p></article></html>"),
                &long_article,
                Some("Web Reliability Retrospective")
            ),
            None
        );
    }
}
