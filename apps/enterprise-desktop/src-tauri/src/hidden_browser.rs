use std::collections::HashMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use research_agent::{
    BrowserPageSnapshot, HeadlessBrowserBackend, HiddenBrowserBackend, ResearchError,
};
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tokio::sync::{Mutex, oneshot};
use url::Url;
use uuid::Uuid;

use crate::web_transport::DEFAULT_ANTI_THROTTLE_BROWSER_ARGS;

pub const RESEARCH_HIDDEN_WINDOW_LABEL: &str = "research-hidden-browser";
pub type SharedHiddenBrowserBackend = Arc<TauriHiddenBrowserBackend>;

#[cfg(test)]
const RESEARCH_SNAPSHOT_PLUGIN_CMD: &str = "plugin:research-bridge|on_research_browser_snapshot";
const BUILD_WEBVIEW_TIMEOUT_SECS: u64 = 6;
const MAX_WEBVIEW_FETCH_TIMEOUT_SECS: u64 = 12;
const CAPTURE_NUDGE_DELAY_SECS: u64 = 2;
const RESEARCH_IDLE_DESTROY_SECS: u64 = 45;

fn should_destroy_idle_webview(
    current_gen: u64,
    scheduled_gen: u64,
    has_active_request: bool,
) -> bool {
    current_gen == scheduled_gen && !has_active_request
}

/// Inlined Tauri v2 plugin exposing ONLY `on_research_browser_snapshot` to remote
/// origins rendered inside the isolated `research-hidden-browser` window via
/// `capabilities/research-browser.json` (`research-bridge:default`).
pub fn research_bridge_plugin<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("research-bridge")
        .invoke_handler(tauri::generate_handler![on_research_browser_snapshot])
        .build()
}

fn host_search_family(host: &str) -> Option<&'static str> {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower == "duckduckgo.com" || is_subdomain_of(&lower, "duckduckgo.com") {
        Some("duckduckgo")
    } else if lower == "bing.com" || is_subdomain_of(&lower, "bing.com") {
        Some("bing")
    } else if lower == "google.com"
        || is_subdomain_of(&lower, "google.com")
        || lower == "google.com.vn"
        || is_subdomain_of(&lower, "google.com.vn")
        || lower == "google.vn"
        || is_subdomain_of(&lower, "google.vn")
    {
        Some("google")
    } else {
        None
    }
}

fn is_serp_url(url: &Url) -> bool {
    url.host_str()
        .is_some_and(|h| host_search_family(h).is_some())
        && url.query_pairs().any(|(k, _)| k.eq_ignore_ascii_case("q"))
}

fn is_subdomain_of(host: &str, domain: &str) -> bool {
    host.len() > domain.len()
        && host.ends_with(domain)
        && host.as_bytes()[host.len() - domain.len() - 1] == b'.'
}

fn extract_normalized_query_param(url: &Url) -> Option<String> {
    url.query_pairs()
        .find(|(k, _)| k.eq_ignore_ascii_case("q"))
        .map(|(_, v)| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
}

fn contains_vietnamese_diacritics(text: &str) -> bool {
    const VI_CHARS: &str = "ăâđêôơưĂÂĐÊÔƠƯ\
        àáảãạằắẳẵặầấẩẫậèéẻẽẹềếểễệìíỉĩịòóỏõọồốổỗộờớởỡợùúủũụừứửữựỳýỷỹỵ\
        ÀÁẢÃẠẰẮẲẴẶẦẤẨẪẬÈÉẺẼẸỀẾỂỄỆÌÍỈĨỊÒÓỎÕỌỒỐỔỖỘỜỚỞỠỢÙÚỦŨỤỪỨỬỮỰỲÝỶỸỴ";
    text.chars().any(|ch| VI_CHARS.contains(ch))
}

fn is_non_ascii_query(text: &str) -> bool {
    text.chars().any(|ch| !ch.is_ascii())
}

/// Rewrites Google/Bing/DuckDuckGo search URLs so non-English / Vietnamese queries
/// are not forced to `&hl=en`. Non-search URLs and pure ASCII queries are left untouched.
pub fn normalize_search_url_language(url: &Url) -> Url {
    let Some(host) = url.host_str() else {
        return url.clone();
    };
    let Some(family) = host_search_family(host) else {
        return url.clone();
    };
    let Some(query_val) = url
        .query_pairs()
        .find(|(k, _)| k.eq_ignore_ascii_case("q"))
        .map(|(_, v)| v.into_owned())
    else {
        return url.clone();
    };

    let is_vi = contains_vietnamese_diacritics(&query_val);
    let is_non_ascii = is_non_ascii_query(&query_val);
    if !is_vi && !is_non_ascii {
        return url.clone();
    }

    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    let mut updated = url.clone();
    let mut new_pairs: Vec<(String, String)> = Vec::with_capacity(pairs.len() + 2);
    let mut changed = false;

    match family {
        "google" => {
            let has_gl = pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case("gl"));
            let mut has_hl = false;
            for (k, v) in pairs {
                if k.eq_ignore_ascii_case("hl") {
                    has_hl = true;
                    if v.eq_ignore_ascii_case("en") {
                        changed = true;
                        if is_vi {
                            new_pairs.push(("hl".to_string(), "vi".to_string()));
                        }
                        // For other non-ASCII scripts, drop hardcoded hl=en so Google auto-detects.
                        continue;
                    }
                }
                new_pairs.push((k, v));
            }
            if is_vi && !has_hl {
                new_pairs.push(("hl".to_string(), "vi".to_string()));
                changed = true;
            }
            if is_vi && !has_gl {
                new_pairs.push(("gl".to_string(), "VN".to_string()));
                changed = true;
            }
        }
        "bing" => {
            let has_setlang = pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case("setlang"));
            let has_cc = pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case("cc"));
            new_pairs.extend(pairs);
            if is_vi && !has_setlang {
                new_pairs.push(("setlang".to_string(), "vi".to_string()));
                changed = true;
            }
            if is_vi && !has_cc {
                new_pairs.push(("cc".to_string(), "VN".to_string()));
                changed = true;
            }
        }
        "duckduckgo" => {
            let has_kl = pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case("kl"));
            new_pairs.extend(pairs);
            if is_vi && !has_kl {
                new_pairs.push(("kl".to_string(), "vn-vi".to_string()));
                changed = true;
            }
        }
        _ => return url.clone(),
    }

    if !changed {
        return url.clone();
    }

    {
        let mut qp = updated.query_pairs_mut();
        qp.clear();
        for (k, v) in new_pairs {
            qp.append_pair(&k, &v);
        }
    }
    updated
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> Option<&'static str> {
    let octets = ip.octets();
    if ip.is_loopback() {
        Some("loopback IPv4")
    } else if ip.is_private() {
        Some("private RFC1918 IPv4")
    } else if ip.is_link_local() {
        Some("link-local/metadata IPv4")
    } else if ip.is_unspecified() {
        Some("unspecified IPv4")
    } else if ip.is_broadcast() {
        Some("broadcast IPv4")
    } else if ip.is_multicast() {
        Some("multicast IPv4")
    } else if octets[0] == 100 && (64..=127).contains(&octets[1]) {
        Some("carrier-grade NAT IPv4")
    } else if octets[0] == 0 {
        Some("this-network IPv4")
    } else {
        None
    }
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> Option<&'static str> {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(mapped);
    }
    if ip.is_loopback() {
        Some("loopback IPv6")
    } else if ip.is_unspecified() {
        Some("unspecified IPv6")
    } else if ip.is_multicast() {
        Some("multicast IPv6")
    } else if ip.is_unique_local() {
        Some("unique-local IPv6")
    } else if ip.is_unicast_link_local() {
        Some("link-local IPv6")
    } else {
        None
    }
}

