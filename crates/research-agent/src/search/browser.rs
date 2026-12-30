use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use scraper::{Html, Selector};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::Semaphore;
use tracing::{debug, warn};
use url::Url;

use crate::error::{ResearchError, Result};
use crate::http::{
    HttpClientOptions, build_pooled_client, format_reqwest_error, is_connect_or_reset_error,
    shared_ipv4_http_client,
};
use crate::search::ddg::{detect_ddg_challenge, parse_ddg_lite_html};
use crate::search::{SearchProvider, build_search_item, is_vietnamese_query};
use crate::types::{SearchProviderConfig, SearchProviderKind, SearchQuery, SearchResultItem};
use crate::url_utils::dedupe_search_results;

/// Maximum bytes buffered from headless browser `--dump-dom` stdout (8 MiB).
pub const MAX_HEADLESS_DOM_BYTES: usize = 8 * 1024 * 1024;
/// Maximum bytes buffered from headless browser stderr (64 KiB).
const MAX_HEADLESS_STDERR_BYTES: usize = 64 * 1024;

async fn read_pipe_bounded<R: AsyncRead + Unpin>(
    mut pipe: R,
    max_bytes: usize,
) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = pipe.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        let remaining = max_bytes.saturating_sub(out.len());
        if remaining > 0 {
            out.extend_from_slice(&chunk[..n.min(remaining)]);
        }
        // Keep draining excess bytes without allocating so the child never deadlocks on a full pipe.
    }
    Ok(out)
}

/// Global concurrency gate for headless Chromium/Edge CLI launches to prevent
/// Windows cold-start thrashing and temp-profile storms.
fn headless_cli_semaphore() -> &'static Semaphore {
    static SEM: OnceLock<Semaphore> = OnceLock::new();
    SEM.get_or_init(|| Semaphore::new(1))
}

/// Rendered DOM snapshot returned by a [`HiddenBrowserBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserPageSnapshot {
    pub url: String,
    pub html: String,
}

/// Pure-Rust abstraction over a hidden/headless browser capable of loading a URL
/// without showing any visible window and returning the rendered DOM HTML.
///
/// In the EAA desktop app, this is implemented by a hidden Tauri WebView
/// (`WebviewWindowBuilder::new(...).visible(false)`). In CLI/headless/test
/// environments, [`HeadlessBrowserBackend`] provides an automatic fallback using
/// an installed headless Chromium/Edge/Chrome binary or browser-profiled HTTP.
#[async_trait]
pub trait HiddenBrowserBackend: Send + Sync {
    fn backend_name(&self) -> &'static str;

    async fn fetch_rendered_html(
        &self,
        url: &str,
        timeout_secs: u64,
    ) -> Result<BrowserPageSnapshot>;
}

/// Supported zero-config web search engines queried through the hidden browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BrowserSearchEngine {
    DuckDuckGoHtml,
    Bing,
    Google,
}

impl BrowserSearchEngine {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DuckDuckGoHtml => "duckduckgo_html",
            Self::Bing => "bing",
            Self::Google => "google",
        }
    }

    pub fn default_chain() -> Vec<Self> {
        vec![Self::DuckDuckGoHtml, Self::Bing, Self::Google]
    }

    pub fn build_search_url(self, query: &SearchQuery) -> String {
        let encoded = url::form_urlencoded::byte_serialize(query.query.as_bytes())
            .collect::<String>();
        let max = query.max_results.clamp(1, 20);
        match self {
            Self::DuckDuckGoHtml => {
                let mut url = format!("https://html.duckduckgo.com/html/?q={encoded}");
                if let Some(days) = query.days {
                    let df = if days <= 1 {
                        "d"
                    } else if days <= 7 {
                        "w"
                    } else if days <= 31 {
                        "m"
                    } else {
                        "y"
                    };
                    url.push_str("&df=");
                    url.push_str(df);
                }
                url
            }
            Self::Bing => format!("https://www.bing.com/search?q={encoded}&count={max}"),
            Self::Google => {
                let hl = if is_vietnamese_query(query) { "vi" } else { "en" };
                format!("https://www.google.com/search?q={encoded}&hl={hl}&num={max}")
            }
        }
    }
}

/// Standalone hidden-browser backend that discovers a local Chromium/Edge/Chrome
/// executable and runs it in hidden `--headless=new --dump-dom` mode (with
/// `CREATE_NO_WINDOW` on Windows), falling back gracefully to a browser-header
/// HTTP fetch if no local browser binary is installed.
pub struct HeadlessBrowserBackend {
    browser_bin: Option<PathBuf>,
    http_client: reqwest::Client,
}

impl HeadlessBrowserBackend {
    pub fn auto() -> Result<Self> {
        Self::with_binary(discover_headless_browser_binary())
    }

