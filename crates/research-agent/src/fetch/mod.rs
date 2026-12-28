pub mod client;
pub mod extractor;
pub mod ssrf;

pub use client::{SafeWebFetcher, parse_ollama_web_fetch_body};
pub use extractor::{
    decode_bytes_with_charset, detect_html_meta_charset, detect_page_challenge,
    extract_charset_from_content_type, extract_metadata, extract_xml_feed_markdown,
    html_to_clean_markdown,
};
pub use ssrf::{
    SsrfPolicy, parse_target_url, validate_raw_url_and_resolve, validate_url_and_resolve,
    validate_url_and_resolve_with_proxy,
};
