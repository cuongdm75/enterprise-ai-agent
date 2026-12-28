use std::collections::HashSet;
use std::error::Error as StdError;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::OnceLock;
use std::time::Duration;

use reqwest::header::{ACCEPT, ACCEPT_LANGUAGE, HeaderMap, HeaderValue};
use reqwest::redirect::Policy;
use url::Url;

use crate::error::{ResearchError, ResearchErrorCategory, Result};

/// Realistic desktop browser User-Agent shared across HTTP search and fetch paths.
pub const DEFAULT_BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Default Accept-Language header prioritizing English and Vietnamese results cleanly.
pub const DEFAULT_ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9,vi-VN;q=0.8,vi;q=0.7";

/// Default Accept header for HTML document fetching.
pub const DEFAULT_HTML_ACCEPT: &str =
    "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

const MAX_ERROR_CHAIN_DEPTH: usize = 16;

/// Configuration options for constructing pooled `reqwest::Client` instances.
#[derive(Debug, Clone)]
pub struct HttpClientOptions {
    pub timeout: Duration,
    pub connect_timeout: Duration,
    pub pool_idle_timeout: Duration,
    pub pool_max_idle_per_host: usize,
    pub tcp_keepalive: Duration,
    pub user_agent: String,
    pub accept_language: Option<String>,
    pub include_html_accept: bool,
    pub follow_redirects: bool,
    pub max_redirects: usize,
    pub proxy_url: Option<String>,
    pub use_native_roots: bool,
    pub use_webpki_roots: bool,
    /// When `true`, binds sockets to `0.0.0.0` (IPv4 only). Useful as a retry fallback
    /// for hosts whose IPv6 endpoints reset TLS handshakes (e.g., some CloudFront sites).
    pub force_ipv4: bool,
}

impl Default for HttpClientOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(15),
            connect_timeout: Duration::from_secs(8),
            pool_idle_timeout: Duration::from_secs(90),
            pool_max_idle_per_host: 8,
            tcp_keepalive: Duration::from_secs(30),
            user_agent: DEFAULT_BROWSER_USER_AGENT.to_string(),
            accept_language: Some(DEFAULT_ACCEPT_LANGUAGE.to_string()),
            include_html_accept: false,
            follow_redirects: true,
            max_redirects: 5,
            proxy_url: None,
            use_native_roots: true,
            use_webpki_roots: true,
            force_ipv4: false,
        }
    }
}

impl HttpClientOptions {
    /// Preset tuned for API search backends (JSON responses, pooled connections).
    pub fn for_api(timeout_secs: u64) -> Self {
        let timeout = Duration::from_secs(timeout_secs.max(1));
        Self {
            timeout,
            connect_timeout: timeout.min(Duration::from_secs(8)),
            include_html_accept: false,
            ..Self::default()
        }
    }

    /// Preset tuned for browser-like HTML search/page fetches.
    pub fn for_browser_fetch(timeout_secs: u64) -> Self {
        let timeout = Duration::from_secs(timeout_secs.max(1));
        Self {
            timeout,
            connect_timeout: timeout.min(Duration::from_secs(10)),
            include_html_accept: true,
            ..Self::default()
        }
    }

    pub fn with_user_agent(mut self, user_agent: impl Into<String>) -> Self {
        let trimmed = user_agent.into().trim().to_string();
        if !trimmed.is_empty() {
            self.user_agent = trimmed;
        }
        self
    }

    pub fn with_accept_language(mut self, accept_language: Option<String>) -> Self {
        self.accept_language = accept_language
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self
    }

    pub fn with_proxy_url(mut self, proxy_url: Option<String>) -> Self {
        self.proxy_url = proxy_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self
    }

    pub fn with_redirects(mut self, follow: bool, max_redirects: usize) -> Self {
        self.follow_redirects = follow;
        self.max_redirects = max_redirects;
        self
    }

    pub fn with_connect_timeout(mut self, connect_timeout: Duration) -> Self {
        self.connect_timeout = connect_timeout.max(Duration::from_secs(1));
        self
    }

