use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_runtime::AgentRuntime;
use async_trait::async_trait;
use chrono::Utc;
use llm_gateway::web_transport::{
    WebAccountInfo, WebDiscoveredModel, WebProviderKind, WebProviderStatus, WebSessionTransport,
    WebStreamEvent,
};
use llm_gateway::{GatewayError, GatewayResult};
use serde::{Deserialize, Serialize};
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc};
use url::Url;

pub const DEFAULT_WEB_ADAPTERS_TOML: &str = include_str!("../assets/web_adapters.toml");
pub const WEB_BRIDGE_JS: &str = include_str!("../assets/web_bridge.js");

pub const WEB_PROVIDER_STATUS_CHANGED_EVENT: &str = "web-provider-status-changed";
pub const WEB_PROVIDER_ATTENTION_NEEDED_EVENT: &str = "web-provider-attention-needed";
/// Maximum seconds to wait for a hidden WebView page/bridge readiness handshake.
/// Warm persistent WebViews return immediately (0ms); cold starts typically settle in 2-8s.
/// Capping at 20s prevents burning the full 120s LLM generation budget when a tab is stuck.
pub const WEB_READY_TIMEOUT_MIN_SECS: u64 = 5;
pub const WEB_READY_TIMEOUT_MAX_SECS: u64 = 20;
/// Default Chromium/WebView2 args that keep hidden provider tabs awake and unthrottled.
pub const DEFAULT_ANTI_THROTTLE_BROWSER_ARGS: &str = "--disable-background-timer-throttling --disable-renderer-backgrounding --disable-backgrounding-occluded-windows --disable-features=CalculateNativeWinOcclusion,IntensiveWakeUpThrottling";
/// Destroy hidden, idle, non-streaming web-provider WebViews after this duration
/// while preserving cookies and sessions in `data_directory`.
pub const WEB_IDLE_TEARDOWN_SECS: u64 = 10 * 60;
const WEB_IDLE_REAPER_TICK_SECS: u64 = 60;

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn select_prewarm_provider(cfg: &agent_types::AppConfig) -> Option<WebProviderKind> {
    if let Some(ref primary) = cfg.gateway.primary_route {
        if let Some(wk) = WebProviderKind::parse(primary)
            .or_else(|| WebProviderKind::from_model_alias(primary))
        {
            return Some(wk);
        }
        if let Some(route) = cfg
            .gateway
            .routes
            .iter()
            .find(|r| r.id.eq_ignore_ascii_case(primary))
        {
            return WebProviderKind::parse(&route.provider)
                .or_else(|| WebProviderKind::from_model_alias(&route.model));
        }
        return None;
    }
    WebProviderKind::parse(&cfg.llm.provider)
        .or_else(|| WebProviderKind::from_model_alias(&cfg.llm.model))
}

fn should_reap_idle_web_provider(
    is_visible: bool,
    has_active_request: bool,
    idle_secs: u64,
    ttl_secs: u64,
) -> bool {
    !is_visible && !has_active_request && idle_secs >= ttl_secs
}

pub type SharedWebTransport = Arc<TauriWebSessionTransport>;

/// Inlined Tauri v2 plugin exposing ONLY `on_web_stream_chunk` and `on_web_bridge_event`
/// to remote web-provider origins (`web-chatgpt`, `web-claude`, `web-gemini`) via
/// `capabilities/web-providers.json` (`web-bridge:default`).
pub fn web_bridge_plugin<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("web-bridge")
        .invoke_handler(tauri::generate_handler![
            on_web_stream_chunk,
            on_web_bridge_event
        ])
        .build()
}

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
pub struct WebKnownModelConfig {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub match_patterns: Vec<String>,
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
    #[serde(default = "default_supports_file_upload")]
    pub supports_file_upload: bool,
    #[serde(default)]
    pub captcha_selectors: Vec<String>,
    #[serde(default)]
    pub login_dom_selectors: Vec<String>,
    #[serde(default)]
    pub model_picker_selectors: Vec<String>,
    #[serde(default)]
    pub model_option_selectors: Vec<String>,
    #[serde(default)]
    pub current_model_selectors: Vec<String>,
    #[serde(default)]
    pub known_models: Vec<WebKnownModelConfig>,
    #[serde(default = "default_max_inline_chars")]
    pub max_inline_chars: usize,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub additional_browser_args: Option<String>,
    #[serde(default)]
    pub keep_awake_when_hidden: bool,
}

fn default_max_inline_chars() -> usize {
    32_000
}

fn default_supports_file_upload() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct JsKnownModelPayload<'a> {
    id: &'a str,
    label: &'a str,
    match_patterns: &'a [String],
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
    supports_file_upload: bool,
    captcha_selectors: &'a [String],
    login_dom_selectors: &'a [String],
    login_url_patterns: &'a [String],
    model_picker_selectors: &'a [String],
    model_option_selectors: &'a [String],
    current_model_selectors: &'a [String],
    known_models: Vec<JsKnownModelPayload<'a>>,
    max_inline_chars: usize,
    keep_awake_when_hidden: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WebAccountInfoDto {
    pub provider: String,
    pub status: String,
    pub display_name: Option<String>,
    pub last_verified_at: Option<i64>,
    pub model_alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_model: Option<String>,
    #[serde(default)]
    pub available_models: Vec<WebDiscoveredModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_account_url: Option<String>,
}

impl From<WebAccountInfo> for WebAccountInfoDto {
    fn from(info: WebAccountInfo) -> Self {
        Self {
            provider: info.provider.as_str().to_string(),
            status: info.status.as_str().to_string(),
            display_name: info.display_name,
            last_verified_at: info.last_verified_at,
            model_alias: info.provider.model_alias().to_string(),
            active_model: None,
            selected_model: None,
            available_models: Vec::new(),
            last_account_url: None,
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

/// Returns `true` only when closing a connected secondary WebView window while the app
/// is still running (keeps the session warm and hidden for reuse). Never prevents closing
/// the `"main"` window or any window while the application is shutting down.
pub fn should_hide_instead_of_close(label: &str, app_quitting: bool, connected: bool) -> bool {
    !app_quitting && connected && label != crate::MAIN_WINDOW_LABEL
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
    let known_models: Vec<JsKnownModelPayload<'_>> = adapter
        .known_models
        .iter()
        .map(|m| JsKnownModelPayload {
            id: &m.id,
            label: &m.label,
            match_patterns: &m.match_patterns,
        })
        .collect();
    let payload = JsAdapterInjectionPayload {
        provider: provider.as_str(),
        stream_format: &adapter.stream_format,
        stream_endpoint_patterns: &adapter.stream_endpoint_patterns,
        input_selectors: &adapter.input_selectors,
        send_button_selectors: &adapter.send_button_selectors,
        new_chat_selectors: &adapter.new_chat_selectors,
        file_input_selectors: &adapter.file_input_selectors,
        supports_file_upload: adapter.supports_file_upload,
        captcha_selectors: &adapter.captcha_selectors,
        login_dom_selectors: &adapter.login_dom_selectors,
        login_url_patterns: &adapter.login_url_patterns,
        model_picker_selectors: &adapter.model_picker_selectors,
        model_option_selectors: &adapter.model_option_selectors,
        current_model_selectors: &adapter.current_model_selectors,
        known_models,
        max_inline_chars: adapter.max_inline_chars,
        keep_awake_when_hidden: adapter.keep_awake_when_hidden,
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

fn decide_oauth_popup_response<R: tauri::Runtime>(
    provider: WebProviderKind,
    url: &Url,
    allowed_hosts: &[String],
) -> NewWindowResponse<R> {
    if is_allowed_oauth_host(url, allowed_hosts) {
        tracing::info!(
            provider = provider.as_str(),
            url = %url,
            "allowing OAuth popup in shared isolated WebView profile"
        );
        NewWindowResponse::Allow
    } else {
        tracing::warn!(
            provider = provider.as_str(),
            url = %url,
            "denying non-allowlisted popup window"
        );
        NewWindowResponse::Deny
    }
}

fn url_matches_any_pattern(url_str: &str, patterns: &[String]) -> bool {
    let lower = url_str.to_ascii_lowercase();
    patterns
        .iter()
        .any(|p| !p.trim().is_empty() && lower.contains(&p.trim().to_ascii_lowercase()))
}

const MAX_AUTH_REASON_CHARS: usize = 160;

fn collapse_control_chars(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = false;
    for ch in text.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}...")
    } else {
        prefix
    }
}

fn sanitize_auth_url(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return "unknown".to_string();
    }
    if let Ok(parsed) = Url::parse(trimmed) {
        let mut out = String::new();
        if let Some(host) = parsed.host_str() {
            out.push_str(host);
        }
        let path = parsed.path();
        if !path.is_empty() && path != "/" {
            out.push_str(path);
        } else if out.is_empty() {
            out.push('/');
        }
        return truncate_chars(&out, MAX_AUTH_REASON_CHARS);
    }
    let stripped = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let cleaned = collapse_control_chars(stripped);
    if cleaned.is_empty() {
        "unknown".to_string()
    } else {
        truncate_chars(&cleaned, MAX_AUTH_REASON_CHARS)
    }
}

fn find_next_http_scheme(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    for i in 0..bytes.len() {
        let slice = &bytes[i..];
        if (slice.len() >= 8 && slice[..8].eq_ignore_ascii_case(b"https://"))
            || (slice.len() >= 7 && slice[..7].eq_ignore_ascii_case(b"http://"))
        {
            return Some(i);
        }
    }
    None
}

fn sanitize_embedded_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = find_next_http_scheme(rest) {
        out.push_str(&rest[..pos]);
        let after_scheme = &rest[pos..];
        let url_end = after_scheme
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, ')' | ']' | '}' | '>' | '"' | '\'' | ',' | ';')
            })
            .unwrap_or(after_scheme.len());
        let candidate = &after_scheme[..url_end];
        let trimmed_core = candidate.trim_end_matches('.');
        let trailing_dots = &candidate[trimmed_core.len()..];
        out.push_str(&sanitize_auth_url(trimmed_core));
        out.push_str(trailing_dots);
        rest = &after_scheme[url_end..];
    }
    out.push_str(rest);
    out
}

fn should_skip_auto_recovery(
    last_recovery: Option<std::time::Instant>,
    now: std::time::Instant,
    cooldown: Duration,
) -> bool {
    last_recovery.is_some_and(|prev| now.saturating_duration_since(prev) < cooldown)
}

fn extract_embedded_auth_reason_tag(text: &str) -> Option<&str> {
    let start = text.find("[auth_reason=")? + "[auth_reason=".len();
    let rest = &text[start..];
    let end = rest.find(']')?;
    let tag = rest[..end].trim();
    if !tag.is_empty()
        && tag.len() <= 64
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        Some(tag)
    } else {
        None
    }
}

fn extract_stream_auth_reason_tag(err_msg: &str) -> &str {
    if let Some(tag) = extract_embedded_auth_reason_tag(err_msg) {
        return tag;
    }
    let upper = err_msg.to_ascii_uppercase();
    if upper.contains("HTTP 401") {
        "http_401"
    } else if upper.contains("HTTP 403") {
        "http_403"
    } else if upper.contains("CODE 7") || upper.contains("PERMISSION_DENIED") {
        "rpc_code_7"
    } else if upper.contains("CODE 16") || upper.contains("UNAUTHENTICATED") {
        "rpc_code_16"
    } else if upper.contains("INPUT") && upper.contains("NOT FOUND") {
        "input_not_found"
    } else if upper.contains("CAPTCHA")
        || upper.contains("TURNSTILE")
        || upper.contains("CLOUDFLARE")
    {
        "captcha_or_challenge"
    } else {
        "bridge_auth_required"
    }
}

fn format_sanitized_auth_reason(tag: &str, detail: Option<&str>) -> String {
    let clean_tag = collapse_control_chars(tag);
    let tag_part = if clean_tag.is_empty() {
        "bridge_auth_required"
    } else {
        clean_tag.as_str()
    };
    let Some(raw) = detail.map(str::trim).filter(|s| !s.is_empty()) else {
        return format!("auth_reason={tag_part}");
    };
    let sanitized_detail = if raw.starts_with("http://") || raw.starts_with("https://") {
        sanitize_auth_url(raw)
    } else {
        truncate_chars(
            &sanitize_embedded_urls(&collapse_control_chars(raw)),
            MAX_AUTH_REASON_CHARS,
        )
    };
    if sanitized_detail.is_empty() {
        format!("auth_reason={tag_part}")
    } else {
        format!("auth_reason={tag_part} ({sanitized_detail})")
    }
}

