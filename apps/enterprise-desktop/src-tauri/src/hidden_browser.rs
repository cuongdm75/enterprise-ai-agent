use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use research_agent::{
    BrowserPageSnapshot, HeadlessBrowserBackend, HiddenBrowserBackend, ResearchError,
};
use tauri::{AppHandle, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tokio::sync::{Mutex, oneshot};
use url::Url;
use uuid::Uuid;

pub const RESEARCH_HIDDEN_WINDOW_LABEL: &str = "research-hidden-browser";
pub type SharedHiddenBrowserBackend = Arc<TauriHiddenBrowserBackend>;

const ALLOWED_WEBVIEW_IPC_HOSTS: &[&str] = &[
    "html.duckduckgo.com",
    "duckduckgo.com",
    "lite.duckduckgo.com",
    "www.bing.com",
    "bing.com",
    "www.google.com",
    "google.com",
];

fn is_webview_ipc_host(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str().is_some_and(|h| {
            let lower = h.to_ascii_lowercase();
            ALLOWED_WEBVIEW_IPC_HOSTS
                .iter()
                .any(|allowed| lower == *allowed)
                || host_search_family(&lower).is_some()
        })
}

fn host_search_family(host: &str) -> Option<&'static str> {
    let lower = host.to_ascii_lowercase();
    if lower == "duckduckgo.com" || lower.ends_with(".duckduckgo.com") {
        Some("duckduckgo")
    } else if lower == "bing.com" || lower.ends_with(".bing.com") {
        Some("bing")
    } else if lower == "google.com"
        || lower.ends_with(".google.com")
        || lower == "google.com.vn"
        || lower.ends_with(".google.com.vn")
    {
        Some("google")
    } else {
        None
    }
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

const BUILD_WEBVIEW_TIMEOUT_SECS: u64 = 6;
const MAX_WEBVIEW_FETCH_TIMEOUT_SECS: u64 = 12;

struct PendingSnapshot {
    request_id: String,
    expected_host: Option<String>,
    expected_query: Option<String>,
    tx: oneshot::Sender<BrowserPageSnapshot>,
}

/// Hidden-browser backend powered by EAA's built-in Tauri v2 hidden WebView
/// (`visible(false)`, `focused(false)`) with an isolated profile directory and
/// automatic fallback to [`HeadlessBrowserBackend`] for origins outside the
/// scoped WebView IPC capability.
pub struct TauriHiddenBrowserBackend {
    app: AppHandle,
    profile_dir: PathBuf,
    serial_lock: Arc<Mutex<()>>,
    pending: Arc<StdMutex<HashMap<String, oneshot::Sender<BrowserPageSnapshot>>>>,
    active_snapshot: Arc<StdMutex<Option<PendingSnapshot>>>,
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
            active_snapshot: Arc::new(StdMutex::new(None)),
            fallback,
        }
    }

    pub fn deliver_snapshot(&self, request_id: &str, url: String, html: String) {
        if url.trim().is_empty() || url.eq_ignore_ascii_case("about:blank") {
            return;
        }
        if !request_id.is_empty() {
            let sender = self
                .pending
                .lock()
                .ok()
                .and_then(|mut map| map.remove(request_id));
            if let Some(tx) = sender {
                let _ = tx.send(BrowserPageSnapshot { url, html });
                return;
            }
        }

        let delivered_url = Url::parse(&url).ok();
        let delivered_host = delivered_url
            .as_ref()
            .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()));
        let delivered_query = delivered_url
            .as_ref()
            .and_then(extract_normalized_query_param);
        let active_tx = self.active_snapshot.lock().ok().and_then(|mut slot| {
            let matches = slot.as_ref().is_some_and(|pending| {
                if !request_id.is_empty() && pending.request_id != request_id {
                    return false;
                }
                let host_ok = match (&pending.expected_host, &delivered_host) {
                    (Some(exp), Some(got)) => {
                        got == exp
                            || is_subdomain_of(got, exp)
                            || is_subdomain_of(exp, got)
                            || (host_search_family(exp).is_some()
                                && host_search_family(exp) == host_search_family(got))
                    }
                    _ => true,
                };
                if !host_ok {
                    return false;
                }
                if let (Some(exp_q), Some(got_q)) = (&pending.expected_query, &delivered_query)
                    && exp_q != got_q
                {
                    return false;
                }
                true
            });
            if matches {
                slot.take().map(|p| p.tx)
            } else {
                None
            }
        });
        if let Some(tx) = active_tx {
            let _ = tx.send(BrowserPageSnapshot { url, html });
        }
    }

    async fn fetch_via_hidden_webview(
        &self,
        parsed_url: Url,
        timeout_secs: u64,
    ) -> research_agent::Result<BrowserPageSnapshot> {
        let total_timeout = Duration::from_secs(timeout_secs.clamp(5, MAX_WEBVIEW_FETCH_TIMEOUT_SECS));
        let deadline = tokio::time::Instant::now() + total_timeout;

        let _guard = tokio::time::timeout(total_timeout, self.serial_lock.lock())
            .await
            .map_err(|_| ResearchError::Timeout {
                url: parsed_url.to_string(),
            })?;

        let request_id = Uuid::new_v4().to_string();
        let expected_host = parsed_url.host_str().map(|h| h.to_ascii_lowercase());
        let expected_query = extract_normalized_query_param(&parsed_url);
        let (tx, rx) = oneshot::channel::<BrowserPageSnapshot>();
        if let Ok(mut slot) = self.active_snapshot.lock() {
            *slot = Some(PendingSnapshot {
                request_id: request_id.clone(),
                expected_host,
                expected_query,
                tx,
            });
        }

        let app = self.app.clone();
        let profile_dir = self.profile_dir.clone();
        let target_url = parsed_url.clone();

        let remaining_for_build = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining_for_build.is_zero() {
            if let Ok(mut slot) = self.active_snapshot.lock() {
                *slot = None;
            }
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

            let _win = WebviewWindowBuilder::new(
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
            .build()
            .map_err(|e| format!("failed to build hidden research WebView: {e}"))?;

            Ok(())
        });

        let spawn_res = match tokio::time::timeout(build_timeout, spawn_handle).await {
            Ok(Ok(inner)) => inner,
            Ok(Err(e)) => {
                if let Ok(mut slot) = self.active_snapshot.lock() {
                    *slot = None;
                }
                return Err(ResearchError::ProviderFailed {
                    provider: "tauri_hidden_webview".to_string(),
                    message: format!("hidden WebView join error: {e}"),
                });
            }
            Err(_) => {
                if let Ok(mut slot) = self.active_snapshot.lock() {
                    *slot = None;
                }
                if let Some(stuck) = self.app.get_webview_window(RESEARCH_HIDDEN_WINDOW_LABEL) {
                    let _ = stuck.destroy();
                }
                return Err(ResearchError::Timeout {
                    url: parsed_url.to_string(),
                });
            }
        };

        if let Err(err) = spawn_res {
            if let Ok(mut slot) = self.active_snapshot.lock() {
                *slot = None;
            }
            return Err(ResearchError::ProviderFailed {
                provider: "tauri_hidden_webview".to_string(),
                message: err,
            });
        }

        let wait_timeout = deadline.saturating_duration_since(tokio::time::Instant::now());
        let result = match tokio::time::timeout(wait_timeout, rx).await {
            Ok(Ok(snapshot)) => Ok(snapshot),
            Ok(Err(_)) => Err(ResearchError::ProviderFailed {
                provider: "tauri_hidden_webview".to_string(),
                message: "hidden WebView snapshot channel closed".to_string(),
            }),
            Err(_) => {
                // Tear down a timed-out WebView so a stuck navigation doesn't poison reuse.
                if let Some(stuck) = self.app.get_webview_window(RESEARCH_HIDDEN_WINDOW_LABEL) {
                    let _ = stuck.destroy();
                }
                Err(ResearchError::Timeout {
                    url: parsed_url.to_string(),
                })
            }
        };

        if let Ok(mut slot) = self.active_snapshot.lock()
            && slot.as_ref().is_some_and(|p| p.request_id == request_id)
        {
            *slot = None;
        }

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

        if is_webview_ipc_host(&parsed) {
            match self.fetch_via_hidden_webview(parsed, timeout_secs).await {
                Ok(snap) if !snap.html.trim().is_empty() => return Ok(snap),
                Ok(_) => {
                    tracing::warn!(url, "hidden WebView returned empty HTML; falling back");
                }
                Err(err) => {
                    tracing::warn!(
                        url,
                        error = %err,
                        "hidden WebView fetch failed; falling back to headless browser"
                    );
                }
            }
        }

        if let Some(ref fallback) = self.fallback {
            let fallback_timeout = timeout_secs.clamp(4, 10);
            return fallback.fetch_rendered_html(url, fallback_timeout).await;
        }

        Err(ResearchError::ProviderFailed {
            provider: "tauri_hidden_webview".to_string(),
            message: format!("unable to fetch `{url}` via hidden browser"),
        })
    }
}