    pub fn with_force_ipv4(mut self, force_ipv4: bool) -> Self {
        self.force_ipv4 = force_ipv4;
        self
    }
}

/// Builds a realistic set of default HTTP headers for browser-like requests.
pub fn default_browser_headers(accept_language: Option<&str>, include_html_accept: bool) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let lang = accept_language
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_ACCEPT_LANGUAGE);
    if let Ok(value) = HeaderValue::from_str(lang) {
        headers.insert(ACCEPT_LANGUAGE, value);
    }
    if include_html_accept {
        headers.insert(ACCEPT, HeaderValue::from_static(DEFAULT_HTML_ACCEPT));
    }
    headers
}

/// Constructs a configured [`reqwest::ClientBuilder`] honoring OS native TLS roots,
/// bundled WebPKI roots, environment/system proxies, connection pooling, and browser headers.
///
/// Callers needing custom DNS resolution or redirect hooks (such as `SafeWebFetcher`)
/// can customize the returned builder before calling `.build()`.
pub fn build_client_builder(opts: &HttpClientOptions) -> Result<reqwest::ClientBuilder> {
    let timeout = opts.timeout.max(Duration::from_secs(1));
    let connect_timeout = opts.connect_timeout.max(Duration::from_secs(1)).min(timeout);

    let redirect_policy = if opts.follow_redirects {
        Policy::limited(opts.max_redirects)
    } else {
        Policy::none()
    };

    let ua = if opts.user_agent.trim().is_empty() {
        DEFAULT_BROWSER_USER_AGENT
    } else {
        opts.user_agent.trim()
    };

    let headers = default_browser_headers(opts.accept_language.as_deref(), opts.include_html_accept);

    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(connect_timeout)
        .pool_idle_timeout(opts.pool_idle_timeout)
        .pool_max_idle_per_host(opts.pool_max_idle_per_host)
        .tcp_keepalive(opts.tcp_keepalive)
        .tcp_nodelay(true)
        .http2_keep_alive_interval(Duration::from_secs(30))
        .http2_keep_alive_while_idle(true)
        .redirect(redirect_policy)
        .user_agent(ua)
        .default_headers(headers)
        .tls_built_in_native_certs(opts.use_native_roots)
        .tls_built_in_webpki_certs(opts.use_webpki_roots);

    if let Some(proxy_raw) = opts.proxy_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let proxy = reqwest::Proxy::all(proxy_raw).map_err(|err| {
            ResearchError::InvalidConfig(format!("invalid proxy URL '{proxy_raw}': {err}"))
        })?;
        builder = builder.proxy(proxy);
    }

    if opts.force_ipv4 {
        builder = builder.local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    }

    Ok(builder)
}

/// Builds a pooled [`reqwest::Client`] from the given options.
pub fn build_pooled_client(opts: &HttpClientOptions) -> Result<reqwest::Client> {
    build_client_builder(opts)?
        .build()
        .map_err(ResearchError::Http)
}

/// Returns a lazily initialized process-wide pooled default HTTP client.
pub fn shared_http_client() -> Result<reqwest::Client> {
    static SHARED: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();
    match SHARED.get_or_init(|| {
        build_pooled_client(&HttpClientOptions::default()).map_err(|err| err.to_string())
    }) {
        Ok(client) => Ok(client.clone()),
        Err(msg) => Err(ResearchError::InvalidConfig(format!(
            "failed to initialize shared HTTP client: {msg}"
        ))),
    }
}

/// Returns a lazily initialized process-wide pooled IPv4-only HTTP client for retry
/// fallback when a host resets connections over IPv6 (e.g., certain CloudFront edges).
pub fn shared_ipv4_http_client() -> Result<reqwest::Client> {
    static SHARED_V4: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();
    match SHARED_V4.get_or_init(|| {
        build_pooled_client(&HttpClientOptions::default().with_force_ipv4(true))
            .map_err(|err| err.to_string())
    }) {
        Ok(client) => Ok(client.clone()),
        Err(msg) => Err(ResearchError::InvalidConfig(format!(
            "failed to initialize shared IPv4 HTTP client: {msg}"
        ))),
    }
}