fn format_not_connected_auth_message(
    provider: WebProviderKind,
    status: WebProviderStatus,
    reason: Option<&str>,
) -> String {
    match reason.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => format!(
            "Tài khoản {} chưa kết nối hoặc cần xác minh lại (trạng thái: {}; {}).",
            provider.display_label(),
            status.as_str(),
            r
        ),
        None => format!(
            "Tài khoản {} chưa kết nối hoặc cần xác minh lại (trạng thái: {}).",
            provider.display_label(),
            status.as_str()
        ),
    }
}

fn ready_recovery_exhausted_error(provider: WebProviderKind, timeout_secs: u64) -> GatewayError {
    GatewayError::TimeoutDetail {
        provider: provider.as_str().to_string(),
        timeout_secs,
        phase: format!(
            "waiting for WebView readiness ({})",
            llm_gateway::web_provider::WEB_RECOVERY_ALREADY_ATTEMPTED_MARKER
        ),
    }
}

fn is_auth_gate_url(url_str: &str, login_patterns: &[String]) -> bool {
    let lower = url_str.to_ascii_lowercase();
    url_matches_any_pattern(url_str, login_patterns)
        || lower.contains("challenges.cloudflare.com")
        || lower.contains("consent.google.com")
        || lower.contains("/sorry/")
}

fn normalize_account_base_url(
    provider: WebProviderKind,
    raw_url: &str,
    ready_prefixes: &[String],
    login_patterns: &[String],
) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || is_auth_gate_url(trimmed, login_patterns) {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if !parsed.scheme().eq_ignore_ascii_case("https") {
        return None;
    }
    let host_lower = parsed.host_str()?.to_ascii_lowercase();
    let canonical_input = parsed.as_str();
    let matches_prefix = ready_prefixes.iter().any(|prefix| {
        let p = prefix.trim();
        !p.is_empty() && canonical_input.starts_with(p)
    });
    if !matches_prefix {
        return None;
    }

    match provider {
        WebProviderKind::GeminiWeb => {
            if host_lower != "gemini.google.com" {
                return None;
            }
            let segs: Vec<&str> = parsed
                .path()
                .split('/')
                .filter(|s| !s.is_empty())
                .collect();
            if segs.len() >= 3
                && segs[0] == "u"
                && !segs[1].is_empty()
                && segs[1].bytes().all(|b| b.is_ascii_digit())
                && segs[2] == "app"
            {
                Some(format!("https://gemini.google.com/u/{}/app", segs[1]))
            } else if segs.first() == Some(&"app") {
                Some("https://gemini.google.com/app".to_string())
            } else {
                None
            }
        }
        WebProviderKind::ChatGptWeb => {
            if host_lower == "chatgpt.com" || host_lower == "chat.openai.com" {
                Some(format!("https://{host_lower}/"))
            } else {
                None
            }
        }
        WebProviderKind::ClaudeWeb => {
            if host_lower == "claude.ai" {
                Some("https://claude.ai/new".to_string())
            } else {
                None
            }
        }
    }
}

fn is_heartbeat_chunk(
    delta: &str,
    is_done: bool,
    error: Option<&str>,
    heartbeat: Option<bool>,
) -> bool {
    heartbeat == Some(true)
        && delta.is_empty()
        && !is_done
        && error.is_none_or(|s| s.trim().is_empty())
}

async fn process_stream_chunk(
    streams: &StdMutex<HashMap<String, StreamEntry>>,
    active_requests_by_provider: &StdMutex<HashMap<WebProviderKind, String>>,
    request_id: String,
    delta: String,
    is_done: bool,
    error: Option<String>,
    heartbeat: Option<bool>,
    replace: Option<bool>,
) {
    let tx_opt = streams
        .lock()
        .ok()
        .and_then(|map| map.get(&request_id).map(|entry| entry.tx.clone()));
    let Some(tx) = tx_opt else {
        return;
    };

    if is_heartbeat_chunk(&delta, is_done, error.as_deref(), heartbeat) {
        let _ = tx.send(WebStreamEvent::Heartbeat).await;
        return;
    }

    let mut should_remove = is_done;
    if let Some(err_msg) = error.filter(|s| !s.trim().is_empty()) {
        should_remove = true;
        let _ = tx.send(classify_stream_error_event(&err_msg)).await;
    } else {
        if !delta.is_empty() {
            if replace == Some(true) {
                let _ = tx.send(WebStreamEvent::Replace(delta)).await;
            } else {
                let _ = tx.send(WebStreamEvent::Delta(delta)).await;
            }
        }
        if is_done {
            let _ = tx.send(WebStreamEvent::Done).await;
        }
    }

    if should_remove {
        if let Ok(mut map) = streams.lock() {
            map.remove(&request_id);
        }
        if let Ok(mut active) = active_requests_by_provider.lock() {
            active.retain(|_, rid| rid != &request_id);
        }
    }
}

fn classify_stream_error_event(err_msg: &str) -> WebStreamEvent {
    let upper = err_msg.to_ascii_uppercase();
    if upper.starts_with("RATE_LIMITED") || upper.contains("HTTP 429") {
        WebStreamEvent::RateLimited {
            retry_after_secs: None,
        }
    } else if upper.starts_with("AUTH_REQUIRED")
        || upper.contains("HTTP 401")
        || upper.contains("HTTP 403")
    {
        WebStreamEvent::AuthRequired
    } else {
        WebStreamEvent::Error(err_msg.to_string())
    }
}

fn build_send_prompt_eval_script(
    request_id: &str,
    prompt: &str,
    is_new_chat: bool,
    model_variant: Option<&str>,
) -> String {
    let req_json = serde_json::to_string(request_id).unwrap_or_else(|_| "\"\"".to_string());
    let prompt_json = serde_json::to_string(prompt).unwrap_or_else(|_| "\"\"".to_string());
    let model_json =
        serde_json::to_string(&model_variant).unwrap_or_else(|_| "null".to_string());
    format!(
        "(function(){{try{{if(window.__EAA_BRIDGE__&&typeof window.__EAA_BRIDGE__.sendPrompt==='function'){{window.__EAA_BRIDGE__.sendPrompt({req_json},{prompt_json},{is_new_chat},{model_json});}}else{{var inv=(window.__TAURI__&&window.__TAURI__.core&&window.__TAURI__.core.invoke)||(window.__TAURI_INTERNALS__&&window.__TAURI_INTERNALS__.invoke);if(typeof inv==='function'){{inv('plugin:web-bridge|on_web_stream_chunk',{{requestId:{req_json},delta:'',isDone:true,error:'BRIDGE_NOT_READY'}}).catch(function(){{}});}}}}}}catch(e){{var inv2=(window.__TAURI__&&window.__TAURI__.core&&window.__TAURI__.core.invoke)||(window.__TAURI_INTERNALS__&&window.__TAURI_INTERNALS__.invoke);if(typeof inv2==='function'){{inv2('plugin:web-bridge|on_web_stream_chunk',{{requestId:{req_json},delta:'',isDone:true,error:'BRIDGE_EVAL_ERROR: '+String(e)}}).catch(function(){{}});}}}}}})();"
    )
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
    models_notify: Notify,
    last_unready_error: StdMutex<Option<String>>,
    last_auth_reason: StdMutex<Option<String>>,
    last_auto_recovery_at: StdMutex<Option<std::time::Instant>>,
    last_activity_epoch_secs: AtomicU64,
    tab_sem: Arc<Semaphore>,
}

impl ProviderSync {
    fn new() -> Self {
        Self {
            ready: AtomicBool::new(false),
            notify: Notify::new(),
            models_notify: Notify::new(),
            last_unready_error: StdMutex::new(None),
            last_auth_reason: StdMutex::new(None),
            last_auto_recovery_at: StdMutex::new(None),
            last_activity_epoch_secs: AtomicU64::new(now_epoch_secs()),
            tab_sem: Arc::new(Semaphore::new(1)),
        }
    }

    fn clear_auth_and_unready_state(&self) {
        if let Ok(mut guard) = self.last_unready_error.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.last_auth_reason.lock() {
            *guard = None;
        }
    }

    fn record_auto_recovery(&self) {
        if let Ok(mut guard) = self.last_auto_recovery_at.lock() {
            *guard = Some(std::time::Instant::now());
        }
    }

    fn clear_auto_recovery(&self) {
        if let Ok(mut guard) = self.last_auto_recovery_at.lock() {
            *guard = None;
        }
    }

    fn is_in_auto_recovery_cooldown(&self) -> bool {
        let cooldown = Duration::from_secs(llm_gateway::web_provider::WEB_AUTO_RECOVERY_COOLDOWN_SECS);
        let last = self.last_auto_recovery_at.lock().ok().and_then(|g| *g);
        should_skip_auto_recovery(last, std::time::Instant::now(), cooldown)
    }

    fn touch_activity(&self) {
        self.last_activity_epoch_secs
            .store(now_epoch_secs(), Ordering::Release);
    }

    fn idle_secs(&self) -> u64 {
        now_epoch_secs().saturating_sub(self.last_activity_epoch_secs.load(Ordering::Acquire))
    }
}

struct StreamEntry {
    tx: mpsc::Sender<WebStreamEvent>,
    _permit: OwnedSemaphorePermit,
}

