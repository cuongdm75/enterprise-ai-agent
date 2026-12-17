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
            ALLOWED_WEBVIEW_IPC_HOSTS.iter().any(|allowed| lower == *allowed)
        })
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
            fallback,
        }
    }

    pub fn deliver_snapshot(&self, request_id: &str, url: String, html: String) {
        let sender = self
            .pending
            .lock()
            .ok()
            .and_then(|mut map| map.remove(request_id));
        if let Some(tx) = sender {
            let _ = tx.send(BrowserPageSnapshot { url, html });
        }
    }

    async fn fetch_via_hidden_webview(
        &self,
        parsed_url: Url,
        timeout_secs: u64,
    ) -> research_agent::Result<BrowserPageSnapshot> {
        let _guard = self.serial_lock.lock().await;
        let request_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel::<BrowserPageSnapshot>();
        if let Ok(mut map) = self.pending.lock() {
            map.insert(request_id.clone(), tx);
        }

        let app = self.app.clone();
        let profile_dir = self.profile_dir.clone();
        let req_id_for_js = request_id.clone();
        let target_url = parsed_url.clone();

        // Build/re-create the hidden WebView off the UI thread to avoid COM STA deadlocks on Windows.
        let spawn_res = tokio::task::spawn_blocking(move || -> Result<(), String> {
            fs::create_dir_all(&profile_dir).map_err(|e| {
                format!(
                    "failed to create hidden research WebView profile `{}`: {e}",
                    profile_dir.display()
                )
            })?;

            if let Some(existing) = app.get_webview_window(RESEARCH_HIDDEN_WINDOW_LABEL) {
                let _ = existing.destroy();
            }

            let init_script = build_snapshot_init_script(&req_id_for_js);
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
            .initialization_script(&init_script)
            .build()
            .map_err(|e| format!("failed to build hidden research WebView: {e}"))?;

            Ok(())
        })
        .await
        .map_err(|e| ResearchError::ProviderFailed {
            provider: "tauri_hidden_webview".to_string(),
            message: format!("hidden WebView join error: {e}"),
        })?;

        if let Err(err) = spawn_res {
            if let Ok(mut map) = self.pending.lock() {
                map.remove(&request_id);
            }
            return Err(ResearchError::ProviderFailed {
                provider: "tauri_hidden_webview".to_string(),
                message: err,
            });
        }

        let wait_timeout = Duration::from_secs(timeout_secs.clamp(5, 25));
        let result = match tokio::time::timeout(wait_timeout, rx).await {
            Ok(Ok(snapshot)) => Ok(snapshot),
            Ok(Err(_)) => Err(ResearchError::ProviderFailed {
                provider: "tauri_hidden_webview".to_string(),
                message: "hidden WebView snapshot channel closed".to_string(),
            }),
            Err(_) => Err(ResearchError::Timeout {
                url: parsed_url.to_string(),
            }),
        };

        if let Ok(mut map) = self.pending.lock() {
            map.remove(&request_id);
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
            return fallback.fetch_rendered_html(url, timeout_secs).await;
        }

        Err(ResearchError::ProviderFailed {
            provider: "tauri_hidden_webview".to_string(),
            message: format!("unable to fetch `{url}` via hidden browser"),
        })
    }
}

fn build_snapshot_init_script(request_id: &str) -> String {
    let req_json = serde_json::to_string(request_id).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"
(function () {{
  "use strict";
  const REQ_ID = {req_json};
  let sent = false;

  function invokeSnapshot() {{
    if (sent) return;
    sent = true;
    try {{
      const html = document.documentElement ? document.documentElement.outerHTML : "";
      const payload = {{ requestId: REQ_ID, url: window.location.href || "", html: html }};
      if (window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === "function") {{
        window.__TAURI__.core.invoke("on_research_browser_snapshot", payload);
      }} else if (window.__TAURI_INTERNALS__ && typeof window.__TAURI_INTERNALS__.invoke === "function") {{
        window.__TAURI_INTERNALS__.invoke("on_research_browser_snapshot", payload);
      }}
    }} catch (_err) {{}}
  }}

  function schedule() {{
    setTimeout(invokeSnapshot, 700);
  }}

  if (document.readyState === "complete" || document.readyState === "interactive") {{
    schedule();
  }} else {{
    window.addEventListener("DOMContentLoaded", schedule, {{ once: true }});
    window.addEventListener("load", invokeSnapshot, {{ once: true }});
  }}
}})();
"#
    )
}

#[tauri::command]
pub fn on_research_browser_snapshot(
    request_id: String,
    url: String,
    html: String,
    backend: State<'_, SharedHiddenBrowserBackend>,
) {
    backend.deliver_snapshot(&request_id, url, html);
}
