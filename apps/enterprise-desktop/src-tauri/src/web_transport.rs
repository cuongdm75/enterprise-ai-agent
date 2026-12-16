use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::Duration;

use agent_runtime::AgentRuntime;
use async_trait::async_trait;
use chrono::Utc;
use llm_gateway::web_transport::{
    WebAccountInfo, WebProviderKind, WebProviderStatus, WebSessionTransport, WebStreamEvent,
};
use llm_gateway::{GatewayError, GatewayResult};
use serde::{Deserialize, Serialize};
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::{Mutex, Notify, OwnedSemaphorePermit, Semaphore, mpsc};
use url::Url;

pub const DEFAULT_WEB_ADAPTERS_TOML: &str = include_str!("../assets/web_adapters.toml");
pub const WEB_BRIDGE_JS: &str = include_str!("../assets/web_bridge.js");

pub const WEB_PROVIDER_STATUS_CHANGED_EVENT: &str = "web-provider-status-changed";
pub const WEB_PROVIDER_ATTENTION_NEEDED_EVENT: &str = "web-provider-attention-needed";

pub type SharedWebTransport = Arc<TauriWebSessionTransport>;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WebAdaptersConfig {
    #[serde(default = "default_adapter_version")]
    pub version: u32,
    #[serde(default)]
    pub oauth: OAuthPopupConfig,
    #[serde(default)]
    pub providers: HashMap<String, WebProviderAdapterConfig>,
}