    pub fn with_binary(browser_bin: Option<PathBuf>) -> Result<Self> {
        let http_client = build_pooled_client(&HttpClientOptions::for_browser_fetch(20))?;
        Ok(Self {
            browser_bin,
            http_client,
        })
    }

    pub fn browser_binary(&self) -> Option<&PathBuf> {
        self.browser_bin.as_ref()
    }

    async fn fetch_via_headless_cli(
        bin: &PathBuf,
        url: &str,
        timeout_secs: u64,
    ) -> Result<BrowserPageSnapshot> {
        let _permit = headless_cli_semaphore()
            .acquire()
            .await
            .map_err(|_| ResearchError::ProviderFailed {
                provider: "hidden-browser-cli".to_string(),
                message: "headless browser semaphore closed".to_string(),
            })?;

        // Use an isolated temporary user-data-dir so headless Edge/Chrome never
        // collides with or hands off to an already-running desktop browser profile.
        let temp_profile = std::env::temp_dir().join(format!(
            "eaa_research_headless_{}",
            uuid::Uuid::new_v4().simple()
        ));
        let _ = std::fs::create_dir_all(&temp_profile);
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _profile_guard = TempDirGuard(temp_profile.clone());
        let user_data_arg = format!("--user-data-dir={}", temp_profile.display());

        let mut cmd = Command::new(bin);
        cmd.args([
            "--headless=new",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--disable-background-networking",
            "--disable-background-timer-throttling",
            "--disable-renderer-backgrounding",
            "--disable-backgrounding-occluded-windows",
            "--disable-features=CalculateNativeWinOcclusion",
            "--disable-sync",
            "--mute-audio",
            "--window-size=1280,900",
            "--virtual-time-budget=4500",
            &user_data_arg,
            "--dump-dom",
            url,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd.spawn().map_err(|err| ResearchError::ProviderFailed {
            provider: "hidden-browser-cli".to_string(),
            message: format!("failed to launch headless browser `{}`: {err}", bin.display()),
        })?;
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let wait_fut = async {
            let stdout_fut = async {
                match stdout_pipe {
                    Some(p) => read_pipe_bounded(p, MAX_HEADLESS_DOM_BYTES)
                        .await
                        .unwrap_or_default(),
                    None => Vec::new(),
                }
            };
            let stderr_fut = async {
                match stderr_pipe {
                    Some(p) => read_pipe_bounded(p, MAX_HEADLESS_STDERR_BYTES)
                        .await
                        .unwrap_or_default(),
                    None => Vec::new(),
                }
            };
            let (status_res, stdout, stderr) = tokio::join!(child.wait(), stdout_fut, stderr_fut);
            let status = status_res?;
            Ok::<_, std::io::Error>((status, stdout, stderr))
        };

        let (status, stdout, stderr) = match tokio::time::timeout(
            Duration::from_secs(timeout_secs.max(3)),
            wait_fut,
        )
        .await
        {
            Ok(Ok(res)) => res,
            Ok(Err(err)) => {
                return Err(ResearchError::ProviderFailed {
                    provider: "hidden-browser-cli".to_string(),
                    message: format!("failed reading headless browser `{}`: {err}", bin.display()),
                });
            }
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(ResearchError::Timeout {
                    url: url.to_string(),
                });
            }
        };

        let html = String::from_utf8(stdout)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
        if html.trim().is_empty() {
            let stderr_preview: String = String::from_utf8_lossy(&stderr)
                .chars()
                .take(240)
                .collect();
            return Err(ResearchError::ProviderFailed {
                provider: "hidden-browser-cli".to_string(),
                message: format!(
                    "headless browser returned empty DOM (exit={:?}): {stderr_preview}",
                    status.code()
                ),
            });
        }

        Ok(BrowserPageSnapshot {
            url: url.to_string(),
            html,
        })
    }

    async fn fetch_via_browser_http(
        &self,
        url: &str,
        timeout_secs: u64,
    ) -> Result<BrowserPageSnapshot> {
        let timeout = Duration::from_secs(timeout_secs.max(3));
        let send_with_client = |client: &reqwest::Client| {
            client
                .get(url)
                .timeout(timeout)
                .header("Upgrade-Insecure-Requests", "1")
                .send()
        };

        let resp = match send_with_client(&self.http_client).await {
            Ok(r) => r,
            Err(first_err) if is_connect_or_reset_error(&first_err) => {
                debug!(
                    url,
                    error = %format_reqwest_error(url, &first_err),
                    "browser HTTP connect/reset error; retrying once over IPv4"
                );
                let v4_client = shared_ipv4_http_client()?;
                send_with_client(&v4_client)
                    .await
                    .map_err(|err| ResearchError::from_reqwest(url, err))?
            }
            Err(err) => return Err(ResearchError::from_reqwest(url, err)),
        };

        let final_url = resp.url().to_string();
        let status = resp.status();
        let html = resp.text().await.map_err(|err| {
            let mapped = ResearchError::from_reqwest(final_url.clone(), err);
            match mapped {
                ResearchError::Tls { .. }
                | ResearchError::Proxy { .. }
                | ResearchError::Timeout { .. } => mapped,
                ResearchError::Http(inner) => ResearchError::ProviderFailed {
                    provider: "hidden-browser-http".to_string(),
                    message: format!(
                        "failed reading response body: {}",
                        format_reqwest_error(&final_url, &inner)
                    ),
                },
                other => other,
            }
        })?;

        if status == reqwest::StatusCode::ACCEPTED {
            return Err(ResearchError::Challenge {
                provider: "hidden-browser-http".to_string(),
                url: final_url,
                kind: "HTTP 202".to_string(),
            });
        }
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(ResearchError::HttpStatus {
                url: final_url,
                status: 429,
            });
        }
        if !status.is_success() {
            return Err(ResearchError::ProviderFailed {
                provider: "hidden-browser-http".to_string(),
                message: format!("HTTP {}", status.as_u16()),
            });
        }

        Ok(BrowserPageSnapshot {
            url: final_url,
            html,
        })
    }
}