fn check_ip_addr_safe(ip: IpAddr) -> Result<(), String> {
    let reason = match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    };
    if let Some(r) = reason {
        return Err(format!("IP {ip} falls within blocked range ({r})"));
    }
    Ok(())
}

fn is_safe_http_url_with_resolver<F>(url: &Url, resolve: F) -> Result<(), String>
where
    F: FnOnce(&str, u16) -> std::io::Result<Vec<IpAddr>>,
{
    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "disallowed URL scheme '{other}' (only http/https permitted)"
            ));
        }
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URLs with embedded credentials are not allowed".to_string());
    }
    let Some(host_raw) = url.host_str() else {
        return Err("URL is missing a host".to_string());
    };
    let host = host_raw
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        return Err("URL host is empty".to_string());
    }
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".home.arpa")
        || host == "metadata.google.internal"
    {
        return Err(format!("local/internal host '{host}' is blocked"));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return check_ip_addr_safe(ip);
    }

    let port = url.port_or_known_default().unwrap_or(80);
    let resolved_ips = resolve(&host, port).map_err(|err| {
        format!("DNS resolution failed for host '{host}' during SSRF check: {err}")
    })?;
    if resolved_ips.is_empty() {
        return Err(format!(
            "DNS resolution returned no addresses for host '{host}'"
        ));
    }
    for ip in resolved_ips {
        check_ip_addr_safe(ip)?;
    }
    Ok(())
}

/// Validates that a URL is safe to load in the hidden research WebView:
/// only `http`/`https`, no embedded credentials, and no loopback/private/local/metadata hosts
/// (including DNS resolution checks against rebinding).
pub fn is_safe_http_url(url: &Url) -> Result<(), String> {
    is_safe_http_url_with_resolver(url, |host, port| {
        (host, port)
            .to_socket_addrs()
            .map(|iter| iter.map(|addr| addr.ip()).collect())
    })
}

fn normalize_host_for_match(host: &str) -> String {
    let lower = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    lower.strip_prefix("www.").unwrap_or(&lower).to_string()
}

fn is_allowed_snapshot_host(expected: Option<&str>, delivered: Option<&str>, is_serp: bool) -> bool {
    match (expected, delivered) {
        (Some(exp), Some(got)) => {
            if is_serp {
                let exp_l = exp.trim_end_matches('.').to_ascii_lowercase();
                let got_l = got.trim_end_matches('.').to_ascii_lowercase();
                got_l == exp_l
                    || is_subdomain_of(&got_l, &exp_l)
                    || is_subdomain_of(&exp_l, &got_l)
                    || (host_search_family(&exp_l).is_some()
                        && host_search_family(&exp_l) == host_search_family(&got_l))
            } else {
                let exp_norm = normalize_host_for_match(exp);
                let got_norm = normalize_host_for_match(got);
                got_norm == exp_norm || is_subdomain_of(&got_norm, &exp_norm)
            }
        }
        (Some(_), None) => false,
        (None, _) => true,
    }
}