fn default_adapter_version() -> u32 {
    1
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct OAuthPopupConfig {
    #[serde(default)]
    pub allowed_popup_hosts: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WebProviderAdapterConfig {
    pub display_name: String,
    pub model_alias: String,
    pub login_url: String,
    pub chat_url: String,
    #[serde(default)]
    pub ready_url_prefixes: Vec<String>,
    #[serde(default)]
    pub login_url_patterns: Vec<String>,
    #[serde(default)]
    pub stream_endpoint_patterns: Vec<String>,
    pub stream_format: String,
    #[serde(default)]
    pub input_selectors: Vec<String>,
    #[serde(default)]
    pub send_button_selectors: Vec<String>,
    #[serde(default)]
    pub new_chat_selectors: Vec<String>,
    #[serde(default)]
    pub file_input_selectors: Vec<String>,
    #[serde(default)]
    pub captcha_selectors: Vec<String>,
    #[serde(default)]
    pub login_dom_selectors: Vec<String>,
    #[serde(default = "default_max_inline_chars")]
    pub max_inline_chars: usize,
}

fn default_max_inline_chars() -> usize {
    15_000
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct JsAdapterInjectionPayload<'a> {
    provider: &'a str,
    stream_format: &'a str,
    stream_endpoint_patterns: &'a [String],
    input_selectors: &'a [String],
    send_button_selectors: &'a [String],
    new_chat_selectors: &'a [String],
    file_input_selectors: &'a [String],
    captcha_selectors: &'a [String],
    login_dom_selectors: &'a [String],
    login_url_patterns: &'a [String],
    max_inline_chars: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WebAccountInfoDto {
    pub provider: String,
    pub status: String,
    pub display_name: Option<String>,
    pub last_verified_at: Option<i64>,
    pub model_alias: String,
}

impl From<WebAccountInfo> for WebAccountInfoDto {
    fn from(info: WebAccountInfo) -> Self {
        Self {
            provider: info.provider.as_str().to_string(),
            status: info.status.as_str().to_string(),
            display_name: info.display_name,
            last_verified_at: info.last_verified_at,
            model_alias: info.provider.model_alias().to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WebProviderAttentionEvent {
    pub provider: String,
    pub reason: String,
    pub message: String,
}

static BUNDLED_WEB_ADAPTERS: OnceLock<WebAdaptersConfig> = OnceLock::new();

fn bundled_web_adapters() -> &'static WebAdaptersConfig {
    BUNDLED_WEB_ADAPTERS.get_or_init(|| {
        toml::from_str::<WebAdaptersConfig>(DEFAULT_WEB_ADAPTERS_TOML)
            .expect("bundled assets/web_adapters.toml must be valid TOML")
    })
}

pub fn load_web_adapters(app_data_dir: &Path) -> WebAdaptersConfig {
    let custom_path = app_data_dir.join("web_adapters.toml");
    if custom_path.exists() {
        match fs::read_to_string(&custom_path) {
            Ok(raw) => match toml::from_str::<WebAdaptersConfig>(&raw) {
                Ok(parsed) => return parsed,
                Err(err) => {
                    tracing::warn!(
                        path = %custom_path.display(),
                        error = %err,
                        "failed to parse custom web_adapters.toml; falling back to bundled defaults"
                    );
                }
            },
            Err(err) => {
                tracing::warn!(
                    path = %custom_path.display(),
                    error = %err,
                    "failed to read custom web_adapters.toml; falling back to bundled defaults"
                );
            }
        }
    }
    bundled_web_adapters().clone()
}

pub fn window_label_for_provider(provider: WebProviderKind) -> &'static str {
    match provider {
        WebProviderKind::ChatGptWeb => "web-chatgpt",
        WebProviderKind::ClaudeWeb => "web-claude",
        WebProviderKind::GeminiWeb => "web-gemini",
    }
}

pub fn oauth_popup_label_for_provider(provider: WebProviderKind) -> &'static str {
    match provider {
        WebProviderKind::ChatGptWeb => "web-chatgpt-oauth",
        WebProviderKind::ClaudeWeb => "web-claude-oauth",
        WebProviderKind::GeminiWeb => "web-gemini-oauth",
    }
}

pub fn profile_dir_for_provider(app_data_dir: &Path, provider: WebProviderKind) -> PathBuf {
    app_data_dir
        .join("web_profiles")
        .join(provider.profile_dir_name())
}

fn build_initialization_script(
    provider: WebProviderKind,
    adapter: &WebProviderAdapterConfig,
) -> String {
    let payload = JsAdapterInjectionPayload {
        provider: provider.as_str(),
        stream_format: &adapter.stream_format,
        stream_endpoint_patterns: &adapter.stream_endpoint_patterns,
        input_selectors: &adapter.input_selectors,
        send_button_selectors: &adapter.send_button_selectors,
        new_chat_selectors: &adapter.new_chat_selectors,
        file_input_selectors: &adapter.file_input_selectors,
        captcha_selectors: &adapter.captcha_selectors,
        login_dom_selectors: &adapter.login_dom_selectors,
        login_url_patterns: &adapter.login_url_patterns,
        max_inline_chars: adapter.max_inline_chars,
    };
    let json = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
    format!("window.__EAA_WEB_ADAPTER__ = {json};\n{WEB_BRIDGE_JS}")
}

fn is_allowed_oauth_host(url: &Url, allowed_hosts: &[String]) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host_lower = host.to_ascii_lowercase();
    allowed_hosts.iter().any(|allowed| {
        let a = allowed.trim().to_ascii_lowercase();
        !a.is_empty() && (host_lower == a || host_lower.ends_with(&format!(".{a}")))
    })
}

fn url_matches_any_pattern(url_str: &str, patterns: &[String]) -> bool {
    let lower = url_str.to_ascii_lowercase();
    patterns
        .iter()
        .any(|p| !p.trim().is_empty() && lower.contains(&p.trim().to_ascii_lowercase()))
}

fn provider_index(provider: WebProviderKind) -> usize {
    match provider {
        WebProviderKind::ChatGptWeb => 0,
        WebProviderKind::ClaudeWeb => 1,
        WebProviderKind::GeminiWeb => 2,
    }
}

struct ProviderSync {
    ready: AtomicBool,
    notify: Notify,
    tab_sem: Arc<Semaphore>,
}

impl ProviderSync {
    fn new() -> Self {
        Self {
            ready: AtomicBool::new(false),
            notify: Notify::new(),
            tab_sem: Arc::new(Semaphore::new(1)),
        }
    }
}

struct StreamEntry {
    tx: mpsc::Sender<WebStreamEvent>,
    _permit: OwnedSemaphorePermit,
}

#[derive(Clone)]
pub struct TauriWebSessionTransport {
    app: AppHandle,
    runtime: Arc<AgentRuntime>,
    streams: Arc<Mutex<HashMap<String, StreamEntry>>>,
    active_requests_by_provider: Arc<Mutex<HashMap<WebProviderKind, String>>>,
    adapters_cache: Arc<OnceLock<WebAdaptersConfig>>,
    account_cache: Arc<[StdMutex<Option<WebAccountInfo>>; 3]>,
    provider_syncs: Arc<[Arc<ProviderSync>; 3]>,
}

impl TauriWebSessionTransport {
    pub fn new(app: AppHandle, runtime: Arc<AgentRuntime>) -> Self {
        let transport = Self {
            app,
            runtime,
            streams: Arc::new(Mutex::new(HashMap::new())),
            active_requests_by_provider: Arc::new(Mutex::new(HashMap::new())),
            adapters_cache: Arc::new(OnceLock::new()),
            account_cache: Arc::new([
                StdMutex::new(None),
                StdMutex::new(None),
                StdMutex::new(None),
            ]),
            provider_syncs: Arc::new([
                Arc::new(ProviderSync::new()),
                Arc::new(ProviderSync::new()),
                Arc::new(ProviderSync::new()),
            ]),
        };

        // Pre-warm hidden WebView windows in background for already-connected providers so the
        // first user turn avoids cold-starting WebView2 and SPA hydration.
        let prewarm = transport.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            prewarm.prewarm_connected_providers().await;
        });

        transport
    }

    async fn prewarm_connected_providers(&self) {
        for kind in WebProviderKind::ALL {
            if self.read_account_info(kind).status == WebProviderStatus::Connected
                && self
                    .app
                    .get_webview_window(window_label_for_provider(kind))
                    .is_none()
            {
                let transport_clone = self.clone();
                if let Err(err) = tokio::task::spawn_blocking(move || {
                    transport_clone.ensure_webview_window(kind, false, false)
                })
                .await
                {
                    tracing::debug!(
                        provider = kind.as_str(),
                        error = %err,
                        "background WebView pre-warm join failed"
                    );
                }
            }
        }
    }

    fn provider_sync(&self, provider: WebProviderKind) -> &Arc<ProviderSync> {
        &self.provider_syncs[provider_index(provider)]
    }

    fn set_provider_ready(&self, provider: WebProviderKind, is_ready: bool) {
        let sync = self.provider_sync(provider);
        sync.ready.store(is_ready, Ordering::Release);
        sync.notify.notify_waiters();
    }

    async fn wait_until_ready(
        &self,
        provider: WebProviderKind,
        timeout: Duration,
    ) -> Result<(), String> {
        let sync = self.provider_sync(provider);
        if sync.ready.load(Ordering::Acquire) {
            return Ok(());
        }

        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = sync.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if sync.ready.load(Ordering::Acquire) {
                return Ok(());
            }
            let status = self.read_account_info(provider).status;
            if status != WebProviderStatus::Connected {
                return Err(format!(
                    "Phiên {} cần xác minh lại hoặc đã ngắt kết nối (trạng thái: {}).",
                    provider.display_label(),
                    status.as_str()
                ));
            }
            match tokio::time::timeout_at(deadline, notified).await {
                Ok(()) => {
                    if sync.ready.load(Ordering::Acquire) {
                        return Ok(());
                    }
                }
                Err(_) => {
                    return Err(format!(
                        "WebView {} chưa sẵn sàng sau {}s (chưa nhận được tín hiệu ready từ bridge).",
                        provider.display_label(),
                        timeout.as_secs()
                    ));
                }
            }
        }
    }

    fn app_data_dir(&self) -> PathBuf {
        self.runtime.paths().root.clone()
    }

    fn adapter_for(&self, provider: WebProviderKind) -> (WebAdaptersConfig, WebProviderAdapterConfig) {
        let cfg = self
            .adapters_cache
            .get_or_init(|| load_web_adapters(&self.app_data_dir()))
            .clone();
        let adapter = cfg
            .providers
            .get(provider.as_str())
            .cloned()
            .unwrap_or_else(|| {
                bundled_web_adapters()
                    .providers
                    .get(provider.as_str())
                    .cloned()
                    .expect("bundled default web_adapters.toml must contain all 3 providers")
            });
        (cfg, adapter)
    }

    pub fn read_account_info(&self, provider: WebProviderKind) -> WebAccountInfo {
        let idx = provider_index(provider);
        if let Ok(guard) = self.account_cache[idx].lock()
            && let Some(ref cached) = *guard
        {
            return cached.clone();
        }

        let fresh = match self
            .runtime
            .storage()
            .get_web_provider_account(provider.as_str())
        {
            Ok(Some(rec)) => WebAccountInfo {
                provider,
                status: WebProviderStatus::parse(&rec.status)
                    .unwrap_or(WebProviderStatus::Disconnected),
                display_name: rec.display_name,
                last_verified_at: rec.last_verified_at,
            },
            _ => WebAccountInfo {
                provider,
                status: WebProviderStatus::Disconnected,
                display_name: Some(provider.display_label().to_string()),
                last_verified_at: None,
            },
        };

        if let Ok(mut guard) = self.account_cache[idx].lock() {
            *guard = Some(fresh.clone());
        }
        fresh
    }

    pub fn list_all_accounts(&self) -> Vec<WebAccountInfoDto> {
        WebProviderKind::ALL
            .iter()
            .map(|&provider| WebAccountInfoDto::from(self.read_account_info(provider)))
            .collect()
    }

    fn update_account_cache(&self, info: &WebAccountInfo) {
        let idx = provider_index(info.provider);
        if let Ok(mut guard) = self.account_cache[idx].lock() {
            *guard = Some(info.clone());
        }
    }

    fn persist_status(
        &self,
        provider: WebProviderKind,
        status: WebProviderStatus,
        last_verified_at: Option<i64>,
    ) -> Result<WebAccountInfo, String> {
        let existing = self.read_account_info(provider);
        let display_name = existing
            .display_name
            .or_else(|| Some(provider.display_label().to_string()));
        let verified = last_verified_at.or(existing.last_verified_at);
        self.runtime
            .storage()
            .upsert_web_provider_account(
                provider.as_str(),
                status.as_str(),
                display_name.as_deref(),
                verified,
            )
            .map_err(|e| e.to_string())?;
        let info = WebAccountInfo {
            provider,
            status,
            display_name,
            last_verified_at: verified,
        };
        self.update_account_cache(&info);
        if status != WebProviderStatus::Connected {
            self.set_provider_ready(provider, false);
        }
        let dto = WebAccountInfoDto::from(info.clone());
        let _ = self.app.emit(WEB_PROVIDER_STATUS_CHANGED_EVENT, &dto);
        Ok(info)
    }

    fn emit_attention_needed(&self, provider: WebProviderKind, reason: &str, message: &str) {
        let payload = WebProviderAttentionEvent {
            provider: provider.as_str().to_string(),
            reason: reason.to_string(),
            message: message.to_string(),
        };
        let _ = self.app.emit(WEB_PROVIDER_ATTENTION_NEEDED_EVENT, &payload);
    }

    async fn fail_active_request_auth_required(&self, provider: WebProviderKind) {
        let maybe_req_id = {
            let mut active = self.active_requests_by_provider.lock().await;
            active.remove(&provider)
        };
        if let Some(req_id) = maybe_req_id {
            let entry_opt = {
                let mut streams = self.streams.lock().await;
                streams.remove(&req_id)
            };
            if let Some(entry) = entry_opt {
                let _ = entry.tx.send(WebStreamEvent::AuthRequired).await;
            }
        }
    }

    fn ensure_webview_window(
        &self,
        provider: WebProviderKind,
        show_window: bool,
        use_login_url: bool,
    ) -> Result<WebviewWindow, String> {
        let label = window_label_for_provider(provider);
        if let Some(existing) = self.app.get_webview_window(label) {
            if show_window {
                let _ = existing.unminimize();
                let _ = existing.show();
                let _ = existing.set_focus();
            }
            return Ok(existing);
        }

        let (adapters_cfg, adapter) = self.adapter_for(provider);
        let profile_dir = profile_dir_for_provider(&self.app_data_dir(), provider);
        fs::create_dir_all(&profile_dir).map_err(|e| {
            format!(
                "Không thể tạo thư mục profile WebView `{}`: {e}",
                profile_dir.display()
            )
        })?;

        let target_url_str = if use_login_url {
            &adapter.login_url
        } else {
            &adapter.chat_url
        };
        let target_url = Url::parse(target_url_str)
            .map_err(|e| format!("URL không hợp lệ `{target_url_str}`: {e}"))?;
        let init_script = build_initialization_script(provider, &adapter);

        tracing::info!(
            provider = provider.as_str(),
            label = label,
            url = %target_url,
            profile_dir = %profile_dir.display(),
            show_window,
            "creating isolated WebView window"
        );

        let app_for_nav = self.app.clone();
        let runtime_for_nav = Arc::clone(&self.runtime);
        let streams_for_nav = Arc::clone(&self.streams);
        let active_for_nav = Arc::clone(&self.active_requests_by_provider);
        let account_cache_for_nav = Arc::clone(&self.account_cache);
        let syncs_for_nav = Arc::clone(&self.provider_syncs);
        let login_patterns = adapter.login_url_patterns.clone();
        let label_owned = label.to_string();

        let allowed_oauth_hosts = adapters_cfg.oauth.allowed_popup_hosts.clone();

        let window = WebviewWindowBuilder::new(&self.app, label, WebviewUrl::External(target_url))
            .title(format!("Đăng nhập {}", adapter.display_name))
            .inner_size(1024.0, 768.0)
            .center()
            .visible(show_window)
            .focused(show_window)
            .data_directory(profile_dir)
            .initialization_script(&init_script)
            .on_navigation(move |nav_url| {
                let url_str = nav_url.as_str();
                if let Some(win) = app_for_nav.get_webview_window(&label_owned) {
                    let is_hidden = !win.is_visible().unwrap_or(true);
                    let looks_like_auth_gate = url_matches_any_pattern(url_str, &login_patterns)
                        || url_str.contains("challenges.cloudflare.com");

                    if is_hidden && looks_like_auth_gate {
                        tracing::warn!(
                            provider = provider.as_str(),
                            url = url_str,
                            "hidden web provider redirected to login/CAPTCHA; surfacing window"
                        );
                        let _ = runtime_for_nav.storage().set_web_provider_status(
                            provider.as_str(),
                            WebProviderStatus::RequiresAttention.as_str(),
                            None,
                        );
                        if let Ok(mut guard) = account_cache_for_nav[provider_index(provider)].lock() {
                            *guard = Some(WebAccountInfo {
                                provider,
                                status: WebProviderStatus::RequiresAttention,
                                display_name: Some(provider.display_label().to_string()),
                                last_verified_at: None,
                            });
                        }
                        let sync = &syncs_for_nav[provider_index(provider)];
                        sync.ready.store(false, Ordering::Release);
                        sync.notify.notify_waiters();
                        let _ = win.show();
                        let _ = win.set_focus();
                        let dto = WebAccountInfoDto {
                            provider: provider.as_str().to_string(),
                            status: WebProviderStatus::RequiresAttention.as_str().to_string(),
                            display_name: Some(provider.display_label().to_string()),
                            last_verified_at: None,
                            model_alias: provider.model_alias().to_string(),
                        };
                        let _ = app_for_nav.emit(WEB_PROVIDER_STATUS_CHANGED_EVENT, &dto);
                        let _ = app_for_nav.emit(
                            WEB_PROVIDER_ATTENTION_NEEDED_EVENT,
                            &WebProviderAttentionEvent {
                                provider: provider.as_str().to_string(),
                                reason: "session_expired_or_captcha".to_string(),
                                message: format!(
                                    "Phiên {} cần xác minh lại (đăng nhập hoặc CAPTCHA).",
                                    provider.display_label()
                                ),
                            },
                        );

                        let streams_clone = Arc::clone(&streams_for_nav);
                        let active_clone = Arc::clone(&active_for_nav);
                        tauri::async_runtime::spawn(async move {
                            let req_id = {
                                let mut active = active_clone.lock().await;
                                active.remove(&provider)
                            };
                            if let Some(rid) = req_id {
                                let entry_opt = {
                                    let mut map = streams_clone.lock().await;
                                    map.remove(&rid)
                                };
                                if let Some(entry) = entry_opt {
                                    let _ = entry.tx.send(WebStreamEvent::AuthRequired).await;
                                }
                            }
                        });
                    }
                }
                true
            })
            .on_new_window(move |url, _features| {
                // Allow OAuth and SSO popups natively via WebView2/WKWebView so they
                // automatically share the same isolated `data_directory` cookies/session,
                // preserve `window.opener` for OAuth postMessage callbacks, auto-close
                // when auth finishes, and never deadlock WebView2 COM STA callbacks.
                if is_allowed_oauth_host(&url, &allowed_oauth_hosts) {
                    tracing::info!(
                        provider = provider.as_str(),
                        url = %url,
                        "allowing OAuth popup in shared isolated WebView profile"
                    );
                }
                NewWindowResponse::Allow
            })
            .build()
            .map_err(|e| format!("Không thể khởi tạo cửa sổ WebView `{label}`: {e}"))?;

        // Keep connected webviews warm in background if user clicks the window close button
        let app_for_close = self.app.clone();
        let account_cache_for_close = Arc::clone(&self.account_cache);
        let runtime_for_close = Arc::clone(&self.runtime);
        let label_for_close = label.to_string();
        window.on_window_event(move |event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let cached_status = account_cache_for_close[provider_index(provider)]
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|info| info.status));
                let status = cached_status.unwrap_or_else(|| {
                    runtime_for_close
                        .storage()
                        .get_web_provider_account(provider.as_str())
                        .ok()
                        .flatten()
                        .and_then(|r| WebProviderStatus::parse(&r.status))
                        .unwrap_or(WebProviderStatus::Disconnected)
                });
                if status == WebProviderStatus::Connected {
                    api.prevent_close();
                    if let Some(win) = app_for_close.get_webview_window(&label_for_close) {
                        let _ = win.hide();
                    }
                }
            }
        });

        Ok(window)
    }

    pub fn open_login_window(&self, provider: WebProviderKind) -> Result<WebAccountInfoDto, String> {
        let current = self.read_account_info(provider);
        let next_info = if current.status == WebProviderStatus::Disconnected {
            self.persist_status(provider, WebProviderStatus::LoggingIn, None)?
        } else {
            current
        };
        let use_login_url = next_info.status != WebProviderStatus::Connected;
        let win = self.ensure_webview_window(provider, true, use_login_url)?;
        let _ = win.show();
        let _ = win.set_focus();
        Ok(WebAccountInfoDto::from(next_info))
    }

    pub fn complete_login_manually(
        &self,
        provider: WebProviderKind,
    ) -> Result<WebAccountInfoDto, String> {
        let now = Utc::now().timestamp();
        let info = self.persist_status(provider, WebProviderStatus::Connected, Some(now))?;
        if let Some(win) = self
            .app
            .get_webview_window(window_label_for_provider(provider))
        {
            let _ = win.hide();
            let _ = win.eval(
                "if (window.__EAA_BRIDGE__ && typeof window.__EAA_BRIDGE__.detectPageState === 'function') { window.__EAA_BRIDGE__.detectPageState(true); }",
            );
        } else {
            let _ = self.ensure_webview_window(provider, false, false);
        }
        if let Some(popup) = self
            .app
            .get_webview_window(oauth_popup_label_for_provider(provider))
        {
            let _ = popup.close();
        }
        Ok(WebAccountInfoDto::from(info))
    }

    pub async fn disconnect_provider(
        &self,
        provider: WebProviderKind,
    ) -> Result<WebAccountInfoDto, String> {
        // Cancel any active stream
        self.fail_active_request_auth_required(provider).await;
        self.set_provider_ready(provider, false);

        // Destroy both main provider WebView and any OAuth popup
        if let Some(popup) = self
            .app
            .get_webview_window(oauth_popup_label_for_provider(provider))
        {
            let _ = popup.destroy();
        }
        if let Some(win) = self
            .app
            .get_webview_window(window_label_for_provider(provider))
        {
            let _ = win.destroy();
        }

        // Delete isolated profile directory (retry briefly on Windows while WebView2 releases locks)
        let profile_dir = profile_dir_for_provider(&self.app_data_dir(), provider);
        if profile_dir.exists() {
            for attempt in 0..5 {
                match fs::remove_dir_all(&profile_dir) {
                    Ok(()) => break,
                    Err(err) if attempt < 4 => {
                        tracing::debug!(
                            path = %profile_dir.display(),
                            attempt,
                            error = %err,
                            "retrying removal of web profile directory"
                        );
                        tokio::time::sleep(Duration::from_millis(180)).await;
                    }
                    Err(err) => {
                        tracing::warn!(
                            path = %profile_dir.display(),
                            error = %err,
                            "could not fully remove web profile directory immediately"
                        );
                    }
                }
            }
        }

        self.runtime
            .storage()
            .reset_web_provider_account(provider.as_str())
            .map_err(|e| e.to_string())?;
        let info = WebAccountInfo {
            provider,
            status: WebProviderStatus::Disconnected,
            display_name: Some(provider.display_label().to_string()),
            last_verified_at: None,
        };
        self.update_account_cache(&info);
        let dto = WebAccountInfoDto::from(info);
        let _ = self.app.emit(WEB_PROVIDER_STATUS_CHANGED_EVENT, &dto);
        Ok(dto)
    }

    pub async fn handle_stream_chunk(
        &self,
        request_id: String,
        delta: String,
        is_done: bool,
        error: Option<String>,
    ) {
        let tx_opt = {
            let streams = self.streams.lock().await;
            streams.get(&request_id).map(|entry| entry.tx.clone())
        };
        let Some(tx) = tx_opt else {
            return;
        };

        let mut should_remove = is_done;
        if let Some(err_msg) = error.filter(|s| !s.trim().is_empty()) {
            should_remove = true;
            let upper = err_msg.to_ascii_uppercase();
            if upper.starts_with("RATE_LIMITED") || upper.contains("429") {
                let _ = tx
                    .send(WebStreamEvent::RateLimited {
                        retry_after_secs: None,
                    })
                    .await;
            } else if upper.starts_with("AUTH_REQUIRED")
                || upper.contains("401")
                || upper.contains("403")
            {
                let _ = tx.send(WebStreamEvent::AuthRequired).await;
            } else {
                let _ = tx.send(WebStreamEvent::Error(err_msg)).await;
            }
        } else {
            if !delta.is_empty() {
                let _ = tx.send(WebStreamEvent::Delta(delta)).await;
            }
            if is_done {
                let _ = tx.send(WebStreamEvent::Done).await;
            }
        }

        if should_remove {
            let mut streams = self.streams.lock().await;
            streams.remove(&request_id);
            let mut active = self.active_requests_by_provider.lock().await;
            active.retain(|_, rid| rid != &request_id);
        }
    }

    pub async fn handle_bridge_event(
        &self,
        provider: WebProviderKind,
        event: String,
        detail: Option<String>,
    ) {
        match event.trim().to_ascii_lowercase().as_str() {
            "ready" => {
                let current = self.read_account_info(provider);
                if current.status != WebProviderStatus::Connected {
                    let now = Utc::now().timestamp();
                    if let Err(err) =
                        self.persist_status(provider, WebProviderStatus::Connected, Some(now))
                    {
                        tracing::warn!(provider = provider.as_str(), error = %err, "failed to persist Connected status");
                    }
                    if let Some(win) = self
                        .app
                        .get_webview_window(window_label_for_provider(provider))
                    {
                        let _ = win.hide();
                    }
                    if let Some(popup) = self
                        .app
                        .get_webview_window(oauth_popup_label_for_provider(provider))
                    {
                        let _ = popup.close();
                    }
                }
                self.set_provider_ready(provider, true);
            }
            "attention_needed" | "login_required" => {
                self.set_provider_ready(provider, false);
                let current = self.read_account_info(provider);
                let has_active_request = {
                    let active = self.active_requests_by_provider.lock().await;
                    active.contains_key(&provider)
                };
                if current.status == WebProviderStatus::Connected || has_active_request {
                    let _ = self.persist_status(
                        provider,
                        WebProviderStatus::RequiresAttention,
                        None,
                    );
                    if let Some(win) = self
                        .app
                        .get_webview_window(window_label_for_provider(provider))
                    {
                        let _ = win.show();
                        let _ = win.set_focus();
                    }
                    let reason = if event.eq_ignore_ascii_case("attention_needed") {
                        "captcha_or_cloudflare"
                    } else {
                        "session_expired"
                    };
                    let msg = detail.unwrap_or_else(|| {
                        format!(
                            "Phiên {} cần xác minh lại để tiếp tục.",
                            provider.display_label()
                        )
                    });
                    self.emit_attention_needed(provider, reason, &msg);
                    self.fail_active_request_auth_required(provider).await;
                }
            }
            _ => {}
        }
    }
}