#[async_trait]
impl HiddenBrowserBackend for HeadlessBrowserBackend {
    fn backend_name(&self) -> &'static str {
        if self.browser_bin.is_some() {
            "headless_chromium"
        } else {
            "browser_http_fallback"
        }
    }

    async fn fetch_rendered_html(
        &self,
        url: &str,
        timeout_secs: u64,
    ) -> Result<BrowserPageSnapshot> {
        let budget = timeout_secs.clamp(4, 30);
        if let Some(ref bin) = self.browser_bin {
            // Generous cold-start budget on Windows where headless Chromium/Edge takes 5-15s.
            let cli_timeout = budget.clamp(12, 25);
            match Self::fetch_via_headless_cli(bin, url, cli_timeout).await {
                Ok(snap) => return Ok(snap),
                Err(err) => {
                    debug!(
                        browser = %bin.display(),
                        url,
                        error = %err,
                        "headless browser CLI fetch failed; falling back to browser-profiled HTTP"
                    );
                }
            }
        }
        let http_timeout = budget.clamp(6, 15);
        self.fetch_via_browser_http(url, http_timeout).await
    }
}

/// Discovers a local Chromium/Edge/Chrome binary suitable for hidden `--headless` execution.
pub fn discover_headless_browser_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("EAA_HEADLESS_BROWSER_BIN") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    {
        for env_var in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
            if let Ok(base) = std::env::var(env_var) {
                let root = PathBuf::from(base);
                candidates.push(root.join("Microsoft/Edge/Application/msedge.exe"));
                candidates.push(root.join("Google/Chrome/Application/chrome.exe"));
                candidates.push(root.join("Chromium/Application/chrome.exe"));
                candidates.push(
                    root.join("BraveSoftware/Brave-Browser/Application/brave.exe"),
                );
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from(
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        ));
        candidates.push(PathBuf::from(
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ));
        candidates.push(PathBuf::from(
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for p in [
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/usr/bin/microsoft-edge",
            "/snap/bin/chromium",
        ] {
            candidates.push(PathBuf::from(p));
        }
    }

    if let Some(found) = candidates.into_iter().find(|p| p.is_file()) {
        return Some(found);
    }

    if let Ok(path_var) = std::env::var("PATH") {
        #[cfg(windows)]
        let names = ["msedge.exe", "chrome.exe", "chromium.exe"];
        #[cfg(not(windows))]
        let names = [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
        ];
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    None
}

/// Zero-config search provider backed by EAA's hidden browser (Tauri hidden WebView
/// or headless system Chromium/Edge) with multi-engine failover across DuckDuckGo,
/// Bing, and Google.
pub struct HiddenBrowserSearchProvider {
    id: String,
    backend: Arc<dyn HiddenBrowserBackend>,
    engines: Vec<BrowserSearchEngine>,
    timeout_secs: u64,
}

impl HiddenBrowserSearchProvider {
    pub fn new(
        config: &SearchProviderConfig,
        backend: Option<Arc<dyn HiddenBrowserBackend>>,
    ) -> Result<Self> {
        let backend = match backend {
            Some(b) => b,
            None => Arc::new(HeadlessBrowserBackend::auto()?),
        };
        let engines = parse_engine_preference(config.endpoint.as_deref());
        Ok(Self {
            id: config.id.clone(),
            backend,
            engines,
            timeout_secs: config.timeout_secs.max(5),
        })
    }

    pub fn with_backend(
        id: impl Into<String>,
        backend: Arc<dyn HiddenBrowserBackend>,
    ) -> Self {
        Self {
            id: id.into(),
            backend,
            engines: BrowserSearchEngine::default_chain(),
            timeout_secs: 20,
        }
    }

    pub fn with_engines(mut self, engines: Vec<BrowserSearchEngine>) -> Self {
        if !engines.is_empty() {
            self.engines = engines;
        }
        self
    }

    pub fn default_fallback(backend: Option<Arc<dyn HiddenBrowserBackend>>) -> Result<Self> {
        Self::new(
            &SearchProviderConfig::new("hidden-browser", SearchProviderKind::HiddenBrowser),
            backend,
        )
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend.backend_name()
    }
}

fn parse_engine_preference(endpoint: Option<&str>) -> Vec<BrowserSearchEngine> {
    let Some(raw) = endpoint.map(str::trim).filter(|s| !s.is_empty()) else {
        return BrowserSearchEngine::default_chain();
    };
    let mut engines = Vec::new();
    for token in raw.split(',') {
        let engine = match token.trim().to_ascii_lowercase().as_str() {
            "ddg" | "duckduckgo" | "duckduckgo_html" => Some(BrowserSearchEngine::DuckDuckGoHtml),
            "bing" => Some(BrowserSearchEngine::Bing),
            "google" => Some(BrowserSearchEngine::Google),
            _ => None,
        };
        if let Some(e) = engine
            && !engines.contains(&e)
        {
            engines.push(e);
        }
    }
    if engines.is_empty() {
        BrowserSearchEngine::default_chain()
    } else {
        engines
    }
}

#[async_trait]
impl SearchProvider for HiddenBrowserSearchProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> SearchProviderKind {
        SearchProviderKind::HiddenBrowser
    }

    async fn search(&self, query: &SearchQuery) -> Result<Vec<SearchResultItem>> {
        let max_results = query.max_results.clamp(1, 20) as usize;
        let mut engine_errors = Vec::new();

        for &engine in &self.engines {
            let search_url = engine.build_search_url(query);
            match self
                .backend
                .fetch_rendered_html(&search_url, self.timeout_secs)
                .await
            {
                Ok(snapshot) => {
                    let parsed = match engine {
                        BrowserSearchEngine::DuckDuckGoHtml => {
                            parse_ddg_browser_html(&snapshot.html, max_results)
                        }
                        BrowserSearchEngine::Bing => {
                            parse_bing_serp_html(&snapshot.html, max_results)
                        }
                        BrowserSearchEngine::Google => {
                            parse_google_serp_html(&snapshot.html, max_results)
                        }
                    };
                    match parsed {
                        Ok(items) if !items.is_empty() => {
                            let mut deduped = dedupe_search_results(items);
                            deduped.truncate(max_results);
                            return Ok(deduped);
                        }
                        Ok(_) => {
                            let msg = format!(
                                "engine '{}' returned 0 extractable results via {}",
                                engine.as_str(),
                                self.backend.backend_name()
                            );
                            warn!(provider = %self.id, "{msg}");
                            engine_errors.push(msg);
                        }
                        Err(err) => {
                            let msg = format!("engine '{}' parse/challenge error: {err}", engine.as_str());
                            warn!(provider = %self.id, "{msg}");
                            engine_errors.push(msg);
                        }
                    }
                }
                Err(err) => {
                    let msg = format!(
                        "engine '{}' fetch failed via {}: {err}",
                        engine.as_str(),
                        self.backend.backend_name()
                    );
                    warn!(provider = %self.id, "{msg}");
                    engine_errors.push(msg);
                }
            }
        }

        Err(ResearchError::ProviderFailed {
            provider: self.id.clone(),
            message: format!(
                "hidden browser search exhausted all engines ({}): {}",
                self.backend.backend_name(),
                engine_errors.join("; ")
            ),
        })
    }
}

/// Detects generic anti-bot / CAPTCHA pages so the router fails over cleanly to the
/// next engine without ever attempting to solve or bypass a challenge.
pub(crate) fn detect_serp_challenge(html: &str) -> Option<&'static str> {
    if let Some(m) = detect_ddg_challenge(html) {
        return Some(m);
    }
    let lower = html.to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "unusual traffic from your computer network",
        "our systems have detected unusual traffic",
        "recaptcha/api.js",
        "id=\"captcha-form\"",
        "/sorry/index",
        "please verify you are human",
        "verify you are a human",
        "/turing/captcha",
        "challenges.cloudflare.com",
    ];
    MARKERS
        .iter()
        .copied()
        .find(|marker| lower.contains(marker))
}