fn deliver_snapshot_with_validator<F>(
    pending: &StdMutex<HashMap<String, PendingSnapshot>>,
    request_id: &str,
    url: String,
    html: String,
    validate_url: F,
) where
    F: FnOnce(&Url) -> Result<(), String>,
{
    let req_id = request_id.trim();
    if url.trim().is_empty() || url.eq_ignore_ascii_case("about:blank") {
        tracing::debug!(request_id = req_id, "ignoring blank hidden WebView snapshot");
        return;
    }
    if req_id.is_empty() {
        tracing::warn!(
            url = %url,
            "ignoring hidden WebView snapshot with empty request_id"
        );
        return;
    }

    let delivered_url = match Url::parse(&url) {
        Ok(u) => u,
        Err(err) => {
            tracing::warn!(request_id = req_id, url = %url, error = %err, "ignoring snapshot with invalid URL");
            return;
        }
    };

    // Run URL safety & DNS resolution outside the pending mutex lock.
    let url_safety = validate_url(&delivered_url);

    let sender = pending
        .lock()
        .ok()
        .and_then(|mut map| {
            let entry = map.get(req_id)?;
            if let Err(reason) = &url_safety {
                tracing::warn!(
                    request_id = req_id,
                    url = %url,
                    reason = %reason,
                    "dropping hidden WebView snapshot from unsafe redirect target"
                );
                return if !entry.is_serp {
                    map.remove(req_id).map(|_| None)
                } else {
                    None
                };
            }

            let delivered_host = delivered_url.host_str().map(|h| h.to_ascii_lowercase());
            if !is_allowed_snapshot_host(
                entry.expected_host.as_deref(),
                delivered_host.as_deref(),
                entry.is_serp,
            ) {
                tracing::warn!(
                    request_id = req_id,
                    is_serp = entry.is_serp,
                    expected_host = ?entry.expected_host,
                    delivered_host = ?delivered_host,
                    "dropping hidden WebView snapshot with mismatched host"
                );
                return None;
            }

            if entry.is_serp {
                let delivered_query = extract_normalized_query_param(&delivered_url);
                if let (Some(exp_q), Some(got_q)) = (&entry.expected_query, &delivered_query)
                    && exp_q != got_q
                {
                    tracing::debug!(
                        request_id = req_id,
                        expected_query = %exp_q,
                        delivered_query = %got_q,
                        "dropping SERP snapshot with mismatched query"
                    );
                    return None;
                }
            }
            Some(map.remove(req_id))
        })
        .flatten();

    if let Some(pending_entry) = sender {
        tracing::debug!(
            request_id = req_id,
            url = %url,
            html_len = html.len(),
            "delivered hidden WebView snapshot"
        );
        let _ = pending_entry.tx.send(BrowserPageSnapshot { url, html });
    } else {
        tracing::debug!(
            request_id = req_id,
            url = %url,
            "ignoring late or unmatched hidden WebView snapshot"
        );
    }
}

fn build_capture_eval_script(request_id: &str, is_serp: bool) -> String {
    let req_json = serde_json::to_string(request_id).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        "(function(){{try{{if(typeof window.__EAA_RESEARCH_CAPTURE__==='function'){{window.__EAA_RESEARCH_CAPTURE__({req_json},{is_serp});}}else{{console.warn('[EAA Research Bridge] capture hook missing for',{req_json},window.location.href);}}}}catch(err){{console.warn('[EAA Research Bridge] capture eval error:',{req_json},err);}}}})();"
    )
}

struct PendingSnapshot {
    expected_host: Option<String>,
    expected_query: Option<String>,
    is_serp: bool,
    tx: oneshot::Sender<BrowserPageSnapshot>,
}

#[derive(Clone)]
struct ActiveRequestMeta {
    request_id: String,
    is_serp: bool,
    page_load_finished: Arc<AtomicBool>,
    capture_eval_sent: Arc<AtomicBool>,
}

/// Hidden-browser backend powered by EAA's built-in Tauri v2 hidden WebView
/// (`visible(false)`, `focused(false)`) with an isolated profile directory,
/// Chromium anti-throttling flags, strict `research-bridge` inlined plugin ACL,
/// UUID `request_id` correlation, and automatic fallback to [`HeadlessBrowserBackend`].
pub struct TauriHiddenBrowserBackend {
    app: AppHandle,
    profile_dir: PathBuf,
    serial_lock: Arc<Mutex<()>>,
    pending: Arc<StdMutex<HashMap<String, PendingSnapshot>>>,
    active_request: Arc<StdMutex<Option<ActiveRequestMeta>>>,
    idle_generation: Arc<AtomicU64>,
    fallback: Option<HeadlessBrowserBackend>,
}

impl TauriHiddenBrowserBackend {
    pub fn new(app: AppHandle, app_data_dir: PathBuf) -> Self {
        let profile_dir = app_data_dir
            .join("web_profiles")
            .join("research_hidden_browser");
        let fallback = HeadlessBrowserBackend::auto().ok();
        Self {
            app,
            profile_dir,
            serial_lock: Arc::new(Mutex::new(())),
            pending: Arc::new(StdMutex::new(HashMap::new())),
            active_request: Arc::new(StdMutex::new(None)),
            idle_generation: Arc::new(AtomicU64::new(0)),
            fallback,
        }
    }

    pub fn deliver_snapshot(&self, request_id: &str, url: String, html: String) {
        deliver_snapshot_with_validator(&self.pending, request_id, url, html, is_safe_http_url);
    }

    fn clear_request_state(&self, request_id: &str) {
        if let Ok(mut map) = self.pending.lock() {
            map.remove(request_id);
        }
        if let Ok(mut slot) = self.active_request.lock()
            && slot.as_ref().is_some_and(|m| m.request_id == request_id)
        {
            *slot = None;
        }
    }