#[async_trait]
impl WebSessionTransport for TauriWebSessionTransport {
    async fn send_prompt(
        &self,
        provider: WebProviderKind,
        request_id: &str,
        prompt: &str,
        is_new_chat: bool,
    ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>> {
        let account = self.read_account_info(provider);
        if account.status != WebProviderStatus::Connected {
            return Err(GatewayError::AuthenticationRequired {
                provider: provider.as_str().to_string(),
                message: format!(
                    "Tài khoản {} chưa kết nối hoặc cần xác minh lại (trạng thái: {}).",
                    provider.display_label(),
                    account.status.as_str()
                ),
            });
        }

        // Guard single-in-flight per provider tab cleanly across transport callers.
        let sem = Arc::clone(&self.provider_sync(provider).tab_sem);
        let permit = tokio::time::timeout(Duration::from_secs(120), sem.acquire_owned())
            .await
            .map_err(|_| GatewayError::Timeout {
                provider: provider.as_str().to_string(),
                timeout_secs: 120,
            })?
            .map_err(|_| GatewayError::Api {
                provider: provider.as_str().to_string(),
                status: 500,
                body: "WebView tab semaphore closed".to_string(),
            })?;

        let label = window_label_for_provider(provider);
        let win = if let Some(existing) = self.app.get_webview_window(label) {
            existing
        } else {
            let transport_clone = self.clone();
            tokio::task::spawn_blocking(move || {
                transport_clone.ensure_webview_window(provider, false, false)
            })
            .await
            .map_err(|e| GatewayError::Api {
                provider: provider.as_str().to_string(),
                status: 500,
                body: format!("Lỗi khởi tạo cửa sổ WebView: {e}"),
            })?
            .map_err(|msg| GatewayError::Api {
                provider: provider.as_str().to_string(),
                status: 500,
                body: msg,
            })?
        };

        // Ensure the WebView bridge has loaded and signaled ready before evaluating JS,
        // avoiding silent no-op win.eval calls that otherwise stall for 120s.
        if let Err(msg) = self.wait_until_ready(provider, Duration::from_secs(15)).await {
            let status = self.read_account_info(provider).status;
            return Err(if status != WebProviderStatus::Connected {
                GatewayError::AuthenticationRequired {
                    provider: provider.as_str().to_string(),
                    message: msg,
                }
            } else {
                GatewayError::Timeout {
                    provider: provider.as_str().to_string(),
                    timeout_secs: 15,
                }
            });
        }

        let (tx, rx) = mpsc::channel(128);
        let tx_drop_watch = tx.clone();
        {
            let mut streams = self.streams.lock().await;
            streams.insert(
                request_id.to_string(),
                StreamEntry {
                    tx,
                    _permit: permit,
                },
            );
        }
        {
            let mut active = self.active_requests_by_provider.lock().await;
            active.insert(provider, request_id.to_string());
        }

        // Release tab permit automatically if the consumer drops `rx` (e.g. on timeout/cancel).
        let streams_for_drop = Arc::clone(&self.streams);
        let active_for_drop = Arc::clone(&self.active_requests_by_provider);
        let req_id_for_drop = request_id.to_string();
        tauri::async_runtime::spawn(async move {
            tx_drop_watch.closed().await;
            let mut streams = streams_for_drop.lock().await;
            if streams.remove(&req_id_for_drop).is_some() {
                let mut active = active_for_drop.lock().await;
                active.retain(|_, rid| rid != &req_id_for_drop);
            }
        });

        let req_json = serde_json::to_string(request_id).unwrap_or_else(|_| "\"\"".to_string());
        let prompt_json = serde_json::to_string(prompt).unwrap_or_else(|_| "\"\"".to_string());
        let eval_script = format!(
            "if (window.__EAA_BRIDGE__ && typeof window.__EAA_BRIDGE__.sendPrompt === 'function') {{ window.__EAA_BRIDGE__.sendPrompt({req_json}, {prompt_json}, {is_new_chat}); }} else if (window.__TAURI_INTERNALS__ && typeof window.__TAURI_INTERNALS__.invoke === 'function') {{ window.__TAURI_INTERNALS__.invoke('on_web_stream_chunk', {{ requestId: {req_json}, delta: '', isDone: true, error: 'BRIDGE_NOT_READY' }}); }}"
        );

        if let Err(err) = win.eval(&eval_script) {
            let mut streams = self.streams.lock().await;
            streams.remove(request_id);
            let mut active = self.active_requests_by_provider.lock().await;
            active.remove(&provider);
            return Err(GatewayError::Api {
                provider: provider.as_str().to_string(),
                status: 500,
                body: format!("Không thể gửi prompt tới WebView: {err}"),
            });
        }

        Ok(rx)
    }

    async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
        self.read_account_info(provider)
    }
}