/// Parses DuckDuckGo HTML or full rendered DOM results, tagged as `HiddenBrowser`.
pub fn parse_ddg_browser_html(html: &str, max_results: usize) -> Result<Vec<SearchResultItem>> {
    if let Some(marker) = detect_serp_challenge(html) {
        return Err(ResearchError::Challenge {
            provider: "hidden-browser:duckduckgo".to_string(),
            url: String::new(),
            kind: marker.to_string(),
        });
    }

    let mut items = parse_ddg_lite_html(html, max_results)?;
    for item in &mut items {
        item.provider = SearchProviderKind::HiddenBrowser;
    }
    if !items.is_empty() {
        return Ok(items);
    }

    // Fallback selector for JS-rendered DuckDuckGo main SERP (`article[data-testid="result"]`).
    let document = Html::parse_document(html);
    let article_sel = Selector::parse("article[data-testid='result']")
        .map_err(|e| ResearchError::ParseError(format!("ddg article selector: {e}")))?;
    let title_sel = Selector::parse("a[data-testid='result-title-a'], h2 a[href]")
        .map_err(|e| ResearchError::ParseError(format!("ddg title selector: {e}")))?;
    let snippet_sel = Selector::parse("[data-result='snippet'], [data-testid='result-snippet']")
        .map_err(|e| ResearchError::ParseError(format!("ddg snippet selector: {e}")))?;

    let mut out = Vec::new();
    for article in document.select(&article_sel) {
        if out.len() >= max_results {
            break;
        }
        let Some(link) = article.select(&title_sel).next() else {
            continue;
        };
        let Some(href) = link.value().attr("href") else {
            continue;
        };
        if !href.starts_with("http://") && !href.starts_with("https://") {
            continue;
        }
        if is_engine_internal_host(href, &["duckduckgo.com"]) {
            continue;
        }
        let title = link.text().collect::<Vec<_>>().join(" ");
        let snippet = article
            .select(&snippet_sel)
            .next()
            .map(|el| el.text().collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        if let Some(item) = build_search_item(
            href.to_string(),
            title,
            snippet,
            None,
            None,
            None,
            SearchProviderKind::HiddenBrowser,
        ) {
            out.push(item);
        }
    }
    Ok(out)
}

/// Parses Bing web search SERP HTML into normalized [`SearchResultItem`] entries.
pub fn parse_bing_serp_html(html: &str, max_results: usize) -> Result<Vec<SearchResultItem>> {
    if let Some(marker) = detect_serp_challenge(html) {
        return Err(ResearchError::Challenge {
            provider: "hidden-browser:bing".to_string(),
            url: String::new(),
            kind: marker.to_string(),
        });
    }

    let document = Html::parse_document(html);
    let item_sel = Selector::parse("li.b_algo")
        .map_err(|e| ResearchError::ParseError(format!("bing item selector: {e}")))?;
    let link_sel = Selector::parse("h2 a[href]")
        .map_err(|e| ResearchError::ParseError(format!("bing link selector: {e}")))?;
    let snippet_sel = Selector::parse(".b_caption p, p.b_lineclamp2, p.b_lineclamp3, p.b_lineclamp4, .b_algoSlug, p")
        .map_err(|e| ResearchError::ParseError(format!("bing snippet selector: {e}")))?;

    let mut items = Vec::new();
    for node in document.select(&item_sel) {
        if items.len() >= max_results {
            break;
        }
        let Some(link) = node.select(&link_sel).next() else {
            continue;
        };
        let Some(raw_href) = link.value().attr("href") else {
            continue;
        };
        let resolved = resolve_bing_href(raw_href);
        if (!resolved.starts_with("http://") && !resolved.starts_with("https://"))
            || is_engine_internal_host(&resolved, &["bing.com", "microsoft.com"])
        {
            continue;
        }
        let title = link.text().collect::<Vec<_>>().join(" ");
        let snippet = node
            .select(&snippet_sel)
            .next()
            .map(|el| el.text().collect::<Vec<_>>().join(" "))
            .unwrap_or_default();

        if let Some(item) = build_search_item(
            resolved,
            title,
            snippet,
            None,
            None,
            None,
            SearchProviderKind::HiddenBrowser,
        ) {
            items.push(item);
        }
    }

    Ok(items)
}

/// Parses Google web search SERP HTML into normalized [`SearchResultItem`] entries.
pub fn parse_google_serp_html(html: &str, max_results: usize) -> Result<Vec<SearchResultItem>> {
    if let Some(marker) = detect_serp_challenge(html) {
        return Err(ResearchError::Challenge {
            provider: "hidden-browser:google".to_string(),
            url: String::new(),
            kind: marker.to_string(),
        });
    }

    let document = Html::parse_document(html);
    let tf2cxc_sel = Selector::parse("div.tF2Cxc")
        .map_err(|e| ResearchError::ParseError(format!("google tF2Cxc selector: {e}")))?;
    let mjjyud_sel = Selector::parse("div.MjjYud")
        .map_err(|e| ResearchError::ParseError(format!("google MjjYud selector: {e}")))?;
    let g_sel = Selector::parse("div.g")
        .map_err(|e| ResearchError::ParseError(format!("google div.g selector: {e}")))?;
    let link_sel = Selector::parse("a[href]")
        .map_err(|e| ResearchError::ParseError(format!("google link selector: {e}")))?;
    let h3_sel = Selector::parse("h3")
        .map_err(|e| ResearchError::ParseError(format!("google h3 selector: {e}")))?;
    let snippet_sel = Selector::parse("div.VwiC3b, span.aCOpRe, div.IsZvec, div.s3v9rd")
        .map_err(|e| ResearchError::ParseError(format!("google snippet selector: {e}")))?;

    // Prefer non-overlapping leaf containers so wrapper `div.MjjYud` never eats sibling
    // results or pairs the wrong snippet with a nested card.
    let containers: Vec<scraper::ElementRef<'_>> = {
        let tf_nodes: Vec<_> = document.select(&tf2cxc_sel).collect();
        if !tf_nodes.is_empty() {
            tf_nodes
        } else {
            let mjj_leaf: Vec<_> = document
                .select(&mjjyud_sel)
                .filter(|node| {
                    node.select(&mjjyud_sel).nth(1).is_none()
                        && node.select(&tf2cxc_sel).next().is_none()
                })
                .collect();
            if !mjj_leaf.is_empty() {
                mjj_leaf
            } else {
                document
                    .select(&g_sel)
                    .filter(|node| node.select(&g_sel).nth(1).is_none())
                    .collect()
            }
        }
    };

    let mut items = Vec::new();
    let mut seen_urls = std::collections::HashSet::new();

    for container in containers {
        if items.len() >= max_results {
            break;
        }
        let Some((resolved_url, title)) = container.select(&link_sel).find_map(|a| {
            let h3 = a.select(&h3_sel).next()?;
            let href = a.value().attr("href")?;
            let resolved = resolve_google_href(href)?;
            if is_engine_internal_host(
                &resolved,
                &[
                    "google.com",
                    "googleusercontent.com",
                    "gstatic.com",
                    "googleapis.com",
                ],
            ) {
                return None;
            }
            let title = h3.text().collect::<Vec<_>>().join(" ");
            Some((resolved, title))
        }) else {
            continue;
        };

        if !seen_urls.insert(resolved_url.clone()) {
            continue;
        }

        let snippet = container
            .select(&snippet_sel)
            .next()
            .map(|el| el.text().collect::<Vec<_>>().join(" "))
            .unwrap_or_default();

        if let Some(item) = build_search_item(
            resolved_url,
            title,
            snippet,
            None,
            None,
            None,
            SearchProviderKind::HiddenBrowser,
        ) {
            items.push(item);
        }
    }

    Ok(items)
}