    /// Releases per-request state, immediately parks the hidden WebView on `about:blank`
    /// to drop heavy page DOM/JS heap, and schedules destruction after `RESEARCH_IDLE_DESTROY_SECS`.
    fn release_after_fetch(&self, request_id: &str) {
        self.clear_request_state(request_id);
        if let Some(win) = self.app.get_webview_window(RESEARCH_HIDDEN_WINDOW_LABEL)
            && let Ok(blank) = Url::parse("about:blank")
        {
            let _ = win.navigate(blank);
        }
        let scheduled_gen = self.idle_generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        let app = self.app.clone();
        let active_req = Arc::clone(&self.active_request);
        let idle_gen = Arc::clone(&self.idle_generation);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(RESEARCH_IDLE_DESTROY_SECS)).await;
            let has_active = active_req.lock().ok().is_some_and(|slot| slot.is_some());
            if should_destroy_idle_webview(
                idle_gen.load(Ordering::Acquire),
                scheduled_gen,
                has_active,
            ) && let Some(win) = app.get_webview_window(RESEARCH_HIDDEN_WINDOW_LABEL)
            {
                tracing::debug!(
                    idle_secs = RESEARCH_IDLE_DESTROY_SECS,
                    "destroying idle hidden research WebView"
                );
                let _ = win.destroy();
            }
        });
    }

    async fn fetch_via_hidden_webview(
        &self,
        parsed_url: Url,
        timeout_secs: u64,
    ) -> research_agent::Result<BrowserPageSnapshot> {
        let total_timeout = Duration::from_secs(timeout_secs.clamp(5, MAX_WEBVIEW_FETCH_TIMEOUT_SECS));
        let deadline = tokio::time::Instant::now() + total_timeout;
        let is_serp = is_serp_url(&parsed_url);

        let _guard = tokio::time::timeout(total_timeout, self.serial_lock.lock())
            .await
            .map_err(|_| ResearchError::ProviderFailed {
                provider: "tauri_hidden_webview".to_string(),
                message: format!(
                    "timed out waiting for hidden WebView lock for `{parsed_url}` ({}s)",
                    total_timeout.as_secs()
                ),
            })?;

        let request_id = Uuid::new_v4().to_string();
        let expected_host = parsed_url.host_str().map(|h| h.to_ascii_lowercase());
        let expected_query = extract_normalized_query_param(&parsed_url);
        let page_load_finished = Arc::new(AtomicBool::new(false));
        let capture_eval_sent = Arc::new(AtomicBool::new(false));
        let (tx, mut rx) = oneshot::channel::<BrowserPageSnapshot>();

        if let Ok(mut map) = self.pending.lock() {
            map.insert(
                request_id.clone(),
                PendingSnapshot {
                    expected_host,
                    expected_query,
                    is_serp,
                    tx,
                },
            );
        }
        if let Ok(mut slot) = self.active_request.lock() {
            *slot = Some(ActiveRequestMeta {
                request_id: request_id.clone(),
                is_serp,
                page_load_finished: Arc::clone(&page_load_finished),
                capture_eval_sent: Arc::clone(&capture_eval_sent),
            });
        }
        // Cancel any pending idle destruction timer from a previous fetch.
        self.idle_generation.fetch_add(1, Ordering::AcqRel);

        let app = self.app.clone();
        let profile_dir = self.profile_dir.clone();
        let target_url = parsed_url.clone();
        let active_req_for_cb = Arc::clone(&self.active_request);

        let remaining_for_build = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining_for_build.is_zero() {
            self.clear_request_state(&request_id);
            return Err(ResearchError::Timeout {
                url: parsed_url.to_string(),
            });
        }
        let build_timeout = remaining_for_build.min(Duration::from_secs(BUILD_WEBVIEW_TIMEOUT_SECS));

        // Reuse existing hidden WebView via `navigate()` when available; otherwise build it
        // off the UI thread with a hard timeout so WebView2 stalls never hold `serial_lock`.
        let spawn_handle = tokio::task::spawn_blocking(move || -> Result<(), String> {
            if let Some(existing) = app.get_webview_window(RESEARCH_HIDDEN_WINDOW_LABEL) {
                match existing.navigate(target_url.clone()) {
                    Ok(()) => return Ok(()),
                    Err(err) => {
                        tracing::debug!(
                            error = %err,
                            "reusing hidden research WebView via navigate() failed; recreating"
                        );
                        let _ = existing.destroy();
                    }
                }
            }

            fs::create_dir_all(&profile_dir).map_err(|e| {
                format!(
                    "failed to create hidden research WebView profile `{}`: {e}",
                    profile_dir.display()
                )
            })?;

            let mut builder = WebviewWindowBuilder::new(
                &app,
                RESEARCH_HIDDEN_WINDOW_LABEL,
                WebviewUrl::External(target_url),
            )
            .title("EAA Research Browser")
            .inner_size(1280.0, 900.0)
            .visible(false)
            .focused(false)
            .skip_taskbar(true)
            .data_directory(profile_dir)
            .initialization_script(SNAPSHOT_INIT_SCRIPT)
            .on_navigation(|nav_url| {
                if nav_url.as_str().eq_ignore_ascii_case("about:blank") {
                    return true;
                }
                match is_safe_http_url(nav_url) {
                    Ok(()) => true,
                    Err(reason) => {
                        tracing::warn!(
                            url = %nav_url,
                            reason = %reason,
                            "blocked unsafe navigation inside hidden research WebView"
                        );
                        false
                    }
                }
            })
            .on_page_load(move |win, payload| {
                if payload.event() != PageLoadEvent::Finished {
                    return;
                }
                if payload.url().as_str().eq_ignore_ascii_case("about:blank") {
                    return;
                }
                let meta = active_req_for_cb
                    .lock()
                    .ok()
                    .and_then(|slot| slot.clone());
                let Some(meta) = meta else {
                    return;
                };
                meta.page_load_finished.store(true, Ordering::Release);
                meta.capture_eval_sent.store(true, Ordering::Release);
                let script = build_capture_eval_script(&meta.request_id, meta.is_serp);
                if let Err(err) = win.eval(&script) {
                    tracing::warn!(
                        request_id = %meta.request_id,
                        url = %payload.url(),
                        error = %err,
                        "failed to evaluate capture hook on hidden research WebView page load"
                    );
                }
            });

            #[cfg(target_os = "windows")]
            {
                builder = builder.additional_browser_args(DEFAULT_ANTI_THROTTLE_BROWSER_ARGS);
            }

            let _win = builder
                .build()
                .map_err(|e| format!("failed to build hidden research WebView: {e}"))?;

            Ok(())
        });

        let spawn_res = match tokio::time::timeout(build_timeout, spawn_handle).await {
            Ok(Ok(inner)) => inner,
            Ok(Err(e)) => {
                self.clear_request_state(&request_id);
                return Err(ResearchError::ProviderFailed {
                    provider: "tauri_hidden_webview".to_string(),
                    message: format!("hidden WebView join error: {e}"),
                });
            }
            Err(_) => {
                self.clear_request_state(&request_id);
                if let Some(stuck) = self.app.get_webview_window(RESEARCH_HIDDEN_WINDOW_LABEL) {
                    let _ = stuck.destroy();
                }
                return Err(ResearchError::ProviderFailed {
                    provider: "tauri_hidden_webview".to_string(),
                    message: format!(
                        "timed out creating/navigating hidden WebView for `{parsed_url}` ({}s)",
                        build_timeout.as_secs()
                    ),
                });
            }
        };

        if let Err(err) = spawn_res {
            self.clear_request_state(&request_id);
            return Err(ResearchError::ProviderFailed {
                provider: "tauri_hidden_webview".to_string(),
                message: err,
            });
        }

        // Wait for snapshot; if `PageLoadEvent::Finished` stalls (e.g. hanging ad/tracker pixel),
        // nudge the in-page capture hook after a short delay so hydration can still complete.
        let nudge_after = Duration::from_secs(CAPTURE_NUDGE_DELAY_SECS);
        let nudge_at = tokio::time::Instant::now() + nudge_after;
        let mut nudge_sent = false;

        let result = loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                let loaded = page_load_finished.load(Ordering::Acquire);
                let eval_sent = capture_eval_sent.load(Ordering::Acquire);
                if let Some(stuck) = self.app.get_webview_window(RESEARCH_HIDDEN_WINDOW_LABEL) {
                    let _ = stuck.destroy();
                }
                break Err(ResearchError::ProviderFailed {
                    provider: "tauri_hidden_webview".to_string(),
                    message: format!(
                        "snapshot timed out after {}s for `{parsed_url}` (request_id={request_id}, page_load_finished={loaded}, capture_eval_sent={eval_sent})",
                        total_timeout.as_secs()
                    ),
                });
            }

            let next_wake = if !nudge_sent && nudge_at < deadline {
                nudge_at
            } else {
                deadline
            };
            match tokio::time::timeout_at(next_wake, &mut rx).await {
                Ok(Ok(snapshot)) => break Ok(snapshot),
                Ok(Err(_)) => {
                    break Err(ResearchError::ProviderFailed {
                        provider: "tauri_hidden_webview".to_string(),
                        message: format!(
                            "hidden WebView snapshot channel closed (request_id={request_id})"
                        ),
                    });
                }
                Err(_) if !nudge_sent && tokio::time::Instant::now() < deadline => {
                    nudge_sent = true;
                    if !capture_eval_sent.load(Ordering::Acquire)
                        && let Some(win) = self.app.get_webview_window(RESEARCH_HIDDEN_WINDOW_LABEL)
                    {
                        capture_eval_sent.store(true, Ordering::Release);
                        let script = build_capture_eval_script(&request_id, is_serp);
                        if let Err(err) = win.eval(&script) {
                            tracing::warn!(
                                request_id = %request_id,
                                url = %parsed_url,
                                error = %err,
                                "fallback capture nudge eval failed on hidden research WebView"
                            );
                        }
                    }
                }
                Err(_) => {
                    // Loop iteration will hit `now >= deadline` and tear down cleanly.
                }
            }
        };

        self.release_after_fetch(&request_id);
        result
    }
}