fn parse_web_provider(raw: &str) -> Result<WebProviderKind, String> {
    WebProviderKind::parse(raw)
        .ok_or_else(|| format!("Nhà cung cấp Web không hợp lệ: `{raw}`"))
}

#[tauri::command]
pub async fn open_web_login_window(
    transport: State<'_, SharedWebTransport>,
    provider: String,
) -> Result<WebAccountInfoDto, String> {
    let kind = parse_web_provider(&provider)?;
    // IMPORTANT (Windows WebView2): this command MUST be `async fn` so it runs off
    // the main UI thread; otherwise `WebviewWindowBuilder::build()` deadlocks COM STA
    // and leaves the opened WebView2 window stuck on a blank white screen.
    let transport_arc = Arc::clone(transport.inner());
    tokio::task::spawn_blocking(move || transport_arc.open_login_window(kind))
        .await
        .map_err(|e| format!("Lỗi khởi tạo cửa sổ đăng nhập Web: {e}"))?
}

#[tauri::command]
pub async fn complete_web_login_manually(
    transport: State<'_, SharedWebTransport>,
    provider: String,
) -> Result<WebAccountInfoDto, String> {
    let kind = parse_web_provider(&provider)?;
    let transport_arc = Arc::clone(transport.inner());
    tokio::task::spawn_blocking(move || transport_arc.complete_login_manually(kind))
        .await
        .map_err(|e| format!("Lỗi hoàn tất đăng nhập Web: {e}"))?
}