fn resolve_bing_href(raw_href: &str) -> String {
    let trimmed = raw_href.trim();
    if let Ok(parsed) = Url::parse(trimmed) {
        if parsed
            .host_str()
            .is_some_and(|h| h == "www.bing.com" || h.ends_with(".bing.com"))
            && parsed.path().starts_with("/ck/a")
        {
            if let Some((_, u_val)) = parsed.query_pairs().find(|(k, _)| k == "u") {
                if let Some(encoded) = u_val.strip_prefix("a1") {
                    if let Some(decoded) = decode_base64url_utf8(encoded) {
                        if decoded.starts_with("http://") || decoded.starts_with("https://") {
                            return decoded;
                        }
                    }
                }
            }
        }
    }
    trimmed.to_string()
}

fn resolve_google_href(raw_href: &str) -> Option<String> {
    let trimmed = raw_href.trim();
    if trimmed.starts_with("/url?") {
        let full = format!("https://www.google.com{trimmed}");
        let parsed = Url::parse(&full).ok()?;
        let (_, target) = parsed
            .query_pairs()
            .find(|(k, _)| k == "q" || k == "url")?;
        let target = target.into_owned();
        if target.starts_with("http://") || target.starts_with("https://") {
            return Some(target);
        }
        return None;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        if let Ok(parsed) = Url::parse(trimmed) {
            if parsed.host_str().is_some_and(|h| h.ends_with("google.com"))
                && parsed.path() == "/url"
            {
                if let Some((_, target)) = parsed
                    .query_pairs()
                    .find(|(k, _)| k == "q" || k == "url")
                {
                    let target = target.into_owned();
                    if target.starts_with("http://") || target.starts_with("https://") {
                        return Some(target);
                    }
                }
                return None;
            }
        }
        return Some(trimmed.to_string());
    }
    None
}