#[async_trait]
impl HiddenBrowserBackend for TauriHiddenBrowserBackend {
    fn backend_name(&self) -> &'static str {
        "tauri_hidden_webview"
    }

    async fn fetch_rendered_html(
        &self,
        url: &str,
        timeout_secs: u64,
    ) -> research_agent::Result<BrowserPageSnapshot> {
        let parsed = Url::parse(url)
            .map_err(|e| ResearchError::InvalidUrl(format!("{url}: {e}")))?;

        if let Err(reason) = is_safe_http_url(&parsed) {
            return Err(ResearchError::SsrfBlocked {
                url: url.to_string(),
                reason,
            });
        }

        let target_url = normalize_search_url_language(&parsed);
        let target_str = target_url.to_string();

        let webview_err = match self.fetch_via_hidden_webview(target_url, timeout_secs).await {
            Ok(snap) if !snap.html.trim().is_empty() => return Ok(snap),
            Ok(_) => {
                let msg = format!("hidden WebView returned empty HTML for `{target_str}`");
                tracing::warn!("{msg}; falling back");
                msg
            }
            Err(err) => {
                let msg = err.to_string();
                tracing::warn!(
                    url = %target_str,
                    error = %msg,
                    "hidden WebView fetch failed; falling back to headless browser"
                );
                msg
            }
        };

        if let Some(ref fallback) = self.fallback {
            let fallback_timeout = timeout_secs.clamp(4, 10);
            match fallback.fetch_rendered_html(&target_str, fallback_timeout).await {
                Ok(snap) if !snap.html.trim().is_empty() => return Ok(snap),
                Ok(_) => {
                    return Err(ResearchError::ProviderFailed {
                        provider: "tauri_hidden_webview".to_string(),
                        message: format!(
                            "{webview_err}; fallback ({}) returned empty HTML",
                            fallback.backend_name()
                        ),
                    });
                }
                Err(fallback_err) => {
                    return Err(ResearchError::ProviderFailed {
                        provider: "tauri_hidden_webview".to_string(),
                        message: format!(
                            "{webview_err}; fallback ({}) failed: {fallback_err}",
                            fallback.backend_name()
                        ),
                    });
                }
            }
        }

        Err(ResearchError::ProviderFailed {
            provider: "tauri_hidden_webview".to_string(),
            message: format!("{webview_err}; no headless fallback backend available"),
        })
    }
}