/// Stably partitions resolved socket addresses so IPv4 addresses are attempted before IPv6.
pub fn sort_addrs_ipv4_first(mut addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    addrs.sort_by_key(|addr| if addr.is_ipv4() { 0u8 } else { 1u8 });
    addrs
}

/// Returns `true` when `err` looks like a TCP/TLS connect or mid-handshake reset where
/// retrying once over IPv4 may succeed.
pub fn is_connect_or_reset_error(err: &reqwest::Error) -> bool {
    if err.is_connect() {
        return true;
    }
    let lower = format_error_chain(err).to_ascii_lowercase();
    lower.contains("connection reset")
        || lower.contains("forcibly closed")
        || lower.contains("unexpected eof")
        || lower.contains("broken pipe")
        || lower.contains("handshake")
        || lower.contains("os error 10054")
        || lower.contains("os error 10053")
}

/// Returns `true` when `err` is a transient connect, reset, or connect-timeout error
/// where retrying once over an IPv4-only client may succeed.
pub fn is_transient_connect_timeout_or_reset(err: &reqwest::Error) -> bool {
    if is_connect_or_reset_error(err) {
        return true;
    }
    if err.is_timeout() {
        let lower = format_error_chain(err).to_ascii_lowercase();
        return lower.contains("connect")
            || lower.contains("dns")
            || lower.contains("handshake");
    }
    false
}

/// Returns `true` if standard proxy environment variables (`HTTPS_PROXY`, `HTTP_PROXY`,
/// `ALL_PROXY`, lowercase or uppercase) appear configured for `url` and are not bypassed
/// by `NO_PROXY` / `no_proxy`.
pub fn has_env_proxy_for_url(url: &Url) -> bool {
    let scheme = url.scheme().to_ascii_lowercase();
    let host = match url.host_str() {
        Some(h) if !h.is_empty() => h.to_ascii_lowercase(),
        _ => return false,
    };

    let has_proxy_var = match scheme.as_str() {
        "https" => first_non_empty_env(&["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"])
            .is_some(),
        "http" => {
            first_non_empty_env(&["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"]).is_some()
        }
        _ => first_non_empty_env(&["ALL_PROXY", "all_proxy"]).is_some(),
    };
    if !has_proxy_var {
        return false;
    }

    if let Some(no_proxy) = first_non_empty_env(&["NO_PROXY", "no_proxy"]) {
        let port = url.port_or_known_default();
        if host_matches_no_proxy(&host, port, &no_proxy) {
            return false;
        }
    }

    true
}

fn first_non_empty_env(names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

fn host_matches_no_proxy(host: &str, port: Option<u16>, no_proxy: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    for raw_entry in no_proxy.split(',') {
        let entry = raw_entry.trim().to_ascii_lowercase();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }

        let (pattern_host, pattern_port) = split_host_and_port(&entry);
        if let Some(p) = pattern_port {
            if port != Some(p) {
                continue;
            }
        }
        let pattern = pattern_host.trim_start_matches('.').trim_end_matches('.');
        if pattern.is_empty() {
            continue;
        }
        if host == pattern
            || (host.len() > pattern.len()
                && host.ends_with(pattern)
                && host.as_bytes()[host.len() - pattern.len() - 1] == b'.')
        {
            return true;
        }
    }
    false
}

fn split_host_and_port(entry: &str) -> (&str, Option<u16>) {
    if entry.starts_with('[') {
        if let Some(end) = entry.find(']') {
            let host = &entry[1..end];
            let port = entry[end + 1..]
                .strip_prefix(':')
                .and_then(|s| s.parse::<u16>().ok());
            return (host, port);
        }
    }
    if let Some((h, p)) = entry.rsplit_once(':') {
        if !h.contains(':') {
            if let Ok(port) = p.parse::<u16>() {
                return (h, Some(port));
            }
        }
    }
    (entry, None)
}