#[derive(Debug, Clone)]
struct CachedWebAccount {
    info: WebAccountInfo,
    last_account_url: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct ProviderModelCache {
    active_model: Option<String>,
    selected_model: Option<String>,
    discovered_models: Vec<WebDiscoveredModel>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscoveredModelsEventPayload {
    active_model: Option<String>,
    #[serde(default)]
    models: Vec<DiscoveredModelItemPayload>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscoveredModelItemPayload {
    id: String,
    label: String,
    #[serde(default)]
    is_active: bool,
}

#[derive(Clone)]
pub struct TauriWebSessionTransport {
    app: AppHandle,
    runtime: Arc<AgentRuntime>,
    streams: Arc<StdMutex<HashMap<String, StreamEntry>>>,
    active_requests_by_provider: Arc<StdMutex<HashMap<WebProviderKind, String>>>,
    adapters_cache: Arc<OnceLock<WebAdaptersConfig>>,
    account_cache: Arc<[StdMutex<Option<CachedWebAccount>>; 3]>,
    model_cache: Arc<[StdMutex<ProviderModelCache>; 3]>,
    provider_syncs: Arc<[Arc<ProviderSync>; 3]>,
}

impl TauriWebSessionTransport {
    pub fn new(app: AppHandle, runtime: Arc<AgentRuntime>) -> Self {
        let transport = Self {
            app,
            runtime,
            streams: Arc::new(StdMutex::new(HashMap::new())),
            active_requests_by_provider: Arc::new(StdMutex::new(HashMap::new())),
            adapters_cache: Arc::new(OnceLock::new()),
            account_cache: Arc::new([
                StdMutex::new(None),
                StdMutex::new(None),
                StdMutex::new(None),
            ]),
            model_cache: Arc::new([
                StdMutex::new(ProviderModelCache::default()),
                StdMutex::new(ProviderModelCache::default()),
                StdMutex::new(ProviderModelCache::default()),
            ]),
            provider_syncs: Arc::new([
                Arc::new(ProviderSync::new()),
                Arc::new(ProviderSync::new()),
                Arc::new(ProviderSync::new()),
            ]),
        };

        // Pre-warm ONLY the active primary web provider (if configured default is a web route)
        // so unused provider WebView2 subtrees stay cold until first use.
        let prewarm = transport.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            prewarm.prewarm_connected_providers().await;
        });

        // Reap hidden, idle, non-streaming WebView2 windows after WEB_IDLE_TEARDOWN_SECS
        // while preserving cookies and sessions on disk in `data_directory`.
        let reaper = transport.clone();
        tauri::async_runtime::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(WEB_IDLE_REAPER_TICK_SECS));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                if reaper.is_app_quitting() {
                    break;
                }
                reaper.reap_idle_webviews();
            }
        });

        transport
    }

    fn reap_idle_webviews(&self) {
        for kind in WebProviderKind::ALL {
            let label = window_label_for_provider(kind);
            let Some(win) = self.app.get_webview_window(label) else {
                continue;
            };
            let is_visible = win.is_visible().unwrap_or(true);
            let sync = self.provider_sync(kind);
            let has_active_request = sync.tab_sem.available_permits() == 0
                || self
                    .active_requests_by_provider
                    .lock()
                    .ok()
                    .is_some_and(|active| active.contains_key(&kind));
            let idle_secs = sync.idle_secs();
            if should_reap_idle_web_provider(
                is_visible,
                has_active_request,
                idle_secs,
                WEB_IDLE_TEARDOWN_SECS,
            ) {
                tracing::info!(
                    provider = kind.as_str(),
                    idle_secs,
                    "destroying idle hidden web provider WebView to reclaim RAM (session preserved)"
                );
                self.set_provider_ready(kind, false);
                let _ = win.destroy();
            }
        }
    }

    fn is_app_quitting(&self) -> bool {
        self.app
            .try_state::<Arc<crate::AppShutdownState>>()
            .is_some_and(|state| state.is_quitting())
    }

    async fn prewarm_connected_providers(&self) {
        if self.is_app_quitting() {
            return;
        }
        let cfg = self.runtime.config_snapshot();
        let Some(kind) = select_prewarm_provider(&cfg) else {
            return;
        };
        if self.read_account_info_async(kind).await.status == WebProviderStatus::Connected
            && self
                .app
                .get_webview_window(window_label_for_provider(kind))
                .is_none()
        {
            let transport_clone = self.clone();
            let _ = tokio::task::spawn_blocking(move || {
                if transport_clone.is_app_quitting() {
                    return;
                }
                if let Err(err) = transport_clone.ensure_webview_window(kind, false, false) {
                    tracing::debug!(
                        provider = kind.as_str(),
                        error = %err,
                        "background primary web provider pre-warm failed"
                    );
                }
            })
            .await;
        }
    }

    /// Pre-warms a single connected WebView window in the background when the user switches
    /// active route or selects a model variant so the next prompt hits a warm tab (0ms startup).
    pub async fn prewarm_provider(&self, kind: WebProviderKind) {
        if self.is_app_quitting() {
            return;
        }
        if self.read_account_info_async(kind).await.status != WebProviderStatus::Connected {
            return;
        }
        if self
            .app
            .get_webview_window(window_label_for_provider(kind))
            .is_some()
        {
            return;
        }
        let transport_clone = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(err) = transport_clone.ensure_webview_window(kind, false, false) {
                tracing::debug!(
                    provider = kind.as_str(),
                    error = %err,
                    "on-demand WebView pre-warm failed"
                );
            }
        })
        .await;
    }

    fn provider_sync(&self, provider: WebProviderKind) -> &Arc<ProviderSync> {
        &self.provider_syncs[provider_index(provider)]
    }

    fn set_provider_ready(&self, provider: WebProviderKind, is_ready: bool) {
        let sync = self.provider_sync(provider);
        sync.ready.store(is_ready, Ordering::Release);
        if is_ready {
            sync.clear_auth_and_unready_state();
        }
        sync.notify.notify_waiters();
    }

    fn set_provider_auth_reason(&self, provider: WebProviderKind, reason: String) {
        let sync = self.provider_sync(provider);
        if let Ok(mut guard) = sync.last_auth_reason.lock() {
            *guard = Some(reason);
        }
    }

    fn set_provider_unready_error(&self, provider: WebProviderKind, reason: String) {
        let sync = self.provider_sync(provider);
        sync.ready.store(false, Ordering::Release);
        if let Ok(mut guard) = sync.last_unready_error.lock() {
            *guard = Some(reason);
        }
        sync.notify.notify_waiters();
    }

    fn configured_ready_timeout(&self, provider: WebProviderKind) -> Duration {
        let cfg = self.runtime.config_snapshot();
        Self::clamp_ready_timeout_secs(Self::resolve_route_timeout_secs(&cfg, provider))
    }

    fn resolve_route_timeout_secs(cfg: &agent_types::AppConfig, provider: WebProviderKind) -> u64 {
        let route_timeout = cfg
            .gateway
            .routes
            .iter()
            .find(|r| {
                r.enabled
                    && (WebProviderKind::parse(&r.provider) == Some(provider)
                        || WebProviderKind::from_model_alias(&r.model) == Some(provider)
                        || r.id.eq_ignore_ascii_case(provider.route_id()))
            })
            .and_then(|r| r.timeout_secs)
            .filter(|&secs| secs > 0);
        route_timeout
            .or_else(|| (cfg.llm.timeout_secs > 0).then_some(cfg.llm.timeout_secs))
            .unwrap_or(WEB_READY_TIMEOUT_MAX_SECS)
    }

    fn clamp_ready_timeout_secs(route_timeout_secs: u64) -> Duration {
        Duration::from_secs(
            route_timeout_secs.clamp(WEB_READY_TIMEOUT_MIN_SECS, WEB_READY_TIMEOUT_MAX_SECS),
        )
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

        let started = tokio::time::Instant::now();
        let deadline = started + timeout;
        let label = window_label_for_provider(provider);
        let mut nudge_count = 0u32;

        loop {
            let notified = sync.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if sync.ready.load(Ordering::Acquire) {
                tracing::info!(
                    provider = provider.as_str(),
                    ready_wait_ms = started.elapsed().as_millis() as u64,
                    nudges = nudge_count,
                    "web provider WebView ready"
                );
                return Ok(());
            }
            let status = self.read_account_info_async(provider).await.status;
            if status != WebProviderStatus::Connected {
                return Err(format!(
                    "Phiên {} cần xác minh lại hoặc đã ngắt kết nối (trạng thái: {}).",
                    provider.display_label(),
                    status.as_str()
                ));
            }
            if let Ok(guard) = sync.last_unready_error.lock()
                && let Some(ref err_msg) = *guard
            {
                return Err(err_msg.clone());
            }

            let Some(win) = self.app.get_webview_window(label) else {
                return Err(format!(
                    "Cửa sổ WebView {} không tồn tại hoặc đã bị đóng.",
                    provider.display_label()
                ));
            };

            // Event-driven readiness with an initial bridge check and gentle fallback nudges
            // so ready/auth signals wake this future immediately via `Notify`.
            let _ = win.eval(
                "if (window.__EAA_BRIDGE__ && typeof window.__EAA_BRIDGE__.detectPageState === 'function') { window.__EAA_BRIDGE__.detectPageState(true); }",
            );

            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                let current_url = win
                    .url()
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| "unknown".to_string());
                tracing::warn!(
                    provider = provider.as_str(),
                    timeout_secs = timeout.as_secs(),
                    current_url = %current_url,
                    "web provider WebView readiness timed out"
                );
                return Err(format!(
                    "WebView {} chưa sẵn sàng sau {}s (URL hiện tại: {current_url}; chưa nhận tín hiệu ready từ bridge).",
                    provider.display_label(),
                    timeout.as_secs()
                ));
            }
            let backoff_ms = match nudge_count {
                0 => 100,
                1 => 200,
                2 => 400,
                3 => 800,
                _ => 1_000,
            };
            let step = remaining.min(Duration::from_millis(backoff_ms));
            nudge_count = nudge_count.saturating_add(1);

            match tokio::time::timeout(step, notified).await {
                Ok(()) => {
                    if sync.ready.load(Ordering::Acquire) {
                        tracing::info!(
                            provider = provider.as_str(),
                            ready_wait_ms = started.elapsed().as_millis() as u64,
                            nudges = nudge_count,
                            "web provider WebView ready"
                        );
                        return Ok(());
                    }
                    // Woken by an auth/unready state transition — re-check immediately on next loop iteration.
                }
                Err(_) => {
                    if tokio::time::Instant::now() >= deadline {
                        let current_url = win
                            .url()
                            .map(|u| u.to_string())
                            .unwrap_or_else(|_| "unknown".to_string());
                        tracing::warn!(
                            provider = provider.as_str(),
                            timeout_secs = timeout.as_secs(),
                            current_url = %current_url,
                            "web provider WebView readiness timed out"
                        );
                        return Err(format!(
                            "WebView {} chưa sẵn sàng sau {}s (URL hiện tại: {current_url}; chưa nhận tín hiệu ready từ bridge).",
                            provider.display_label(),
                            timeout.as_secs()
                        ));
                    }
                }
            }
        }
    }

    fn app_data_dir(&self) -> PathBuf {
        self.runtime.paths().root.clone()
    }

    fn adapter_for(
        &self,
        provider: WebProviderKind,
    ) -> (&WebAdaptersConfig, &WebProviderAdapterConfig) {
        let cfg = self
            .adapters_cache
            .get_or_init(|| load_web_adapters(&self.app_data_dir()));
        let adapter = cfg.providers.get(provider.as_str()).unwrap_or_else(|| {
            bundled_web_adapters()
                .providers
                .get(provider.as_str())
                .expect("bundled default web_adapters.toml must contain all 3 providers")
        });
        (cfg, adapter)
    }

    async fn read_cached_account_async(&self, provider: WebProviderKind) -> CachedWebAccount {
        let idx = provider_index(provider);
        if let Ok(guard) = self.account_cache[idx].lock()
            && let Some(ref cached) = *guard
        {
            return cached.clone();
        }
        let transport = self.clone();
        tokio::task::spawn_blocking(move || transport.read_cached_account(provider))
            .await
            .unwrap_or_else(|_| CachedWebAccount {
                info: WebAccountInfo {
                    provider,
                    status: WebProviderStatus::Disconnected,
                    display_name: Some(provider.display_label().to_string()),
                    last_verified_at: None,
                },
                last_account_url: None,
            })
    }

    async fn read_account_info_async(&self, provider: WebProviderKind) -> WebAccountInfo {
        self.read_cached_account_async(provider).await.info
    }

    async fn persist_status_async(
        &self,
        provider: WebProviderKind,
        status: WebProviderStatus,
        last_verified_at: Option<i64>,
    ) -> Result<WebAccountInfo, String> {
        let transport = self.clone();
        tokio::task::spawn_blocking(move || {
            transport.persist_status(provider, status, last_verified_at)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    fn read_cached_account(&self, provider: WebProviderKind) -> CachedWebAccount {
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
            Ok(Some(rec)) => CachedWebAccount {
                info: WebAccountInfo {
                    provider,
                    status: WebProviderStatus::parse(&rec.status)
                        .unwrap_or(WebProviderStatus::Disconnected),
                    display_name: rec.display_name,
                    last_verified_at: rec.last_verified_at,
                },
                last_account_url: rec.last_account_url,
            },
            _ => CachedWebAccount {
                info: WebAccountInfo {
                    provider,
                    status: WebProviderStatus::Disconnected,
                    display_name: Some(provider.display_label().to_string()),
                    last_verified_at: None,
                },
                last_account_url: None,
            },
        };

        if let Ok(mut guard) = self.account_cache[idx].lock() {
            *guard = Some(fresh.clone());
        }
        fresh
    }

    pub fn read_account_info(&self, provider: WebProviderKind) -> WebAccountInfo {
        self.read_cached_account(provider).info
    }

    fn read_last_account_url(&self, provider: WebProviderKind) -> Option<String> {
        self.read_cached_account(provider).last_account_url
    }

    fn build_account_dto(&self, info: WebAccountInfo) -> WebAccountInfoDto {
        let last_account_url = self.read_last_account_url(info.provider);
        let (_, adapter) = self.adapter_for(info.provider);
        let cache = self.model_cache[provider_index(info.provider)]
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        let mut merged_models: Vec<WebDiscoveredModel> = Vec::new();
        let mut seen_ids = std::collections::HashSet::new();

        // 1. Live-discovered models from the WebView UI come first
        for m in &cache.discovered_models {
            let norm = m.id.trim().to_ascii_lowercase();
            if !norm.is_empty() && seen_ids.insert(norm) {
                merged_models.push(m.clone());
            }
        }
        // 2. Append preset known_models from web_adapters.toml that weren't already discovered
        for km in &adapter.known_models {
            let norm = km.id.trim().to_ascii_lowercase();
            if !norm.is_empty() && seen_ids.insert(norm) {
                let is_active = cache
                    .active_model
                    .as_deref()
                    .is_some_and(|act| act.eq_ignore_ascii_case(&km.label));
                merged_models.push(WebDiscoveredModel {
                    id: km.id.clone(),
                    label: km.label.clone(),
                    model_alias: info.provider.format_model_alias(&km.id),
                    tier: km.tier.clone(),
                    is_active,
                    discovered: false,
                });
            }
        }

        let mut dto = WebAccountInfoDto::from(info);
        dto.active_model = cache.active_model;
        dto.selected_model = cache.selected_model;
        dto.available_models = merged_models;
        dto.last_account_url = last_account_url;
        dto
    }

    pub fn list_all_accounts(&self) -> Vec<WebAccountInfoDto> {
        WebProviderKind::ALL
            .iter()
            .map(|&provider| self.build_account_dto(self.read_account_info(provider)))
            .collect()
    }

    fn update_account_cache(&self, info: &WebAccountInfo) {
        let idx = provider_index(info.provider);
        if let Ok(mut guard) = self.account_cache[idx].lock() {
            let preserved_url = guard.as_ref().and_then(|c| c.last_account_url.clone());
            *guard = Some(CachedWebAccount {
                info: info.clone(),
                last_account_url: preserved_url,
            });
        }
    }

    fn set_cached_account_url(&self, provider: WebProviderKind, last_account_url: Option<String>) {
        let idx = provider_index(provider);
        if let Ok(mut guard) = self.account_cache[idx].lock()
            && let Some(ref mut cached) = *guard
        {
            cached.last_account_url = last_account_url;
        }
    }

    fn persist_account_url(&self, provider: WebProviderKind, raw_url: &str) {
        let (_, adapter) = self.adapter_for(provider);
        let Some(normalized) = normalize_account_base_url(
            provider,
            raw_url,
            &adapter.ready_url_prefixes,
            &adapter.login_url_patterns,
        ) else {
            return;
        };
        if self.read_last_account_url(provider).as_deref() == Some(normalized.as_str()) {
            return;
        }
        match self
            .runtime
            .storage()
            .set_web_provider_account_url(provider.as_str(), Some(&normalized))
        {
            Ok(_) => {
                self.set_cached_account_url(provider, Some(normalized.clone()));
                tracing::info!(
                    provider = provider.as_str(),
                    last_account_url = %normalized,
                    "persisted web provider account base URL"
                );
                let dto = self.build_account_dto(self.read_account_info(provider));
                let _ = self.app.emit(WEB_PROVIDER_STATUS_CHANGED_EVENT, &dto);
            }
            Err(err) => {
                tracing::warn!(
                    provider = provider.as_str(),
                    error = %err,
                    "failed to persist web provider account base URL"
                );
            }
        }
    }

    async fn persist_account_url_async(&self, provider: WebProviderKind, raw_url: String) {
        let transport = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            transport.persist_account_url(provider, &raw_url);
        })
        .await;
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
        let dto = self.build_account_dto(info.clone());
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
        let maybe_req_id = self
            .active_requests_by_provider
            .lock()
            .ok()
            .and_then(|mut active| active.remove(&provider));
        if let Some(req_id) = maybe_req_id {
            let entry_opt = self
                .streams
                .lock()
                .ok()
                .and_then(|mut streams| streams.remove(&req_id));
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
        if self.is_app_quitting() {
            return Err("Ứng dụng đang đóng.".to_string());
        }
        self.provider_sync(provider).touch_activity();
        let label = window_label_for_provider(provider);
        if let Some(existing) = self.app.get_webview_window(label) {
            if show_window {
                let _ = existing.set_skip_taskbar(false);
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

        let prefer_saved_url =
            !use_login_url || self.read_account_info(provider).status == WebProviderStatus::Connected;
        let saved_account_url = if prefer_saved_url {
            self.read_last_account_url(provider).and_then(|u| {
                normalize_account_base_url(
                    provider,
                    &u,
                    &adapter.ready_url_prefixes,
                    &adapter.login_url_patterns,
                )
            })
        } else {
            None
        };
        let target_url_str = if prefer_saved_url {
            saved_account_url
                .as_deref()
                .unwrap_or(adapter.chat_url.as_str())
        } else {
            adapter.login_url.as_str()
        };
        let target_url = Url::parse(target_url_str)
            .map_err(|e| format!("URL không hợp lệ `{target_url_str}`: {e}"))?;
        let init_script = build_initialization_script(provider, adapter);
        let effective_browser_args = adapter
            .additional_browser_args
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_ANTI_THROTTLE_BROWSER_ARGS);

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

        let mut builder = WebviewWindowBuilder::new(&self.app, label, WebviewUrl::External(target_url))
            .title(format!("Đăng nhập {}", adapter.display_name))
            .inner_size(1024.0, 768.0)
            .center()
            .visible(show_window)
            .focused(show_window)
            .skip_taskbar(!show_window)
            .data_directory(profile_dir)
            .initialization_script(&init_script);
        #[cfg(target_os = "windows")]
        {
            builder = builder.additional_browser_args(effective_browser_args);
        }
        if let Some(ua) = adapter
            .user_agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            builder = builder.user_agent(ua);
        }

        if self.is_app_quitting() {
            return Err("Ứng dụng đang đóng.".to_string());
        }
        let window = builder
            .on_navigation(move |nav_url| {
                let url_str = nav_url.as_str();
                if let Some(win) = app_for_nav.get_webview_window(&label_owned) {
                    let is_hidden = !win.is_visible().unwrap_or(true);
                    let looks_like_auth_gate = is_auth_gate_url(url_str, &login_patterns);

                    if is_hidden && looks_like_auth_gate {
                        let sanitized_url = sanitize_auth_url(url_str);
                        let auth_reason =
                            format_sanitized_auth_reason("nav_auth_gate", Some(&sanitized_url));
                        tracing::warn!(
                            provider = provider.as_str(),
                            url = %sanitized_url,
                            auth_reason = %auth_reason,
                            "hidden web provider redirected to login/consent/CAPTCHA; surfacing window"
                        );
                        let (preserved_name, preserved_url) = if let Ok(mut guard) =
                            account_cache_for_nav[provider_index(provider)].lock()
                        {
                            let prev_name = guard
                                .as_ref()
                                .and_then(|c| c.info.display_name.clone())
                                .or_else(|| Some(provider.display_label().to_string()));
                            let prev_url = guard.as_ref().and_then(|c| c.last_account_url.clone());
                            *guard = Some(CachedWebAccount {
                                info: WebAccountInfo {
                                    provider,
                                    status: WebProviderStatus::RequiresAttention,
                                    display_name: prev_name.clone(),
                                    last_verified_at: None,
                                },
                                last_account_url: prev_url.clone(),
                            });
                            (prev_name, prev_url)
                        } else {
                            (Some(provider.display_label().to_string()), None)
                        };
                        let sync = &syncs_for_nav[provider_index(provider)];
                        sync.ready.store(false, Ordering::Release);
                        if let Ok(mut reason_guard) = sync.last_auth_reason.lock() {
                            *reason_guard = Some(auth_reason.clone());
                        }
                        if let Ok(mut err_guard) = sync.last_unready_error.lock() {
                            *err_guard = Some(format!(
                                "Phiên {} chuyển hướng tới trang xác minh/đăng nhập ({sanitized_url}; {auth_reason}).",
                                provider.display_label()
                            ));
                        }
                        sync.notify.notify_waiters();
                        let _ = win.set_skip_taskbar(false);
                        let _ = win.show();
                        let _ = win.set_focus();
                        let dto = WebAccountInfoDto {
                            provider: provider.as_str().to_string(),
                            status: WebProviderStatus::RequiresAttention.as_str().to_string(),
                            display_name: preserved_name,
                            last_verified_at: None,
                            model_alias: provider.model_alias().to_string(),
                            active_model: None,
                            selected_model: None,
                            available_models: Vec::new(),
                            last_account_url: preserved_url,
                        };
                        let _ = app_for_nav.emit(WEB_PROVIDER_STATUS_CHANGED_EVENT, &dto);
                        let _ = app_for_nav.emit(
                            WEB_PROVIDER_ATTENTION_NEEDED_EVENT,
                            &WebProviderAttentionEvent {
                                provider: provider.as_str().to_string(),
                                reason: "session_expired_or_captcha".to_string(),
                                message: format!(
                                    "Phiên {} cần xác minh lại (đăng nhập hoặc CAPTCHA; {auth_reason}).",
                                    provider.display_label()
                                ),
                            },
                        );

                        let runtime_clone = Arc::clone(&runtime_for_nav);
                        let streams_clone = Arc::clone(&streams_for_nav);
                        let active_clone = Arc::clone(&active_for_nav);
                        tauri::async_runtime::spawn(async move {
                            let _ = tokio::task::spawn_blocking(move || {
                                let _ = runtime_clone.storage().set_web_provider_status(
                                    provider.as_str(),
                                    WebProviderStatus::RequiresAttention.as_str(),
                                    None,
                                );
                            })
                            .await;
                            let req_id = active_clone
                                .lock()
                                .ok()
                                .and_then(|mut active| active.remove(&provider));
                            if let Some(rid) = req_id {
                                let entry_opt = streams_clone
                                    .lock()
                                    .ok()
                                    .and_then(|mut map| map.remove(&rid));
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
                // Allow ONLY allowlisted OAuth/SSO popups natively via WebView2/WKWebView
                // so they share the isolated `data_directory` cookies/session and preserve
                // `window.opener` for OAuth postMessage callbacks. Deny all other popups.
                decide_oauth_popup_response(provider, &url, &allowed_oauth_hosts)
            })
            .build()
            .map_err(|e| format!("Không thể khởi tạo cửa sổ WebView `{label}`: {e}"))?;

        // Keep connected webviews warm in background if user clicks the window close button
        // while the main application window remains open.
        let app_for_close = self.app.clone();
        let account_cache_for_close = Arc::clone(&self.account_cache);
        let runtime_for_close = Arc::clone(&self.runtime);
        let label_for_close = label.to_string();
        window.on_window_event(move |event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let app_quitting = app_for_close
                    .try_state::<Arc<crate::AppShutdownState>>()
                    .is_some_and(|state| state.is_quitting());
                if app_quitting {
                    return;
                }
                let cached_status = account_cache_for_close[provider_index(provider)]
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|cached| cached.info.status));
                let status = cached_status.unwrap_or_else(|| {
                    runtime_for_close
                        .storage()
                        .get_web_provider_account(provider.as_str())
                        .ok()
                        .flatten()
                        .and_then(|r| WebProviderStatus::parse(&r.status))
                        .unwrap_or(WebProviderStatus::Disconnected)
                });
                let connected = status == WebProviderStatus::Connected;
                if should_hide_instead_of_close(&label_for_close, app_quitting, connected) {
                    api.prevent_close();
                    if let Some(win) = app_for_close.get_webview_window(&label_for_close) {
                        let _ = win.set_skip_taskbar(true);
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
        let _ = win.set_skip_taskbar(false);
        let _ = win.show();
        let _ = win.set_focus();
        Ok(self.build_account_dto(next_info))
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
            // Trigger page-state & model detection BEFORE hiding so WebView2 layout is active.
            let _ = win.eval(
                "if (window.__EAA_BRIDGE__) { if (typeof window.__EAA_BRIDGE__.detectPageState === 'function') window.__EAA_BRIDGE__.detectPageState(true); if (typeof window.__EAA_BRIDGE__.discoverModels === 'function') window.__EAA_BRIDGE__.discoverModels(false); }",
            );
            // If the window is already on a non-login ready URL, mark ready immediately so the
            // first prompt doesn't stall waiting for a hidden-window DOM callback.
            if let Ok(url) = win.url() {
                let (_, adapter) = self.adapter_for(provider);
                let url_str = url.as_str();
                let on_login = is_auth_gate_url(url_str, &adapter.login_url_patterns);
                let on_ready = adapter
                    .ready_url_prefixes
                    .iter()
                    .any(|p| url_str.starts_with(p));
                if on_ready && !on_login {
                    self.persist_account_url(provider, url_str);
                    self.set_provider_ready(provider, true);
                    let reset_count = self.runtime.reset_web_route_circuit(provider.as_str());
                    if reset_count > 0 {
                        tracing::info!(
                            provider = provider.as_str(),
                            reset_count,
                            "reset gateway circuit breaker after web provider became ready"
                        );
                    }
                }
            }
            let _ = win.set_skip_taskbar(true);
            let _ = win.hide();
        } else {
            let _ = self.ensure_webview_window(provider, false, false);
        }
        if let Some(popup) = self
            .app
            .get_webview_window(oauth_popup_label_for_provider(provider))
        {
            let _ = popup.close();
        }
        Ok(self.build_account_dto(info))
    }

    pub async fn discover_models(
        &self,
        provider: WebProviderKind,
    ) -> Result<WebAccountInfoDto, String> {
        let account = self.read_account_info_async(provider).await;
        if account.status != WebProviderStatus::Connected {
            return Ok(self.build_account_dto(account));
        }

        let label = window_label_for_provider(provider);
        let win = if let Some(existing) = self.app.get_webview_window(label) {
            existing
        } else {
            let transport_clone = self.clone();
            tokio::task::spawn_blocking(move || {
                transport_clone.ensure_webview_window(provider, false, false)
            })
            .await
            .map_err(|e| format!("Lỗi khởi tạo WebView để quét model: {e}"))??
        };

        let _ = self.wait_until_ready(provider, Duration::from_secs(8)).await;
        let notified = self.provider_sync(provider).models_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let _ = win.eval(
            "if (window.__EAA_BRIDGE__ && typeof window.__EAA_BRIDGE__.discoverModels === 'function') { window.__EAA_BRIDGE__.discoverModels(true); }",
        );
        // Wait for the bridge `models_discovered` event instead of a fixed sleep.
        let _ = tokio::time::timeout(Duration::from_millis(2_500), notified).await;
        Ok(self.build_account_dto(self.read_account_info_async(provider).await))
    }

    pub async fn select_model(
        &self,
        provider: WebProviderKind,
        model_id_or_alias: String,
    ) -> Result<WebAccountInfoDto, String> {
        let variant = WebProviderKind::extract_model_variant(&model_id_or_alias).or_else(|| {
            let trimmed = model_id_or_alias.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("default")
                || trimmed.eq_ignore_ascii_case(provider.model_alias())
            {
                None
            } else {
                Some(trimmed.to_string())
            }
        });

        let selected_alias = variant
            .as_deref()
            .map(|v| provider.format_model_alias(v))
            .unwrap_or_else(|| provider.model_alias().to_string());

        if let Ok(mut guard) = self.model_cache[provider_index(provider)].lock() {
            guard.selected_model = Some(selected_alias.clone());
        }

        // Persist the selected variant to runtime config off the async worker thread so
        // gateway routing & subsequent restarts honor the chosen web model variant.
        let runtime_for_cfg = Arc::clone(&self.runtime);
        let selected_alias_for_cfg = selected_alias.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = runtime_for_cfg.update_config(|c| {
                let alias = provider.model_alias();
                let provider_str = provider.as_str();
                let is_primary_provider = c
                    .gateway
                    .primary_route
                    .as_deref()
                    .is_some_and(|p| WebProviderKind::parse(p) == Some(provider))
                    || WebProviderKind::parse(&c.llm.provider) == Some(provider)
                    || WebProviderKind::from_model_alias(&c.llm.model) == Some(provider);
                if is_primary_provider {
                    c.llm.provider = provider_str.to_string();
                    c.llm.model = selected_alias_for_cfg.clone();
                }
                if let Some(route) = c.gateway.routes.iter_mut().find(|r| {
                    r.id.eq_ignore_ascii_case(alias)
                        || WebProviderKind::parse(&r.provider) == Some(provider)
                        || WebProviderKind::from_model_alias(&r.model) == Some(provider)
                }) {
                    route.provider = provider_str.to_string();
                    route.model = selected_alias_for_cfg.clone();
                }
            });
        })
        .await;

        if let Some(ref target) = variant
            && let Some(win) = self
                .app
                .get_webview_window(window_label_for_provider(provider))
        {
            let notified = self.provider_sync(provider).models_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let target_json =
                serde_json::to_string(target).unwrap_or_else(|_| "\"\"".to_string());
            let _ = win.eval(&format!(
                "if (window.__EAA_BRIDGE__ && typeof window.__EAA_BRIDGE__.selectModel === 'function') {{ window.__EAA_BRIDGE__.selectModel({target_json}); }}"
            ));
            let _ = tokio::time::timeout(Duration::from_millis(1_500), notified).await;
        } else {
            self.prewarm_provider(provider).await;
        }

        let dto = self.build_account_dto(self.read_account_info_async(provider).await);
        let _ = self.app.emit(WEB_PROVIDER_STATUS_CHANGED_EVENT, &dto);
        Ok(dto)
    }

    pub async fn disconnect_provider(
        &self,
        provider: WebProviderKind,
    ) -> Result<WebAccountInfoDto, String> {
        // Cancel any active stream
        self.fail_active_request_auth_required(provider).await;
        let sync = self.provider_sync(provider);
        sync.ready.store(false, Ordering::Release);
        sync.clear_auth_and_unready_state();
        sync.clear_auto_recovery();
        sync.notify.notify_waiters();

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

        // Delete isolated profile directory off the async runtime thread
        // (retry briefly on Windows while WebView2 releases locks).
        let profile_dir = profile_dir_for_provider(&self.app_data_dir(), provider);
        for attempt in 0..5 {
            let dir_clone = profile_dir.clone();
            let remove_res = tokio::task::spawn_blocking(move || {
                if !dir_clone.exists() {
                    Ok(())
                } else {
                    fs::remove_dir_all(&dir_clone)
                }
            })
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))
            .and_then(|res| res);
            match remove_res {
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

        let runtime_for_reset = Arc::clone(&self.runtime);
        tokio::task::spawn_blocking(move || {
            runtime_for_reset
                .storage()
                .reset_web_provider_account(provider.as_str())
                .map_err(|e| e.to_string())
        })
        .await
        .map_err(|e| e.to_string())??;
        let info = WebAccountInfo {
            provider,
            status: WebProviderStatus::Disconnected,
            display_name: Some(provider.display_label().to_string()),
            last_verified_at: None,
        };
        if let Ok(mut guard) = self.account_cache[provider_index(provider)].lock() {
            *guard = Some(CachedWebAccount {
                info: info.clone(),
                last_account_url: None,
            });
        }
        if let Ok(mut guard) = self.model_cache[provider_index(provider)].lock() {
            *guard = ProviderModelCache::default();
        }
        let dto = self.build_account_dto(info);
        let _ = self.app.emit(WEB_PROVIDER_STATUS_CHANGED_EVENT, &dto);
        Ok(dto)
    }

    pub async fn recover_provider_webview(
        &self,
        provider: WebProviderKind,
        reason: &str,
    ) -> Result<bool, String> {
        let status = self.read_account_info_async(provider).await.status;
        if status != WebProviderStatus::Connected {
            tracing::warn!(
                provider = provider.as_str(),
                status = status.as_str(),
                reason,
                "skipping WebView recovery because provider is not connected"
            );
            return Ok(false);
        }

        tracing::warn!(
            provider = provider.as_str(),
            reason,
            "recovering provider WebView window"
        );

        let label = window_label_for_provider(provider);
        if let Some(win) = self.app.get_webview_window(label) {
            let _ = win.destroy();
        }

        let sync = self.provider_sync(provider);
        sync.ready.store(false, Ordering::Release);
        sync.clear_auth_and_unready_state();
        sync.notify.notify_waiters();

        tokio::time::sleep(Duration::from_millis(250)).await;

        let transport_clone = self.clone();
        tokio::task::spawn_blocking(move || {
            transport_clone.ensure_webview_window(provider, false, false)
        })
        .await
        .map_err(|e| format!("Lỗi khởi tạo lại cửa sổ WebView: {e}"))??;

        let ready_timeout = self.configured_ready_timeout(provider);
        match self.wait_until_ready(provider, ready_timeout).await {
            Ok(()) => {
                tracing::info!(
                    provider = provider.as_str(),
                    reason,
                    "provider WebView recovered and ready (circuit breaker unchanged until real token arrives)"
                );
                Ok(true)
            }
            Err(err) => {
                tracing::warn!(
                    provider = provider.as_str(),
                    reason,
                    error = %err,
                    "provider WebView recovery did not reach ready state"
                );
                Ok(false)
            }
        }
    }

    pub async fn handle_stream_chunk(
        &self,
        request_id: String,
        delta: String,
        is_done: bool,
        error: Option<String>,
        heartbeat: Option<bool>,
        replace: Option<bool>,
    ) {
        if let Some(err_msg) = error.as_deref().filter(|s| !s.trim().is_empty())
            && matches!(classify_stream_error_event(err_msg), WebStreamEvent::AuthRequired)
        {
            let provider_opt = self
                .active_requests_by_provider
                .lock()
                .ok()
                .and_then(|active| {
                    active
                        .iter()
                        .find_map(|(&p, rid)| (rid == &request_id).then_some(p))
                });
            let auth_reason = format_sanitized_auth_reason(
                extract_stream_auth_reason_tag(err_msg),
                Some(err_msg),
            );
            tracing::warn!(
                provider = provider_opt.map(|p| p.as_str()).unwrap_or("unknown"),
                request_id = %request_id,
                auth_reason = %auth_reason,
                "web provider stream returned auth-required error"
            );
            if let Some(provider) = provider_opt {
                self.set_provider_auth_reason(provider, auth_reason);
            }
        } else if !delta.is_empty() && error.as_deref().is_none_or(|s| s.trim().is_empty()) {
            let provider_opt = self
                .active_requests_by_provider
                .lock()
                .ok()
                .and_then(|active| {
                    active
                        .iter()
                        .find_map(|(&p, rid)| (rid == &request_id).then_some(p))
                });
            if let Some(provider) = provider_opt {
                self.provider_sync(provider).clear_auto_recovery();
            }
        }
        process_stream_chunk(
            &self.streams,
            &self.active_requests_by_provider,
            request_id,
            delta,
            is_done,
            error,
            heartbeat,
            replace,
        )
        .await;
        if let Ok(active) = self.active_requests_by_provider.lock() {
            for &provider in active.keys() {
                self.provider_sync(provider).touch_activity();
            }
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
                let current = self.read_account_info_async(provider).await;
                let was_connected = current.status == WebProviderStatus::Connected;
                if let Some(raw_url) = detail.clone() {
                    self.persist_account_url_async(provider, raw_url).await;
                }
                if !was_connected {
                    let now = Utc::now().timestamp();
                    if let Err(err) = self
                        .persist_status_async(provider, WebProviderStatus::Connected, Some(now))
                        .await
                    {
                        tracing::warn!(provider = provider.as_str(), error = %err, "failed to persist Connected status");
                    }
                    if let Some(win) = self
                        .app
                        .get_webview_window(window_label_for_provider(provider))
                    {
                        let _ = win.set_skip_taskbar(true);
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
                if !was_connected {
                    let allowed_count =
                        self.runtime.allow_web_route_half_open_probe(provider.as_str());
                    if allowed_count > 0 {
                        tracing::info!(
                            provider = provider.as_str(),
                            allowed_count,
                            "allowed single half-open probe after web provider reconnected"
                        );
                    }
                }
            }
            "attention_needed" | "login_required" => {
                let fallback_reason = if event.eq_ignore_ascii_case("attention_needed") {
                    "captcha_or_cloudflare"
                } else {
                    "session_expired"
                };
                let reason = detail
                    .as_deref()
                    .and_then(extract_embedded_auth_reason_tag)
                    .unwrap_or(fallback_reason);
                let auth_reason = format_sanitized_auth_reason(reason, detail.as_deref());
                let err_detail = format!(
                    "Phiên {} cần xác minh lại để tiếp tục ({auth_reason}).",
                    provider.display_label()
                );
                self.set_provider_auth_reason(provider, auth_reason.clone());
                self.set_provider_unready_error(provider, err_detail.clone());
                let current = self.read_account_info_async(provider).await;
                let has_active_request = self
                    .active_requests_by_provider
                    .lock()
                    .ok()
                    .is_some_and(|active| active.contains_key(&provider));
                tracing::warn!(
                    provider = provider.as_str(),
                    event = %event,
                    status = current.status.as_str(),
                    has_active_request,
                    auth_reason = %auth_reason,
                    "web bridge reported attention/login required event"
                );
                if current.status == WebProviderStatus::Connected || has_active_request {
                    let _ = self
                        .persist_status_async(provider, WebProviderStatus::RequiresAttention, None)
                        .await;
                    if let Some(win) = self
                        .app
                        .get_webview_window(window_label_for_provider(provider))
                    {
                        let _ = win.set_skip_taskbar(false);
                        let _ = win.show();
                        let _ = win.set_focus();
                    }
                    self.emit_attention_needed(provider, reason, &err_detail);
                    self.fail_active_request_auth_required(provider).await;
                }
            }
            "models_discovered" | "model_selected" => {
                let mut changed = false;
                if let Some(raw_json) = detail.as_deref()
                    && let Ok(parsed) =
                        serde_json::from_str::<DiscoveredModelsEventPayload>(raw_json)
                {
                    let (_, adapter) = self.adapter_for(provider);
                    if let Ok(mut guard) = self.model_cache[provider_index(provider)].lock() {
                        if let Some(act) = parsed
                            .active_model
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            && guard.active_model.as_deref() != Some(act)
                        {
                            guard.active_model = Some(act.to_string());
                            changed = true;
                        }
                        if !parsed.models.is_empty() {
                            let next_models: Vec<WebDiscoveredModel> = parsed
                                .models
                                .into_iter()
                                .filter(|m| !m.id.trim().is_empty() && !m.label.trim().is_empty())
                                .map(|m| {
                                    let tier = adapter
                                        .known_models
                                        .iter()
                                        .find(|km| {
                                            km.id.eq_ignore_ascii_case(&m.id)
                                                || km.label.eq_ignore_ascii_case(&m.label)
                                        })
                                        .and_then(|km| km.tier.clone());
                                    WebDiscoveredModel {
                                        model_alias: provider.format_model_alias(&m.id),
                                        id: m.id,
                                        label: m.label,
                                        tier,
                                        is_active: m.is_active,
                                        discovered: true,
                                    }
                                })
                                .collect();
                            if guard.discovered_models != next_models {
                                guard.discovered_models = next_models;
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        let dto =
                            self.build_account_dto(self.read_account_info_async(provider).await);
                        let _ = self.app.emit(WEB_PROVIDER_STATUS_CHANGED_EVENT, &dto);
                    }
                }
                self.provider_sync(provider).models_notify.notify_waiters();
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
        self.send_prompt_with_model(provider, request_id, prompt, is_new_chat, None)
            .await
    }

    async fn send_prompt_with_model(
        &self,
        provider: WebProviderKind,
        request_id: &str,
        prompt: &str,
        is_new_chat: bool,
        model_variant: Option<&str>,
    ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>> {
        let account = self.read_account_info_async(provider).await;
        if account.status != WebProviderStatus::Connected {
            let reason = self
                .provider_sync(provider)
                .last_auth_reason
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .or_else(|| {
                    self.provider_sync(provider)
                        .last_unready_error
                        .lock()
                        .ok()
                        .and_then(|g| g.clone())
                });
            return Err(GatewayError::AuthenticationRequired {
                provider: provider.as_str().to_string(),
                message: format_not_connected_auth_message(
                    provider,
                    account.status,
                    reason.as_deref(),
                ),
            });
        }

        // Guard single-in-flight per provider tab cleanly across transport callers using
        // the dedicated queue-wait timeout so queued turns never starve behind an active turn.
        let sem = Arc::clone(&self.provider_sync(provider).tab_sem);
        let queue_timeout_secs = llm_gateway::DEFAULT_WEB_QUEUE_WAIT_TIMEOUT_SECS;
        let permit = tokio::time::timeout(
            Duration::from_secs(queue_timeout_secs),
            sem.acquire_owned(),
        )
        .await
        .map_err(|_| GatewayError::Timeout {
            provider: provider.as_str().to_string(),
            timeout_secs: queue_timeout_secs,
        })?
        .map_err(|_| GatewayError::Api {
            provider: provider.as_str().to_string(),
            status: 500,
            body: "WebView tab semaphore closed".to_string(),
        })?;

        let label = window_label_for_provider(provider);
        self.provider_sync(provider).touch_activity();
        let mut win = if let Some(existing) = self.app.get_webview_window(label) {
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
        // honoring the configured route/LLM timeout and fast-failing on auth/unready errors.
        let ready_timeout = self.configured_ready_timeout(provider);
        if let Err(msg) = self.wait_until_ready(provider, ready_timeout).await {
            let status = self.read_account_info_async(provider).await.status;
            let has_unready_err = self
                .provider_sync(provider)
                .last_unready_error
                .lock()
                .ok()
                .is_some_and(|g| g.is_some());
            if status != WebProviderStatus::Connected || has_unready_err {
                return Err(GatewayError::AuthenticationRequired {
                    provider: provider.as_str().to_string(),
                    message: msg,
                });
            }
            tracing::warn!(
                provider = provider.as_str(),
                reason = %msg,
                "initial wait_until_ready timed out while connected; attempting one-shot WebView recovery"
            );
            self.provider_sync(provider).record_auto_recovery();
            match self.recover_provider_webview(provider, &msg).await {
                Ok(true) => {
                    win = self
                        .app
                        .get_webview_window(label)
                        .ok_or_else(|| GatewayError::Api {
                            provider: provider.as_str().to_string(),
                            status: 500,
                            body: format!(
                                "Cửa sổ WebView {} không tồn tại sau khi kết nối lại.",
                                provider.display_label()
                            ),
                        })?;
                }
                Ok(false) => {
                    return Err(ready_recovery_exhausted_error(
                        provider,
                        ready_timeout.as_secs(),
                    ));
                }
                Err(recover_err) => {
                    tracing::warn!(
                        provider = provider.as_str(),
                        error = %recover_err,
                        "one-shot WebView recovery errored after wait_until_ready timeout"
                    );
                    return Err(ready_recovery_exhausted_error(
                        provider,
                        ready_timeout.as_secs(),
                    ));
                }
            }
        }

        let (tx, rx) = mpsc::channel(128);
        let tx_drop_watch = tx.clone();
        if let Ok(mut streams) = self.streams.lock() {
            streams.insert(
                request_id.to_string(),
                StreamEntry {
                    tx,
                    _permit: permit,
                },
            );
        }
        if let Ok(mut active) = self.active_requests_by_provider.lock() {
            active.insert(provider, request_id.to_string());
        }

        // Release tab permit automatically and abort the in-flight JS stream if the consumer
        // drops `rx` (e.g. on timeout/cancel).
        let streams_for_drop = Arc::clone(&self.streams);
        let active_for_drop = Arc::clone(&self.active_requests_by_provider);
        let app_for_drop = self.app.clone();
        let label_for_drop = label.to_string();
        let req_id_for_drop = request_id.to_string();
        tauri::async_runtime::spawn(async move {
            tx_drop_watch.closed().await;
            let removed = streams_for_drop
                .lock()
                .ok()
                .is_some_and(|mut streams| streams.remove(&req_id_for_drop).is_some());
            if removed {
                if let Ok(mut active) = active_for_drop.lock() {
                    active.retain(|_, rid| rid != &req_id_for_drop);
                }
                if let Some(win) = app_for_drop.get_webview_window(&label_for_drop) {
                    let req_json = serde_json::to_string(&req_id_for_drop)
                        .unwrap_or_else(|_| "\"\"".to_string());
                    let _ = win.eval(&format!(
                        "if (window.__EAA_BRIDGE__ && typeof window.__EAA_BRIDGE__.abortRequest === 'function') {{ window.__EAA_BRIDGE__.abortRequest({req_json}); }}"
                    ));
                }
            }
        });

        let effective_variant: Option<String> = model_variant
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"))
            .map(str::to_string)
            .or_else(|| {
                self.model_cache[provider_index(provider)]
                    .lock()
                    .ok()
                    .and_then(|g| {
                        g.selected_model
                            .as_deref()
                            .and_then(WebProviderKind::extract_model_variant)
                    })
            });

        let eval_script = build_send_prompt_eval_script(
            request_id,
            prompt,
            is_new_chat,
            effective_variant.as_deref(),
        );

        if let Err(err) = win.eval(&eval_script) {
            if let Ok(mut streams) = self.streams.lock() {
                streams.remove(request_id);
            }
            if let Ok(mut active) = self.active_requests_by_provider.lock() {
                active.retain(|_, rid| rid != request_id);
            }
            return Err(GatewayError::Api {
                provider: provider.as_str().to_string(),
                status: 500,
                body: format!("Không thể gửi prompt tới WebView: {err}"),
            });
        }

        Ok(rx)
    }

    async fn recover_session(&self, provider: WebProviderKind, reason: &str) -> bool {
        let sync = self.provider_sync(provider);
        if sync.is_in_auto_recovery_cooldown() {
            tracing::warn!(
                provider = provider.as_str(),
                reason,
                "recover_session skipped: transport already attempted auto-recovery within cooldown without receiving a real token"
            );
            return false;
        }
        let sem = Arc::clone(&sync.tab_sem);
        let _permit = match tokio::time::timeout(Duration::from_secs(5), sem.acquire_owned()).await {
            Ok(Ok(permit)) => permit,
            Ok(Err(_)) => {
                tracing::warn!(
                    provider = provider.as_str(),
                    reason,
                    "recover_session aborted: tab semaphore closed"
                );
                return false;
            }
            Err(_) => {
                tracing::warn!(
                    provider = provider.as_str(),
                    reason,
                    "recover_session aborted: timed out waiting 5s for tab semaphore"
                );
                return false;
            }
        };
        match self.recover_provider_webview(provider, reason).await {
            Ok(recovered) => recovered,
            Err(err) => {
                tracing::warn!(
                    provider = provider.as_str(),
                    reason,
                    error = %err,
                    "recover_provider_webview failed during recover_session"
                );
                false
            }
        }
    }

    async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
        self.read_account_info_async(provider).await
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
pub async fn get_all_web_providers_status(
    transport: State<'_, SharedWebTransport>,
) -> Result<Vec<WebAccountInfoDto>, String> {
    let transport_arc = Arc::clone(transport.inner());
    tokio::task::spawn_blocking(move || transport_arc.list_all_accounts())
        .await
        .map_err(|e| format!("Lỗi đọc trạng thái tài khoản Web: {e}"))
}

#[tauri::command]
pub async fn discover_web_provider_models(
    transport: State<'_, SharedWebTransport>,
    provider: String,
) -> Result<WebAccountInfoDto, String> {
    let kind = parse_web_provider(&provider)?;
    transport.discover_models(kind).await
}

#[tauri::command]
pub async fn select_web_provider_model(
    transport: State<'_, SharedWebTransport>,
    provider: String,
    model: String,
) -> Result<WebAccountInfoDto, String> {
    let kind = parse_web_provider(&provider)?;
    transport.select_model(kind, model).await
}

#[tauri::command]
pub async fn recover_web_provider_session(
    transport: State<'_, SharedWebTransport>,
    provider: String,
) -> Result<WebAccountInfoDto, String> {
    let kind = parse_web_provider(&provider)?;
    let recovered = transport
        .recover_provider_webview(kind, "manual_reconnect")
        .await?;
    if recovered {
        let allowed_count = transport
            .runtime
            .allow_web_route_half_open_probe(kind.as_str());
        if allowed_count > 0 {
            tracing::info!(
                provider = kind.as_str(),
                allowed_count,
                "allowed single half-open probe after manual WebView reconnect"
            );
        }
    }
    let dto = transport.build_account_dto(transport.read_account_info_async(kind).await);
    let _ = transport.app.emit(WEB_PROVIDER_STATUS_CHANGED_EVENT, &dto);
    if !recovered {
        return Err(format!(
            "Không thể kết nối lại WebView {} (chưa sẵn sàng sau khi tải lại).",
            kind.display_label()
        ));
    }
    Ok(dto)
}

#[tauri::command]
pub async fn on_web_stream_chunk(
    transport: State<'_, SharedWebTransport>,
    request_id: String,
    delta: String,
    is_done: bool,
    error: Option<String>,
    heartbeat: Option<bool>,
    replace: Option<bool>,
) -> Result<(), String> {
    transport
        .handle_stream_chunk(request_id, delta, is_done, error, heartbeat, replace)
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
    let kind = match parse_web_provider(&provider) {
        Ok(k) => k,
        Err(err) => {
            tracing::warn!(
                provider = %provider,
                event = %event,
                error = %err,
                "rejected web bridge event for unknown provider"
            );
            return Err(err);
        }
    };
    transport.handle_bridge_event(kind, event, detail).await;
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
            assert!(!p.model_picker_selectors.is_empty());
            assert!(!p.known_models.is_empty());
            assert_eq!(p.max_inline_chars, 32_000);
        }
        let gemini_models: Vec<&str> = cfg.providers["gemini_web"]
            .known_models
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert!(gemini_models.contains(&"4-neon"));
        assert!(gemini_models.contains(&"4-hydrogen"));
        assert!(gemini_models.contains(&"4-carbon"));
    }

    #[test]
    fn load_web_adapters_hot_loads_override_and_falls_back_on_invalid_toml() {
        let tmp = tempfile::tempdir().expect("tempdir");
        // Default fallback when file does not exist
        let def = load_web_adapters(tmp.path());
        assert_eq!(def.providers["chatgpt_web"].max_inline_chars, 32_000);

        // Hot-reload valid override
        let custom_toml = DEFAULT_WEB_ADAPTERS_TOML
            .replace("max_inline_chars = 32000", "max_inline_chars = 40000");
        fs::write(tmp.path().join("web_adapters.toml"), custom_toml).expect("write override");
        let loaded = load_web_adapters(tmp.path());
        assert_eq!(loaded.providers["chatgpt_web"].max_inline_chars, 40_000);

        // Fallback on malformed override
        fs::write(tmp.path().join("web_adapters.toml"), "invalid = [toml").expect("write invalid");
        let recovered = load_web_adapters(tmp.path());
        assert_eq!(recovered.providers["chatgpt_web"].max_inline_chars, 32_000);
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
        assert!(matches!(
            decide_oauth_popup_response::<tauri::Wry>(
                WebProviderKind::GeminiWeb,
                &Url::parse("https://accounts.google.com/o/oauth2/auth").unwrap(),
                &allowed
            ),
            NewWindowResponse::Allow
        ));
        assert!(matches!(
            decide_oauth_popup_response::<tauri::Wry>(
                WebProviderKind::GeminiWeb,
                &Url::parse("https://evil.example.com/phish").unwrap(),
                &allowed
            ),
            NewWindowResponse::Deny
        ));
    }

    #[test]
    fn bundled_gemini_enables_file_upload_keep_awake_and_vi_selectors() {
        let cfg = toml::from_str::<WebAdaptersConfig>(DEFAULT_WEB_ADAPTERS_TOML)
            .expect("bundled web_adapters.toml must parse");
        let gemini = &cfg.providers["gemini_web"];
        assert!(gemini.supports_file_upload);
        assert!(gemini.keep_awake_when_hidden);
        let browser_args = gemini
            .additional_browser_args
            .as_deref()
            .expect("gemini_web must specify additional_browser_args");
        assert!(browser_args.contains("--disable-background-timer-throttling"));
        assert!(browser_args.contains("CalculateNativeWinOcclusion"));
        assert!(
            gemini.send_button_selectors.iter().any(|s| s.contains("Send"))
                && gemini.send_button_selectors.iter().any(|s| s.contains("Gửi"))
        );
        assert!(
            gemini.new_chat_selectors.iter().any(|s| s.contains("New chat"))
                && gemini
                    .new_chat_selectors
                    .iter()
                    .any(|s| s.contains("Cuộc trò chuyện mới"))
        );
        assert!(
            gemini
                .model_picker_selectors
                .iter()
                .any(|s| s.contains("Chọn mô hình"))
        );
        assert!(cfg.providers["chatgpt_web"].supports_file_upload);
        assert!(cfg.providers["claude_web"].supports_file_upload);
    }

    #[test]
    fn normalize_account_base_url_handles_multi_account_and_rejects_auth_gates() {
        let gemini_ready = vec![
            "https://gemini.google.com/app".to_string(),
            "https://gemini.google.com/u/".to_string(),
        ];
        let gemini_login = vec![
            "accounts.google.com".to_string(),
            "servicelogin".to_string(),
            "signin".to_string(),
        ];
        assert_eq!(
            normalize_account_base_url(
                WebProviderKind::GeminiWeb,
                "https://gemini.google.com/app",
                &gemini_ready,
                &gemini_login,
            )
            .as_deref(),
            Some("https://gemini.google.com/app")
        );
        assert_eq!(
            normalize_account_base_url(
                WebProviderKind::GeminiWeb,
                "https://gemini.google.com/app/xyz123",
                &gemini_ready,
                &gemini_login,
            )
            .as_deref(),
            Some("https://gemini.google.com/app")
        );
        assert_eq!(
            normalize_account_base_url(
                WebProviderKind::GeminiWeb,
                "https://gemini.google.com/u/1/app/xyz?hl=vi#top",
                &gemini_ready,
                &gemini_login,
            )
            .as_deref(),
            Some("https://gemini.google.com/u/1/app")
        );
        assert_eq!(
            normalize_account_base_url(
                WebProviderKind::GeminiWeb,
                "https://accounts.google.com/v3/signin/identifier",
                &gemini_ready,
                &gemini_login,
            ),
            None
        );
        assert_eq!(
            normalize_account_base_url(
                WebProviderKind::GeminiWeb,
                "https://consent.google.com/m?continue=https://gemini.google.com/app",
                &gemini_ready,
                &gemini_login,
            ),
            None
        );
        assert_eq!(
            normalize_account_base_url(
                WebProviderKind::GeminiWeb,
                "http://gemini.google.com/app",
                &gemini_ready,
                &gemini_login,
            ),
            None
        );
        assert_eq!(
            normalize_account_base_url(
                WebProviderKind::GeminiWeb,
                "https://gemini.google.com/u/notdigits/app",
                &gemini_ready,
                &gemini_login,
            ),
            None
        );

        let chatgpt_ready = vec![
            "https://chatgpt.com/".to_string(),
            "https://chat.openai.com/".to_string(),
        ];
        let chatgpt_login = vec!["auth.openai.com".to_string(), "/auth/login".to_string()];
        assert_eq!(
            normalize_account_base_url(
                WebProviderKind::ChatGptWeb,
                "https://chatgpt.com/c/abc-123?model=gpt-5",
                &chatgpt_ready,
                &chatgpt_login,
            )
            .as_deref(),
            Some("https://chatgpt.com/")
        );
        assert_eq!(
            normalize_account_base_url(
                WebProviderKind::ChatGptWeb,
                "https://auth.openai.com/authorize",
                &chatgpt_ready,
                &chatgpt_login,
            ),
            None
        );

        let claude_ready = vec![
            "https://claude.ai/new".to_string(),
            "https://claude.ai/chat/".to_string(),
        ];
        let claude_login = vec!["claude.ai/login".to_string()];
        assert_eq!(
            normalize_account_base_url(
                WebProviderKind::ClaudeWeb,
                "https://claude.ai/chat/999?tab=1",
                &claude_ready,
                &claude_login,
            )
            .as_deref(),
            Some("https://claude.ai/new")
        );
        assert_eq!(
            normalize_account_base_url(
                WebProviderKind::ClaudeWeb,
                "https://claude.ai/login",
                &claude_ready,
                &claude_login,
            ),
            None
        );
    }

    #[test]
    fn build_initialization_script_includes_keep_awake_flag() {
        let cfg = toml::from_str::<WebAdaptersConfig>(DEFAULT_WEB_ADAPTERS_TOML)
            .expect("bundled web_adapters.toml must parse");
        let gemini_script =
            build_initialization_script(WebProviderKind::GeminiWeb, &cfg.providers["gemini_web"]);
        assert!(gemini_script.contains("\"keepAwakeWhenHidden\":true"));

        let chatgpt_script =
            build_initialization_script(WebProviderKind::ChatGptWeb, &cfg.providers["chatgpt_web"]);
        assert!(chatgpt_script.contains("\"keepAwakeWhenHidden\":false"));
    }

    #[tokio::test]
    async fn process_stream_chunk_forwards_heartbeat_without_removing_stream() {
        let sem = Arc::new(Semaphore::new(1));
        let permit = sem.acquire_owned().await.expect("permit");
        let (tx, mut rx) = mpsc::channel(8);
        let streams: StdMutex<HashMap<String, StreamEntry>> = StdMutex::new(HashMap::from([(
            "req-hb".to_string(),
            StreamEntry {
                tx,
                _permit: permit,
            },
        )]));
        let active: StdMutex<HashMap<WebProviderKind, String>> = StdMutex::new(HashMap::from([(
            WebProviderKind::GeminiWeb,
            "req-hb".to_string(),
        )]));

        process_stream_chunk(
            &streams,
            &active,
            "req-hb".to_string(),
            String::new(),
            false,
            None,
            Some(true),
            None,
        )
        .await;
        assert_eq!(rx.recv().await, Some(WebStreamEvent::Heartbeat));
        assert!(streams.lock().expect("lock").contains_key("req-hb"));
        assert!(
            active
                .lock()
                .expect("lock")
                .contains_key(&WebProviderKind::GeminiWeb)
        );

        process_stream_chunk(
            &streams,
            &active,
            "req-hb".to_string(),
            "hello".to_string(),
            false,
            None,
            Some(true),
            None,
        )
        .await;
        assert_eq!(
            rx.recv().await,
            Some(WebStreamEvent::Delta("hello".to_string()))
        );
        assert!(streams.lock().expect("lock").contains_key("req-hb"));

        process_stream_chunk(
            &streams,
            &active,
            "req-hb".to_string(),
            String::new(),
            true,
            None,
            None,
            None,
        )
        .await;
        assert_eq!(rx.recv().await, Some(WebStreamEvent::Done));
        assert!(!streams.lock().expect("lock").contains_key("req-hb"));
        assert!(active.lock().expect("lock").is_empty());
    }

    #[test]
    fn ready_timeout_is_clamped_to_sane_bounds_instead_of_full_generation_timeout() {
        assert_eq!(
            TauriWebSessionTransport::clamp_ready_timeout_secs(120),
            Duration::from_secs(WEB_READY_TIMEOUT_MAX_SECS)
        );
        assert_eq!(
            TauriWebSessionTransport::clamp_ready_timeout_secs(180),
            Duration::from_secs(WEB_READY_TIMEOUT_MAX_SECS)
        );
        assert_eq!(
            TauriWebSessionTransport::clamp_ready_timeout_secs(12),
            Duration::from_secs(12)
        );
        assert_eq!(
            TauriWebSessionTransport::clamp_ready_timeout_secs(1),
            Duration::from_secs(WEB_READY_TIMEOUT_MIN_SECS)
        );
    }

    #[test]
    fn web_bridge_js_uses_inlined_plugin_commands_and_intercepts_xhr_and_fetch() {
        assert!(
            WEB_BRIDGE_JS.contains("plugin:web-bridge|on_web_stream_chunk"),
            "web_bridge.js must invoke plugin:web-bridge|on_web_stream_chunk for Tauri v2 remote ACL"
        );
        assert!(
            WEB_BRIDGE_JS.contains("plugin:web-bridge|on_web_bridge_event"),
            "web_bridge.js must invoke plugin:web-bridge|on_web_bridge_event for Tauri v2 remote ACL"
        );
        assert!(
            WEB_BRIDGE_JS.contains("window.XMLHttpRequest.prototype.send"),
            "web_bridge.js must intercept XMLHttpRequest for Gemini StreamGenerate"
        );
        assert!(
            WEB_BRIDGE_JS.contains("window.fetch = function"),
            "web_bridge.js must intercept window.fetch for ChatGPT/Claude/Gemini fetch streams"
        );
    }

    #[test]
    fn web_providers_capability_grants_web_bridge_plugin_to_remote_origins() {
        let cap_raw = include_str!("../capabilities/web-providers.json");
        let cap: serde_json::Value =
            serde_json::from_str(cap_raw).expect("web-providers.json must be valid JSON");
        let perms: Vec<&str> = cap["permissions"]
            .as_array()
            .expect("permissions array")
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(
            perms.contains(&"web-bridge:default"),
            "web-providers.json must grant web-bridge:default so remote origins pass Tauri v2 ACL"
        );
        let windows: Vec<&str> = cap["windows"]
            .as_array()
            .expect("windows array")
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(windows, vec!["web-chatgpt", "web-claude", "web-gemini"]);
    }

    #[test]
    fn auth_gate_url_detects_login_consent_captcha_and_allows_gemini_chat() {
        let login_patterns = vec![
            "accounts.google.com".to_string(),
            "servicelogin".to_string(),
            "signin".to_string(),
        ];
        assert!(is_auth_gate_url(
            "https://accounts.google.com/v3/signin/identifier",
            &login_patterns
        ));
        assert!(is_auth_gate_url(
            "https://consent.google.com/m?continue=https://gemini.google.com/app",
            &login_patterns
        ));
        assert!(is_auth_gate_url(
            "https://www.google.com/sorry/index?continue=https://gemini.google.com/app",
            &login_patterns
        ));
        assert!(is_auth_gate_url(
            "https://challenges.cloudflare.com/turnstile/v0",
            &login_patterns
        ));
        assert!(!is_auth_gate_url(
            "https://gemini.google.com/app",
            &login_patterns
        ));
    }

    #[test]
    fn stream_error_classification_avoids_bare_digit_false_positives() {
        assert!(matches!(
            classify_stream_error_event("RATE_LIMITED: HTTP 429"),
            WebStreamEvent::RateLimited {
                retry_after_secs: None
            }
        ));
        assert!(matches!(
            classify_stream_error_event("RATE_LIMITED: Gemini RPC error code 8 (RESOURCE_EXHAUSTED)"),
            WebStreamEvent::RateLimited {
                retry_after_secs: None
            }
        ));
        assert!(matches!(
            classify_stream_error_event("AUTH_REQUIRED: HTTP 401"),
            WebStreamEvent::AuthRequired
        ));
        assert!(matches!(
            classify_stream_error_event("HTTP 403 forbidden"),
            WebStreamEvent::AuthRequired
        ));
        assert!(matches!(
            classify_stream_error_event("STREAM_START_TIMEOUT: input_not_cleared=403"),
            WebStreamEvent::Error(_)
        ));
        assert!(matches!(
            classify_stream_error_event("STREAM_START_TIMEOUT: No matching gemini_web stream started [input_not_cleared=429]"),
            WebStreamEvent::Error(_)
        ));
    }

    #[test]
    fn send_prompt_eval_script_wraps_try_catch_and_uses_plugin_namespace() {
        let script = build_send_prompt_eval_script("req-1", "hello", true, Some("4-neon"));
        assert!(script.contains("window.__EAA_BRIDGE__.sendPrompt(\"req-1\",\"hello\",true,\"4-neon\")"));
        assert!(script.contains("plugin:web-bridge|on_web_stream_chunk"));
        assert!(script.contains("BRIDGE_NOT_READY"));
        assert!(script.contains("BRIDGE_EVAL_ERROR"));
        assert!(script.contains("window.__TAURI__.core.invoke"));
    }

    #[test]
    fn should_hide_instead_of_close_respects_quitting_connected_and_main_window() {
        assert!(should_hide_instead_of_close("web-gemini", false, true));
        assert!(should_hide_instead_of_close("web-chatgpt", false, true));
        assert!(should_hide_instead_of_close("web-claude", false, true));
        assert!(!should_hide_instead_of_close("web-gemini", true, true));
        assert!(!should_hide_instead_of_close("web-gemini", false, false));
        assert!(!should_hide_instead_of_close("web-gemini", true, false));
        assert!(!should_hide_instead_of_close(
            crate::MAIN_WINDOW_LABEL,
            false,
            true
        ));
        assert!(!should_hide_instead_of_close(
            crate::MAIN_WINDOW_LABEL,
            false,
            false
        ));
        assert!(!should_hide_instead_of_close(
            crate::MAIN_WINDOW_LABEL,
            true,
            true
        ));
    }

    #[test]
    fn app_shutdown_state_transitions_once_to_quitting() {
        let state = crate::AppShutdownState::new();
        assert!(!state.is_quitting());
        assert!(state.begin_quit());
        assert!(state.is_quitting());
        assert!(!state.begin_quit());
    }

    #[test]
    fn prewarm_selects_only_active_web_provider_and_reaper_respects_idle_and_busy() {
        let mut cfg = agent_types::AppConfig::default();
        cfg.llm.provider = "openai".to_string();
        cfg.llm.model = "gpt-4o".to_string();
        cfg.gateway.primary_route = None;
        assert_eq!(select_prewarm_provider(&cfg), None);

        cfg.gateway.primary_route = Some("web/gemini-default".to_string());
        assert_eq!(select_prewarm_provider(&cfg), Some(WebProviderKind::GeminiWeb));

        assert!(!should_reap_idle_web_provider(true, false, 9999, WEB_IDLE_TEARDOWN_SECS));
        assert!(!should_reap_idle_web_provider(false, true, 9999, WEB_IDLE_TEARDOWN_SECS));
        assert!(!should_reap_idle_web_provider(
            false,
            false,
            WEB_IDLE_TEARDOWN_SECS - 1,
            WEB_IDLE_TEARDOWN_SECS
        ));
        assert!(should_reap_idle_web_provider(
            false,
            false,
            WEB_IDLE_TEARDOWN_SECS,
            WEB_IDLE_TEARDOWN_SECS
        ));
    }

    #[test]
    fn auth_reason_sanitization_strips_secrets_and_preserves_non_secret_context() {
        let sanitized = sanitize_auth_url(
            "https://user:pass@accounts.google.com/v3/signin/identifier?token=SUPER_SECRET&continue=https://gemini.google.com/app#frag",
        );
        assert_eq!(sanitized, "accounts.google.com/v3/signin/identifier");
        assert!(!sanitized.contains("SUPER_SECRET"));
        assert!(!sanitized.contains("user:pass"));
        assert!(!sanitized.contains("frag"));

        assert_eq!(
            sanitize_auth_url("https://gemini.google.com/?state=secret"),
            "gemini.google.com"
        );
        assert_eq!(
            sanitize_auth_url("not-a-url/path?token=xyz#hash"),
            "not-a-url/path"
        );

        let nav_reason = format_sanitized_auth_reason(
            "nav_auth_gate",
            Some("https://accounts.google.com/ServiceLogin?sacu=1&authuser=secret"),
        );
        assert_eq!(
            nav_reason,
            "auth_reason=nav_auth_gate (accounts.google.com/ServiceLogin)"
        );

        let embedded = format_sanitized_auth_reason(
            "captcha_or_cloudflare",
            Some("Challenge at (https://challenges.cloudflare.com/turnstile/v0?sitekey=secret)\nline2"),
        );
        assert_eq!(
            embedded,
            "auth_reason=captcha_or_cloudflare (Challenge at (challenges.cloudflare.com/turnstile/v0) line2)"
        );
        assert!(!embedded.contains("sitekey=secret"));
        assert!(!embedded.contains('\n'));

        assert_eq!(extract_stream_auth_reason_tag("AUTH_REQUIRED: HTTP 401"), "http_401");
        assert_eq!(extract_stream_auth_reason_tag("HTTP 403 forbidden"), "http_403");
        assert_eq!(
            extract_stream_auth_reason_tag("AUTH_REQUIRED: Gemini RPC error code 7 (PERMISSION_DENIED)"),
            "rpc_code_7"
        );
        assert_eq!(
            extract_stream_auth_reason_tag("AUTH_REQUIRED: Gemini RPC error code 16"),
            "rpc_code_16"
        );
        assert_eq!(
            extract_stream_auth_reason_tag("AUTH_REQUIRED: Chat input box not found"),
            "input_not_found"
        );
        assert_eq!(
            extract_stream_auth_reason_tag("AUTH_REQUIRED: Turnstile captcha visible"),
            "captcha_or_challenge"
        );
        assert_eq!(
            extract_stream_auth_reason_tag("AUTH_REQUIRED: unknown reason"),
            "bridge_auth_required"
        );
        assert_eq!(
            extract_stream_auth_reason_tag(
                "AUTH_REQUIRED: Gemini RPC error code 16 (UNAUTHENTICATED) [auth_reason=rpc_unauthenticated]"
            ),
            "rpc_unauthenticated"
        );
        assert_eq!(
            extract_embedded_auth_reason_tag(
                "Login page detected [auth_reason=detect_url_login_or_consent]"
            ),
            Some("detect_url_login_or_consent")
        );
        assert_eq!(
            extract_embedded_auth_reason_tag("bad [auth_reason=not valid; drop]"),
            None
        );

        let key_eq_url = format_sanitized_auth_reason(
            "claude_auth_error",
            Some("upstream failed url=https://accounts.google.com/ServiceLogin?token=SECRET_XYZ, retrying"),
        );
        assert_eq!(
            key_eq_url,
            "auth_reason=claude_auth_error (upstream failed url=accounts.google.com/ServiceLogin, retrying)"
        );
        assert!(!key_eq_url.contains("SECRET_XYZ"));

        let upper_scheme = sanitize_embedded_urls("redirect=HTTPS://accounts.google.com/signin?code=ABC.");
        assert_eq!(upper_scheme, "redirect=accounts.google.com/signin.");
        assert!(!upper_scheme.contains("ABC"));

        let msg = format_not_connected_auth_message(
            WebProviderKind::GeminiWeb,
            WebProviderStatus::RequiresAttention,
            Some(&nav_reason),
        );
        assert!(msg.contains("requires_attention"));
        assert!(msg.contains("auth_reason=nav_auth_gate (accounts.google.com/ServiceLogin)"));
    }

    #[test]
    fn ready_recovery_exhausted_error_marks_phase_to_prevent_double_recovery() {
        let err = ready_recovery_exhausted_error(WebProviderKind::GeminiWeb, 20);
        match err {
            GatewayError::TimeoutDetail {
                provider,
                timeout_secs,
                phase,
            } => {
                assert_eq!(provider, "gemini_web");
                assert_eq!(timeout_secs, 20);
                assert!(
                    phase.contains(llm_gateway::web_provider::WEB_RECOVERY_ALREADY_ATTEMPTED_MARKER),
                    "unexpected phase: {phase}"
                );
            }
            other => panic!("expected TimeoutDetail, got: {other:?}"),
        }
    }

    #[test]
    fn transport_auto_recovery_cooldown_and_disconnect_clear_stale_auth_state() {
        let now = std::time::Instant::now();
        let cooldown = Duration::from_secs(90);
        assert!(!should_skip_auto_recovery(None, now, cooldown));
        assert!(should_skip_auto_recovery(
            Some(now - Duration::from_secs(20)),
            now,
            cooldown
        ));
        assert!(!should_skip_auto_recovery(
            Some(now - Duration::from_secs(90)),
            now,
            cooldown
        ));

        let sync = ProviderSync::new();
        if let Ok(mut g) = sync.last_unready_error.lock() {
            *g = Some("stale unready".to_string());
        }
        if let Ok(mut g) = sync.last_auth_reason.lock() {
            *g = Some("auth_reason=nav_auth_gate (accounts.google.com/ServiceLogin)".to_string());
        }
        sync.record_auto_recovery();
        assert!(sync.is_in_auto_recovery_cooldown());

        sync.clear_auth_and_unready_state();
        sync.clear_auto_recovery();
        assert!(sync.last_unready_error.lock().unwrap().is_none());
        assert!(sync.last_auth_reason.lock().unwrap().is_none());
        assert!(!sync.is_in_auto_recovery_cooldown());
    }
}