const SNAPSHOT_INIT_SCRIPT: &str = r#"
(function () {
  "use strict";
  const CMD_RESEARCH_SNAPSHOT = "plugin:research-bridge|on_research_browser_snapshot";
  const MAX_HTML_CHARS = 1500000;
  let completedReqId = null;
  let activeReqId = null;
  let activeIsSerp = false;
  let attemptsForReq = 0;
  let observer = null;
  let pollTimer = null;
  let quietTimer = null;
  let serpCapTimer = null;
  let maxTimer = null;

  function clearTimers() {
    if (observer) {
      try { observer.disconnect(); } catch (err) {
        console.warn("[EAA Research Bridge] observer.disconnect failed:", err);
      }
      observer = null;
    }
    if (pollTimer) { clearInterval(pollTimer); pollTimer = null; }
    if (quietTimer) { clearTimeout(quietTimer); quietTimer = null; }
    if (serpCapTimer) { clearTimeout(serpCapTimer); serpCapTimer = null; }
    if (maxTimer) { clearTimeout(maxTimer); maxTimer = null; }
  }

  function invokeSnapshot(reqId) {
    if (!reqId || completedReqId === reqId) return;
    const href = String(window.location.href || "");
    if (!href || href === "about:blank") {
      console.warn("[EAA Research Bridge] skipping blank href for request", reqId);
      return;
    }
    clearTimers();
    attemptsForReq += 1;

    let html = "";
    try {
      if (document.documentElement) {
        const cloned = document.documentElement.cloneNode(true);
        if (cloned && typeof cloned.querySelectorAll === "function") {
          const dropNodes = cloned.querySelectorAll("script, style, noscript, template");
          for (let i = 0; i < dropNodes.length; i++) {
            const node = dropNodes[i];
            if (node && node.parentNode) node.parentNode.removeChild(node);
          }
        }
        html = cloned && cloned.outerHTML ? cloned.outerHTML : document.documentElement.outerHTML;
      }
      if (html.length > MAX_HTML_CHARS) {
        console.warn("[EAA Research Bridge] truncating oversized HTML snapshot:", html.length);
        html = html.slice(0, MAX_HTML_CHARS);
      }
    } catch (err) {
      console.warn("[EAA Research Bridge] failed to read document HTML:", err);
    }

    const payload = { requestId: String(reqId), url: href, html: html };
    try {
      let inv = null;
      if (window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === "function") {
        inv = window.__TAURI__.core.invoke;
      } else if (window.__TAURI_INTERNALS__ && typeof window.__TAURI_INTERNALS__.invoke === "function") {
        inv = window.__TAURI_INTERNALS__.invoke;
      }
      if (!inv) {
        console.warn("[EAA Research Bridge] Tauri invoke API unavailable for", href, "requestId=", reqId);
        return;
      }
      completedReqId = reqId;
      const promise = inv(CMD_RESEARCH_SNAPSHOT, payload);
      if (promise && typeof promise.catch === "function") {
        promise.catch(function (err) {
          console.warn("[EAA Research Bridge] snapshot invoke rejected:", CMD_RESEARCH_SNAPSHOT, reqId, href, err);
          if (attemptsForReq < 2 && completedReqId === reqId) {
            completedReqId = null;
          }
        });
      }
    } catch (err) {
      console.warn("[EAA Research Bridge] snapshot invoke threw:", CMD_RESEARCH_SNAPSHOT, reqId, href, err);
      if (attemptsForReq < 2 && completedReqId === reqId) {
        completedReqId = null;
      }
    }
  }

  function hasSerpResultsOrGate() {
    try {
      return Boolean(
        document.querySelector(
          "a.result-link, a.result__a, article[data-testid='result'], li.b_algo, " +
          "div.g h3, div.MjjYud h3, div.tF2Cxc h3, h3.LC20lb, a[jsname='UWckNb'], " +
          ".anomaly-modal, #captcha-form, #cf-turnstile, .cf-turnstile, " +
          "iframe[src*='challenges.cloudflare.com'], iframe[src*='recaptcha'], " +
          "form[action*='consent.google']"
        )
      );
    } catch (err) {
      console.warn("[EAA Research Bridge] SERP selector check failed:", err);
      return false;
    }
  }

  function hasSubstantialBodyText() {
    try {
      const text = document.body && document.body.innerText ? document.body.innerText.trim() : "";
      return text.length >= 200;
    } catch (err) {
      console.warn("[EAA Research Bridge] body text check failed:", err);
      return false;
    }
  }

  function scheduleCapture(reqId, isSerp) {
    if (!reqId) return;
    if (completedReqId === reqId) return;
    if (activeReqId === reqId && (maxTimer || quietTimer || serpCapTimer || observer)) {
      // Capture already armed for this requestId.
      return;
    }
    if (activeReqId !== reqId) {
      clearTimers();
      activeReqId = reqId;
      activeIsSerp = Boolean(isSerp);
      attemptsForReq = 0;
    }

    const maxWaitMs = activeIsSerp ? 4500 : 2500;
    const armSettle = function () {
      if (completedReqId === reqId) return;
      if (activeIsSerp) {
        if (hasSerpResultsOrGate()) {
          if (!serpCapTimer) {
            serpCapTimer = setTimeout(function () { invokeSnapshot(reqId); }, 450);
          }
          if (quietTimer) clearTimeout(quietTimer);
          quietTimer = setTimeout(function () { invokeSnapshot(reqId); }, 180);
        }
      } else if (document.readyState === "complete" && hasSubstantialBodyText()) {
        if (quietTimer) clearTimeout(quietTimer);
        quietTimer = setTimeout(function () { invokeSnapshot(reqId); }, 250);
      }
    };

    maxTimer = setTimeout(function () {
      invokeSnapshot(reqId);
    }, maxWaitMs);

    try {
      const root = document.body || document.documentElement;
      if (root && typeof MutationObserver === "function") {
        observer = new MutationObserver(armSettle);
        observer.observe(root, { childList: true, subtree: true });
      }
    } catch (err) {
      console.warn("[EAA Research Bridge] MutationObserver setup failed:", err);
    }

    pollTimer = setInterval(armSettle, 150);
    armSettle();
  }

  window.__EAA_RESEARCH_CAPTURE__ = function (requestId, isSerp) {
    scheduleCapture(String(requestId || ""), Boolean(isSerp));
  };
})();
"#;

