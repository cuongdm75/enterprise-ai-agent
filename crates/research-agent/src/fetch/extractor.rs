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

const NOISE_SELECTORS: &str = "script, style, nav, aside, footer, noscript, iframe";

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

    let cleaned_html = match extract_with_readability(html, page_url, &mut metadata) {
        Some(article_html) => article_html,
        None => extract_fallback_html(html),
    };

    let converter = HtmlToMarkdown::builder()
        .options(Options {
            heading_style: HeadingStyle::Atx,
            code_block_style: CodeBlockStyle::Fenced,
            bullet_list_marker: BulletListMarker::Dash,
            ..Options::default()
        })
        .skip_tags(vec![
            "script", "style", "noscript", "iframe", "nav", "aside", "footer",
        ])
        .build();

    let raw_markdown = converter
        .convert(&cleaned_html)
        .map_err(|err| ResearchError::ParseError(format!("HTML to Markdown conversion failed: {err}")))?;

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
    doc.select(NOISE_SELECTORS).remove();
    let final_html = doc.select("body").html().to_string();
    if final_html.trim().is_empty() {
        Some(doc.html().to_string())
    } else {
        Some(final_html)
    }
}

fn extract_fallback_html(html: &str) -> String {
    let doc = Document::from(html);
    doc.select(NOISE_SELECTORS).remove();

    for selector in ["main", "article", "body"] {
        let selection = doc.select(selector);
        if selection.exists() {
            let text = selection.text();
            if !text.trim().is_empty() {
                return selection.html().to_string();
            }
        }
    }

    doc.html().to_string()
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
        if trimmed_start.starts_with("```") || trimmed_start.starts_with("~~~") {
            in_code_fence = !in_code_fence;
        }

        if in_code_fence {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(raw_line);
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
    fn converts_noisy_html_with_table_and_vietnamese_utf8() {
        let html = r#"<!doctype html>
        <html lang="vi">
          <head>
            <title>Báo cáo Thị trường 2026</title>
            <script>console.log("tracking ad");</script>
            <style>.ad { display: block; }</style>
          </head>
          <body>
            <nav><a href="/">Trang chủ</a> | <a href="/login">Đăng nhập</a></nav>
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
                <pre><code class="language-rust">fn main() { println!("Xin chào"); }</code></pre>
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
        assert!(md.contains("Xin chào"), "md={md}");
        assert!(!md.contains("tracking ad"), "script leaked into md={md}");
        assert!(!md.contains("Đăng nhập"), "nav leaked into md={md}");
        assert!(!md.contains("Quảng cáo nổi bật"), "aside leaked into md={md}");
        assert!(!md.contains("Bản quyền 2026"), "footer leaked into md={md}");
        assert!(!md.contains("\n\n\n"), "excessive blank lines in md={md}");
    }

    #[test]
    fn falls_back_cleanly_on_minimal_tabular_page() {
        let html = r#"<!doctype html>
        <html>
          <head><title>Metrics Table</title></head>
          <body>
            <nav>Menu</nav>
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
        assert!(!md.contains("Menu"), "nav should be stripped: md={md}");
        assert!(!md.contains("Copyright"), "footer should be stripped: md={md}");
    }
}