#[tauri::command]
pub async fn disconnect_web_provider(
    transport: State<'_, SharedWebTransport>,
    provider: String,
) -> Result<WebAccountInfoDto, String> {
    let kind = parse_web_provider(&provider)?;
    transport.disconnect_provider(kind).await
}

#[tauri::command]
pub fn get_all_web_providers_status(
    transport: State<'_, SharedWebTransport>,
) -> Result<Vec<WebAccountInfoDto>, String> {
    Ok(transport.list_all_accounts())
}

#[tauri::command]
pub async fn on_web_stream_chunk(
    transport: State<'_, SharedWebTransport>,
    request_id: String,
    delta: String,
    is_done: bool,
    error: Option<String>,
) -> Result<(), String> {
    transport
        .handle_stream_chunk(request_id, delta, is_done, error)
        .await;
    Ok(())
}

#[tauri::command]
pub async fn on_web_bridge_event(
    transport: State<'_, SharedWebTransport>,
    provider: String,
    event: String,
    detail: Option<String>,
) -> Result<(), String> {
    if let Ok(kind) = parse_web_provider(&provider) {
        transport.handle_bridge_event(kind, event, detail).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_web_adapters_toml_parses_all_three_providers() {
        let cfg = toml::from_str::<WebAdaptersConfig>(DEFAULT_WEB_ADAPTERS_TOML)
            .expect("bundled web_adapters.toml must parse");
        assert_eq!(cfg.version, 1);
        assert!(cfg.oauth.allowed_popup_hosts.iter().any(|h| h == "accounts.google.com"));
        assert!(cfg.oauth.allowed_popup_hosts.iter().any(|h| h == "appleid.apple.com"));
        for key in ["chatgpt_web", "claude_web", "gemini_web"] {
            let p = cfg.providers.get(key).expect("provider entry must exist");
            assert!(!p.input_selectors.is_empty());
            assert!(!p.send_button_selectors.is_empty());
            assert!(!p.stream_endpoint_patterns.is_empty());
            assert_eq!(p.max_inline_chars, 15_000);
        }
    }

    #[test]
    fn load_web_adapters_hot_loads_override_and_falls_back_on_invalid_toml() {
        let tmp = tempfile::tempdir().expect("tempdir");
        // Default fallback when file does not exist
        let def = load_web_adapters(tmp.path());
        assert_eq!(def.providers["chatgpt_web"].max_inline_chars, 15_000);

        // Hot-reload valid override
        let custom_toml = DEFAULT_WEB_ADAPTERS_TOML.replace("max_inline_chars = 15000", "max_inline_chars = 16000");
        fs::write(tmp.path().join("web_adapters.toml"), custom_toml).expect("write override");
        let loaded = load_web_adapters(tmp.path());
        assert_eq!(loaded.providers["chatgpt_web"].max_inline_chars, 16_000);

        // Fallback on malformed override
        fs::write(tmp.path().join("web_adapters.toml"), "invalid = [toml").expect("write invalid");
        let recovered = load_web_adapters(tmp.path());
        assert_eq!(recovered.providers["chatgpt_web"].max_inline_chars, 15_000);
    }

    #[test]
    fn oauth_host_matching_allows_exact_and_subdomains_only() {
        let allowed = vec!["accounts.google.com".to_string(), "appleid.apple.com".to_string()];
        assert!(is_allowed_oauth_host(
            &Url::parse("https://accounts.google.com/o/oauth2/auth").unwrap(),
            &allowed
        ));
        assert!(is_allowed_oauth_host(
            &Url::parse("https://sub.appleid.apple.com/auth").unwrap(),
            &allowed
        ));
        assert!(!is_allowed_oauth_host(
            &Url::parse("https://evil-accounts.google.com.attacker.test/").unwrap(),
            &allowed
        ));
    }
}