fn is_engine_internal_host(url: &str, blocked_suffixes: &[&str]) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return true;
    };
    let Some(host) = parsed.host_str() else {
        return true;
    };
    let lower = host.to_ascii_lowercase();
    blocked_suffixes
        .iter()
        .any(|suffix| lower == *suffix || lower.ends_with(&format!(".{suffix}")))
}

fn decode_base64url_utf8(input: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;

    for b in input.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(((buf >> bits) & 0xFF) as u8);
        }
    }

    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct MockBrowserBackend {
        responses: Mutex<Vec<Result<BrowserPageSnapshot>>>,
        seen_urls: Mutex<Vec<String>>,
    }

    impl MockBrowserBackend {
        fn new(responses: Vec<Result<BrowserPageSnapshot>>) -> Self {
            Self {
                responses: Mutex::new(responses),
                seen_urls: Mutex::new(Vec::new()),
            }
        }

        fn seen(&self) -> Vec<String> {
            self.seen_urls.lock().expect("lock").clone()
        }
    }

    #[async_trait]
    impl HiddenBrowserBackend for MockBrowserBackend {
        fn backend_name(&self) -> &'static str {
            "mock_hidden_browser"
        }

        async fn fetch_rendered_html(
            &self,
            url: &str,
            _timeout_secs: u64,
        ) -> Result<BrowserPageSnapshot> {
            self.seen_urls.lock().expect("lock").push(url.to_string());
            let mut guard = self.responses.lock().expect("lock");
            if guard.is_empty() {
                return Err(ResearchError::ProviderFailed {
                    provider: "mock".to_string(),
                    message: "no more mock responses".to_string(),
                });
            }
            guard.remove(0)
        }
    }

    #[test]
    fn bing_parser_extracts_results_and_unwraps_ck_base64_links() {
        // base64url("https://rust-lang.org/learn") = "aHR0cHM6Ly9ydXN0LWxhbmcub3JnL2xlYXJu"
        let html = r#"
        <html><body>
          <ol id="b_results">
            <li class="b_algo">
              <h2><a href="https://www.bing.com/ck/a?u=a1aHR0cHM6Ly9ydXN0LWxhbmcub3JnL2xlYXJu&ntb=1">Learn Rust</a></h2>
              <div class="b_caption"><p>Official Rust documentation and guides.</p></div>
            </li>
            <li class="b_algo">
              <h2><a href="https://www.bing.com/images/search?q=rust">Bing Internal</a></h2>
              <div class="b_caption"><p>Should be ignored.</p></div>
            </li>
            <li class="b_algo">
              <h2><a href="https://tokio.rs/tokio/tutorial">Tokio Tutorial</a></h2>
              <div class="b_caption"><p>Async Rust runtime tutorial.</p></div>
            </li>
          </ol>
        </body></html>
        "#;

        let items = parse_bing_serp_html(html, 5).expect("parse bing");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Learn Rust");
        assert_eq!(items[0].canonical_url, "https://rust-lang.org/learn");
        assert_eq!(items[0].snippet, "Official Rust documentation and guides.");
        assert_eq!(items[0].provider, SearchProviderKind::HiddenBrowser);
        assert_eq!(items[1].canonical_url, "https://tokio.rs/tokio/tutorial");
    }

    #[test]
    fn google_parser_extracts_results_and_unwraps_redirect_urls() {
        let html = r#"
        <html><body>
          <div class="MjjYud">
            <div class="g">
              <a href="/url?q=https%3A%2F%2Fdocs.rs%2Fserde%2Flatest%2Fserde%2F&sa=U"><h3>Serde Docs</h3></a>
              <div class="VwiC3b">Serialization framework for Rust.</div>
            </div>
          </div>
          <div class="MjjYud">
            <div class="g">
              <a href="https://accounts.google.com/ServiceLogin"><h3>Sign in</h3></a>
              <div class="VwiC3b">Internal google link</div>
            </div>
          </div>
          <div class="MjjYud">
            <div class="g">
              <a href="https://example.org/benchmark?utm_source=google"><h3>Benchmark 2026</h3></a>
              <div class="VwiC3b">Verified benchmark results.</div>
            </div>
          </div>
        </body></html>
        "#;

        let items = parse_google_serp_html(html, 5).expect("parse google");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Serde Docs");
        assert_eq!(items[0].canonical_url, "https://docs.rs/serde/latest/serde");
        assert_eq!(items[0].snippet, "Serialization framework for Rust.");
        assert_eq!(items[1].title, "Benchmark 2026");
        assert_eq!(items[1].canonical_url, "https://example.org/benchmark");
    }

    #[tokio::test]
    async fn hidden_browser_provider_fails_over_from_ddg_challenge_to_bing() {
        let ddg_challenge = BrowserPageSnapshot {
            url: "https://html.duckduckgo.com/html/?q=rust".to_string(),
            html: r#"<html><body><div class="anomaly-modal">Bots use DuckDuckGo</div></body></html>"#
                .to_string(),
        };
        let bing_ok = BrowserPageSnapshot {
            url: "https://www.bing.com/search?q=rust".to_string(),
            html: r#"
            <html><body>
              <li class="b_algo">
                <h2><a href="https://example.com/verified-fact">Verified Fact</a></h2>
                <div class="b_caption"><p>Cross-checked via Bing in hidden browser.</p></div>
              </li>
            </body></html>
            "#
            .to_string(),
        };

        let mock = Arc::new(MockBrowserBackend::new(vec![Ok(ddg_challenge), Ok(bing_ok)]));
        let provider = HiddenBrowserSearchProvider::with_backend("browser", mock.clone());
        let items = provider
            .search(&SearchQuery::new("rust 2026").with_max_results(5))
            .await
            .expect("failover to bing succeeds");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Verified Fact");
        assert_eq!(items[0].canonical_url, "https://example.com/verified-fact");
        assert_eq!(items[0].provider, SearchProviderKind::HiddenBrowser);

        let seen = mock.seen();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].contains("html.duckduckgo.com"));
        assert!(seen[1].contains("www.bing.com"));
    }

    #[tokio::test]
    async fn hidden_browser_provider_fails_over_through_ddg_and_bing_to_google() {
        let ddg_empty = BrowserPageSnapshot {
            url: "https://html.duckduckgo.com/html/?q=ai".to_string(),
            html: "<html><body><div>No results</div></body></html>".to_string(),
        };
        let bing_captcha = BrowserPageSnapshot {
            url: "https://www.bing.com/search?q=ai".to_string(),
            html: "<html><body><div>Please verify you are human</div></body></html>".to_string(),
        };
        let google_ok = BrowserPageSnapshot {
            url: "https://www.google.com/search?q=ai".to_string(),
            html: r#"
            <html><body>
              <div class="g">
                <a href="https://arxiv.org/abs/2601.12345"><h3>AI Paper 2026</h3></a>
                <div class="VwiC3b">New findings on autonomous agents.</div>
              </div>
            </body></html>
            "#
            .to_string(),
        };

        let mock = Arc::new(MockBrowserBackend::new(vec![
            Ok(ddg_empty),
            Ok(bing_captcha),
            Ok(google_ok),
        ]));
        let provider = HiddenBrowserSearchProvider::with_backend("browser", mock.clone());
        let items = provider
            .search(&SearchQuery::new("ai agents"))
            .await
            .expect("failover to google succeeds");

        assert_eq!(items.len(), 1);
        assert_eq!(items[0].domain, "arxiv.org");
        assert_eq!(mock.seen().len(), 3);
    }

    #[test]
    fn google_parser_prefers_tf2cxc_and_skips_outer_nested_mjjyud() {
        let html = r#"
        <html><body>
          <div class="MjjYud">
            <div class="MjjYud">
              <div class="tF2Cxc">
                <a href="https://example.com/first"><h3>First Result</h3></a>
                <div class="VwiC3b">First snippet text.</div>
              </div>
            </div>
            <div class="MjjYud">
              <div class="tF2Cxc">
                <a href="https://example.org/second"><h3>Second Result</h3></a>
                <div class="VwiC3b">Second snippet text.</div>
              </div>
            </div>
          </div>
        </body></html>
        "#;

        let items = parse_google_serp_html(html, 5).expect("parse nested google");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "First Result");
        assert_eq!(items[0].snippet, "First snippet text.");
        assert_eq!(items[1].title, "Second Result");
        assert_eq!(items[1].snippet, "Second snippet text.");

        // Also test leaf MjjYud fallback when no tF2Cxc exists.
        let leaf_html = r#"
        <html><body>
          <div class="MjjYud">
            <div class="MjjYud">
              <a href="https://example.com/a"><h3>Card A</h3></a>
              <div class="VwiC3b">Snippet A.</div>
            </div>
            <div class="MjjYud">
              <a href="https://example.org/b"><h3>Card B</h3></a>
              <div class="VwiC3b">Snippet B.</div>
            </div>
          </div>
        </body></html>
        "#;
        let leaf_items = parse_google_serp_html(leaf_html, 5).expect("parse leaf mjjyud");
        assert_eq!(leaf_items.len(), 2);
        assert_eq!(leaf_items[0].snippet, "Snippet A.");
        assert_eq!(leaf_items[1].snippet, "Snippet B.");
    }

    #[test]
    fn google_search_url_is_language_aware() {
        let vn_url = BrowserSearchEngine::Google
            .build_search_url(&SearchQuery::new("lãi suất ngân hàng nhà nước"));
        assert!(vn_url.contains("hl=vi"));

        let en_url = BrowserSearchEngine::Google
            .build_search_url(&SearchQuery::new("federal reserve interest rate"));
        assert!(en_url.contains("hl=en"));

        let explicit_vi = BrowserSearchEngine::Google
            .build_search_url(&SearchQuery::new("VN-Index today").with_language("vi"));
        assert!(explicit_vi.contains("hl=vi"));
    }

    #[tokio::test]
    async fn bounded_pipe_reader_caps_allocation_and_drains_stream() {
        let payload = vec![b'x'; 25_000];
        let mut cursor = std::io::Cursor::new(payload);
        let read = read_pipe_bounded(&mut cursor, 4_096).await.expect("read");
        assert_eq!(read.len(), 4_096);
        assert_eq!(cursor.position(), 25_000, "full stream must be drained");
    }
}