const SNAPSHOT_INIT_SCRIPT: &str = r#"
(function () {
  "use strict";
  let sent = false;
  let observer = null;
  let quietTimer = null;
  let serpCapTimer = null;
  let serpDetected = false;

  function invokeSnapshot() {
    if (sent) return;
    const href = String(window.location.href || "");
    if (!href || href === "about:blank") return;
    sent = true;
    if (observer) {
      try { observer.disconnect(); } catch (_) {}
      observer = null;
    }
    if (quietTimer) {
      clearTimeout(quietTimer);
      quietTimer = null;
    }
    if (serpCapTimer) {
      clearTimeout(serpCapTimer);
      serpCapTimer = null;
    }
    try {
      const html = document.documentElement ? document.documentElement.outerHTML : "";
      const payload = { requestId: "", url: href, html: html };
      if (window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === "function") {
        window.__TAURI__.core.invoke("on_research_browser_snapshot", payload);
      } else if (window.__TAURI_INTERNALS__ && typeof window.__TAURI_INTERNALS__.invoke === "function") {
        window.__TAURI_INTERNALS__.invoke("on_research_browser_snapshot", payload);
      }
    } catch (_err) {}
  }

  function hasSerpResults() {
    if (serpDetected) return true;
    try {
      if (
        document.querySelector(
          "a.result-link, a.result__a, article[data-testid='result'], li.b_algo, div.g h3, div.MjjYud h3, .anomaly-modal, #captcha-form"
        )
      ) {
        serpDetected = true;
        return true;
      }
      return false;
    } catch (_) {
      return false;
    }
  }

  function waitForDomStability() {
    if (sent) return;
    if (document.readyState === "complete" && hasSerpResults()) {
      queueMicrotask(invokeSnapshot);
      return;
    }
    const maxTimer = setTimeout(invokeSnapshot, 1200);
    const armQuietTimer = () => {
      if (quietTimer) clearTimeout(quietTimer);
      const hasSerp = hasSerpResults();
      if (hasSerp && !serpCapTimer) {
        // Once SERP results exist, bound remaining settle time even if ads/trackers keep mutating DOM.
        serpCapTimer = setTimeout(() => {
          clearTimeout(maxTimer);
          invokeSnapshot();
        }, 180);
      }
      const delay = hasSerp ? 90 : 450;
      quietTimer = setTimeout(() => {
        clearTimeout(maxTimer);
        invokeSnapshot();
      }, delay);
    };
    try {
      const root = document.body || document.documentElement;
      if (root && typeof MutationObserver === "function") {
        observer = new MutationObserver(armQuietTimer);
        observer.observe(root, { childList: true, subtree: true });
      }
    } catch (_) {}
    armQuietTimer();
  }

  if (document.readyState === "complete") {
    queueMicrotask(invokeSnapshot);
  } else if (document.readyState === "interactive") {
    waitForDomStability();
    window.addEventListener("load", invokeSnapshot, { once: true });
  } else {
    window.addEventListener("DOMContentLoaded", waitForDomStability, { once: true });
    window.addEventListener("load", invokeSnapshot, { once: true });
  }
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