#[tauri::command]
pub fn on_research_browser_snapshot(
    request_id: String,
    url: String,
    html: String,
    backend: State<'_, SharedHiddenBrowserBackend>,
) {
    backend.deliver_snapshot(&request_id, url, html);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn research_browser_capability_grants_only_research_bridge_plugin() {
        let cap_raw = include_str!("../capabilities/research-browser.json");
        let cap: serde_json::Value =
            serde_json::from_str(cap_raw).expect("research-browser.json must be valid JSON");
        assert_eq!(
            cap["windows"].as_array().unwrap(),
            &vec![serde_json::json!(RESEARCH_HIDDEN_WINDOW_LABEL)]
        );
        let perms: Vec<&str> = cap["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(perms, vec!["research-bridge:default"]);
        assert!(SNAPSHOT_INIT_SCRIPT.contains(RESEARCH_SNAPSHOT_PLUGIN_CMD));
        assert!(!SNAPSHOT_INIT_SCRIPT.contains("catch (_err) {}"));
        assert!(SNAPSHOT_INIT_SCRIPT.contains("console.warn"));
        assert!(SNAPSHOT_INIT_SCRIPT.contains("window.__EAA_RESEARCH_CAPTURE__"));
        assert!(DEFAULT_ANTI_THROTTLE_BROWSER_ARGS.contains("CalculateNativeWinOcclusion"));
    }

    #[test]
    fn normalize_search_url_language_handles_vietnamese_and_non_ascii_queries() {
        let google_vi = Url::parse(
            "https://www.google.com/search?q=gi%C3%A1+v%C3%A0ng+SJC+h%C3%B4m+nay&hl=en&num=10",
        )
        .unwrap();
        let norm_vi = normalize_search_url_language(&google_vi);
        let vi_pairs: HashMap<String, String> = norm_vi
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(vi_pairs.get("hl").map(String::as_str), Some("vi"));
        assert_eq!(vi_pairs.get("gl").map(String::as_str), Some("VN"));
        assert_eq!(vi_pairs.get("num").map(String::as_str), Some("10"));

        let google_ja = Url::parse("https://www.google.com/search?q=%E6%97%A5%E6%9C%AC%E3%81%AE%E9%87%91%E4%BE%A1%E6%A0%BC&hl=en").unwrap();
        let norm_ja = normalize_search_url_language(&google_ja);
        assert!(!norm_ja.query_pairs().any(|(k, _)| k == "hl"));

        let google_en = Url::parse("https://www.google.com/search?q=federal+reserve+rate&hl=en").unwrap();
        assert_eq!(normalize_search_url_language(&google_en), google_en);

        let bing_vi = Url::parse("https://www.bing.com/search?q=l%C3%A3i+su%E1%BA%A5t+ng%C3%A2n+h%C3%A0ng").unwrap();
        let norm_bing = normalize_search_url_language(&bing_vi);
        assert!(norm_bing.query_pairs().any(|(k, v)| k == "setlang" && v == "vi"));
        assert!(norm_bing.query_pairs().any(|(k, v)| k == "cc" && v == "VN"));

        let ddg_vi = Url::parse("https://html.duckduckgo.com/html/?q=gi%C3%A1+d%E1%BA%A7u+h%C3%B4m+nay").unwrap();
        let norm_ddg = normalize_search_url_language(&ddg_vi);
        assert!(norm_ddg.query_pairs().any(|(k, v)| k == "kl" && v == "vn-vi"));
    }

    #[test]
    fn is_safe_http_url_blocks_non_http_and_private_targets() {
        let public_resolver = |_host: &str, _port: u16| -> std::io::Result<Vec<IpAddr>> {
            Ok(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))])
        };
        assert!(is_safe_http_url_with_resolver(&Url::parse("https://www.google.com/search?q=rust").unwrap(), public_resolver).is_ok());
        assert!(is_safe_http_url_with_resolver(&Url::parse("http://example.com/page").unwrap(), public_resolver).is_ok());
        assert!(is_safe_http_url(&Url::parse("file:///etc/passwd").unwrap()).is_err());
        assert!(is_safe_http_url(&Url::parse("javascript:alert(1)").unwrap()).is_err());
        assert!(is_safe_http_url(&Url::parse("https://user:pass@example.com").unwrap()).is_err());
        assert!(is_safe_http_url(&Url::parse("http://localhost:8080/").unwrap()).is_err());
        assert!(is_safe_http_url(&Url::parse("http://127.0.0.1/").unwrap()).is_err());
        assert!(is_safe_http_url(&Url::parse("http://169.254.169.254/latest/meta-data/").unwrap()).is_err());
        assert!(is_safe_http_url(&Url::parse("http://10.0.0.5/").unwrap()).is_err());
        assert!(is_safe_http_url(&Url::parse("http://100.64.0.1/").unwrap()).is_err());
        assert!(is_safe_http_url(&Url::parse("http://224.0.0.1/").unwrap()).is_err());
        assert!(is_safe_http_url(&Url::parse("http://0.0.0.0/").unwrap()).is_err());
        assert!(is_safe_http_url(&Url::parse("http://[::1]/").unwrap()).is_err());
        assert!(is_safe_http_url(&Url::parse("http://[::ffff:127.0.0.1]/").unwrap()).is_err());
        assert!(is_safe_http_url(&Url::parse("http://[::ffff:10.0.0.1]/").unwrap()).is_err());
        assert!(is_safe_http_url(&Url::parse("http://[fe80::1]/").unwrap()).is_err());
        assert!(is_safe_http_url(&Url::parse("http://[fc00::1]/").unwrap()).is_err());
    }

    #[test]
    fn is_safe_http_url_blocks_dns_rebinding_and_resolution_failures() {
        let rebind_cases: Vec<(&str, Vec<IpAddr>)> = vec![
            ("loopback", vec![IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))]),
            ("private_10", vec![IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9))]),
            ("private_192", vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10))]),
            ("link_local", vec![IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))]),
            ("cgnat", vec![IpAddr::V4(Ipv4Addr::new(100, 64, 0, 5))]),
            ("multicast", vec![IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1))]),
            ("unspecified", vec![IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0))]),
            ("v6_loopback", vec![IpAddr::V6(Ipv6Addr::LOCALHOST)]),
            (
                "v4_mapped_v6_loopback",
                vec![IpAddr::V6("::ffff:127.0.0.1".parse().unwrap())],
            ),
            (
                "mixed_public_and_private",
                vec![
                    IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
                    IpAddr::V4(Ipv4Addr::new(10, 1, 2, 3)),
                ],
            ),
        ];

        let target = Url::parse("https://rebind.example.org/data").unwrap();
        for (label, ips) in rebind_cases {
            let res = is_safe_http_url_with_resolver(&target, |_h, _p| Ok(ips.clone()));
            assert!(res.is_err(), "expected DNS rebind case '{label}' to be blocked");
        }

        let empty_res = is_safe_http_url_with_resolver(&target, |_h, _p| Ok(vec![]));
        assert!(empty_res.is_err(), "empty DNS answer must fail closed");

        let err_res = is_safe_http_url_with_resolver(&target, |_h, _p| {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "NXDOMAIN",
            ))
        });
        assert!(err_res.is_err(), "DNS resolution error must fail closed");
    }

    #[test]
    fn deliver_snapshot_enforces_request_id_and_safe_non_serp_redirect_allowlist() {
        let public_ok = |u: &Url| {
            is_safe_http_url_with_resolver(u, |_h, _p| {
                Ok(vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))])
            })
        };

        // 1. Mismatched request_id is ignored and real entry remains pending.
        let pending = StdMutex::new(HashMap::new());
        let (tx, mut rx) = oneshot::channel();
        pending.lock().unwrap().insert(
            "req-1".to_string(),
            PendingSnapshot {
                expected_host: Some("example.com".to_string()),
                expected_query: None,
                is_serp: false,
                tx,
            },
        );
        deliver_snapshot_with_validator(
            &pending,
            "req-wrong",
            "https://example.com/page".to_string(),
            "<html>spoof</html>".to_string(),
            public_ok,
        );
        assert!(rx.try_recv().is_err());
        assert!(pending.lock().unwrap().contains_key("req-1"));

        // 2. Non-SERP cross-host redirect is rejected.
        deliver_snapshot_with_validator(
            &pending,
            "req-1",
            "https://evil.example.net/steal".to_string(),
            "<html>evil</html>".to_string(),
            public_ok,
        );
        assert!(rx.try_recv().is_err());
        assert!(pending.lock().unwrap().contains_key("req-1"));

        // 3. Legitimate subdomain/www redirect for the same host is delivered.
        deliver_snapshot_with_validator(
            &pending,
            "req-1",
            "https://www.example.com/page".to_string(),
            "<html>ok</html>".to_string(),
            public_ok,
        );
        let snap = rx.try_recv().expect("expected valid snapshot");
        assert_eq!(snap.html, "<html>ok</html>");
        assert!(pending.lock().unwrap().is_empty());

        // 4. Non-SERP unsafe redirect (e.g. loopback / metadata) is rejected and dropped.
        let (tx2, mut rx2) = oneshot::channel();
        pending.lock().unwrap().insert(
            "req-2".to_string(),
            PendingSnapshot {
                expected_host: Some("example.com".to_string()),
                expected_query: None,
                is_serp: false,
                tx: tx2,
            },
        );
        deliver_snapshot_with_validator(
            &pending,
            "req-2",
            "http://127.0.0.1:8080/internal".to_string(),
            "<html>secret</html>".to_string(),
            public_ok,
        );
        assert!(rx2.try_recv().is_err());
        assert!(!pending.lock().unwrap().contains_key("req-2"));

        // 5. Empty request_id is rejected.
        let (tx3, mut rx3) = oneshot::channel();
        pending.lock().unwrap().insert(
            "req-3".to_string(),
            PendingSnapshot {
                expected_host: Some("example.com".to_string()),
                expected_query: None,
                is_serp: false,
                tx: tx3,
            },
        );
        deliver_snapshot_with_validator(
            &pending,
            "   ",
            "https://example.com/page".to_string(),
            "<html>ok</html>".to_string(),
            public_ok,
        );
        assert!(rx3.try_recv().is_err());
        assert!(pending.lock().unwrap().contains_key("req-3"));
    }

    #[test]
    fn idle_webview_teardown_and_snapshot_script_bounds() {
        assert!(should_destroy_idle_webview(5, 5, false));
        assert!(!should_destroy_idle_webview(6, 5, false));
        assert!(!should_destroy_idle_webview(5, 5, true));
        assert!(SNAPSHOT_INIT_SCRIPT.contains("const MAX_HTML_CHARS = 1500000;"));
        assert!(SNAPSHOT_INIT_SCRIPT.contains("script, style, noscript, template"));
    }
}