/// Formats an error along with its entire `.source()` cause chain so inner TLS, DNS,
/// proxy, connection-reset, or body-decode failures are never swallowed.
pub fn format_error_chain(err: &(dyn StdError + 'static)) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut current: Option<&(dyn StdError + 'static)> = Some(err);

    for _ in 0..MAX_ERROR_CHAIN_DEPTH {
        let Some(node) = current else {
            break;
        };
        let msg = node.to_string().trim().to_string();
        if !msg.is_empty() && seen.insert(msg.clone()) {
            parts.push(msg);
        }
        current = node.source();
    }

    if parts.is_empty() {
        "unknown error".to_string()
    } else {
        parts.join(" -> ")
    }
}

/// Classifies a transport error chain string into a structured [`ResearchErrorCategory`].
pub fn classify_error_chain_message(chain_msg: &str) -> ResearchErrorCategory {
    let lower = chain_msg.to_ascii_lowercase();

    if lower.contains("invalid certificate")
        || lower.contains("unknown issuer")
        || lower.contains("certificate verify")
        || lower.contains("cert")
            && (lower.contains("expired")
                || lower.contains("untrusted")
                || lower.contains("mismatch")
                || lower.contains("hostname")
                || lower.contains("revoked")
                || lower.contains("invalid"))
        || lower.contains("tls")
        || lower.contains("ssl")
        || lower.contains("handshake")
        || lower.contains("x509")
        || lower.contains("rustls")
        || lower.contains("invalidpeer")
        || lower.contains("bad protocol version")
    {
        return ResearchErrorCategory::Tls;
    }

    if lower.contains("proxy")
        || lower.contains("tunnel")
        || lower.contains("socks")
        || lower.contains("407 proxy")
    {
        return ResearchErrorCategory::Proxy;
    }

    if lower.contains("timed out") || lower.contains("timeout") || lower.contains("deadline") {
        return ResearchErrorCategory::Timeout;
    }

    if lower.contains("error decoding response body")
        || lower.contains("invalid gzip")
        || lower.contains("corrupt deflate")
        || lower.contains("brotli")
        || lower.contains("zstd")
        || lower.contains("decompression")
        || lower.contains("invalid utf-8")
    {
        return ResearchErrorCategory::Decode;
    }

    ResearchErrorCategory::Network
}

/// Classifies a [`reqwest::Error`] into a structured [`ResearchErrorCategory`], inspecting
/// both reqwest flags and the full inner `.source()` chain.
pub fn classify_reqwest_error(err: &reqwest::Error) -> ResearchErrorCategory {
    if err.is_timeout() {
        return ResearchErrorCategory::Timeout;
    }
    if err.is_decode() {
        return ResearchErrorCategory::Decode;
    }
    if err.is_status() {
        if let Some(status) = err.status() {
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                return ResearchErrorCategory::RateLimited;
            }
            if status == reqwest::StatusCode::PROXY_AUTHENTICATION_REQUIRED {
                return ResearchErrorCategory::Proxy;
            }
        }
        return ResearchErrorCategory::HttpStatus;
    }

    let chain = format_error_chain(err);
    classify_error_chain_message(&chain)
}

/// Formats a [`reqwest::Error`] with its category tag, target URL, and full cause chain.
pub fn format_reqwest_error(url: &str, err: &reqwest::Error) -> String {
    let category = classify_reqwest_error(err);
    let chain = format_error_chain(err);
    if url.trim().is_empty() {
        format!("[{}] {chain}", category.as_str())
    } else {
        format!("[{}] {url}: {chain}", category.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt;

    #[derive(Debug)]
    struct TestErr {
        msg: &'static str,
        source: Option<Box<dyn StdError + Send + Sync + 'static>>,
    }

    impl fmt::Display for TestErr {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.msg)
        }
    }

    impl StdError for TestErr {
        fn source(&self) -> Option<&(dyn StdError + 'static)> {
            self.source.as_deref().map(|e| e as &(dyn StdError + 'static))
        }
    }

    #[test]
    fn format_error_chain_preserves_nested_causes_and_dedupes() {
        let leaf = TestErr {
            msg: "invalid peer certificate: UnknownIssuer",
            source: None,
        };
        let mid_dup = TestErr {
            msg: "client error (Connect)",
            source: Some(Box::new(leaf)),
        };
        let mid = TestErr {
            msg: "client error (Connect)",
            source: Some(Box::new(mid_dup)),
        };
        let root = TestErr {
            msg: "error sending request for url (https://example.com/)",
            source: Some(Box::new(mid)),
        };

        let formatted = format_error_chain(&root);
        assert_eq!(
            formatted,
            "error sending request for url (https://example.com/) -> client error (Connect) -> invalid peer certificate: UnknownIssuer"
        );
    }

    #[test]
    fn classify_error_chain_distinguishes_tls_proxy_timeout_decode_network() {
        assert_eq!(
            classify_error_chain_message("error sending request -> UnknownIssuer TLS handshake"),
            ResearchErrorCategory::Tls
        );
        assert_eq!(
            classify_error_chain_message("error sending request -> proxy tunnel unsuccessful"),
            ResearchErrorCategory::Proxy
        );
        assert_eq!(
            classify_error_chain_message("operation timed out"),
            ResearchErrorCategory::Timeout
        );
        assert_eq!(
            classify_error_chain_message("error decoding response body -> invalid gzip header"),
            ResearchErrorCategory::Decode
        );
        assert_eq!(
            classify_error_chain_message("connection reset by peer"),
            ResearchErrorCategory::Network
        );
    }

    #[test]
    fn no_proxy_matching_handles_wildcards_suffixes_and_ports() {
        assert!(host_matches_no_proxy("internal.corp.local", Some(443), "*"));
        assert!(host_matches_no_proxy(
            "api.corp.local",
            Some(443),
            "localhost,.corp.local"
        ));
        assert!(!host_matches_no_proxy(
            "notcorp.local",
            Some(443),
            "corp.local"
        ));
        assert!(host_matches_no_proxy(
            "localhost",
            Some(8080),
            "localhost:8080"
        ));
        assert!(!host_matches_no_proxy(
            "localhost",
            Some(9090),
            "localhost:8080"
        ));
    }

    #[test]
    fn build_pooled_client_and_shared_client_succeed() {
        let client = build_pooled_client(&HttpClientOptions::for_browser_fetch(10));
        assert!(client.is_ok());
        assert!(shared_http_client().is_ok());
        assert!(shared_ipv4_http_client().is_ok());
    }

    #[test]
    fn sort_addrs_ipv4_first_preserves_relative_order() {
        let v6_a: SocketAddr = "[2600:9000:2120::1]:443".parse().unwrap();
        let v4_a: SocketAddr = "99.84.41.67:443".parse().unwrap();
        let v6_b: SocketAddr = "[2600:9000:2120::2]:443".parse().unwrap();
        let v4_b: SocketAddr = "99.84.41.68:443".parse().unwrap();

        let sorted = sort_addrs_ipv4_first(vec![v6_a, v4_a, v6_b, v4_b]);
        assert_eq!(sorted, vec![v4_a, v4_b, v6_a, v6_b]);
    }

    #[test]
    fn api_options_cap_connect_timeout_at_8s_and_allow_override() {
        let api = HttpClientOptions::for_api(20);
        assert_eq!(api.timeout, Duration::from_secs(20));
        assert_eq!(api.connect_timeout, Duration::from_secs(8));
        assert!(!api.force_ipv4);

        let v4 = HttpClientOptions::for_api(25)
            .with_connect_timeout(Duration::from_secs(6))
            .with_force_ipv4(true);
        assert_eq!(v4.timeout, Duration::from_secs(25));
        assert_eq!(v4.connect_timeout, Duration::from_secs(6));
        assert!(v4.force_ipv4);
    }
}
