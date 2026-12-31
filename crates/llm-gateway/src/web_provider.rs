use std::collections::HashMap;
use std::fmt::Write as _;
use std::io;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use agent_llm::ChatRequest;
use agent_types::{Message, MessageRole, ToolCall, ToolSpec};
use async_trait::async_trait;
use serde::Serialize;
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use crate::providers::GatewayBackend;
use crate::types::{
    GatewayError, GatewayRequestOptions, GatewayResult, NormalizedChatResponse, ProviderKind,
    StreamEvent, StreamEventCallback, UsageStats,
};
use crate::web_tool_polyfill::{
    StreamXmlToolParser, TOOL_RESULT_CONTINUATION_HINT, XmlParserEvent,
    build_incremental_tools_prompt, build_tool_polyfill_system_prompt, format_tool_result_block,
};
use crate::web_transport::{
    LocalTokenCounter, WebProviderKind, WebSessionTransport, WebStreamEvent, estimate_tokens_local,
};

pub const DEFAULT_WEB_PROVIDER_TIMEOUT_SECS: u64 = 120;
/// Maximum time a caller waits in the per-tab FIFO queue before its own turn begins.
/// Separated from `timeout_secs` so concurrent callers (e.g. swarm workers or overlapping jobs)
/// do not exhaust their per-turn execution deadline while waiting behind an active turn.
pub const DEFAULT_WEB_QUEUE_WAIT_TIMEOUT_SECS: u64 = 600;
/// Waiting for the first token (TTFT) on consumer web thinking models (e.g. Gemini 4 Hydrogen,
/// GPT-5 Thinking, o3) can legitimately exceed 45s before output begins streaming.
pub const DEFAULT_WEB_FIRST_TOKEN_TIMEOUT_SECS: u64 = 90;
pub const DEFAULT_WEB_CHUNK_IDLE_TIMEOUT_SECS: u64 = 45;
/// Per-provider cooldown window limiting automatic WebView session recoveries when no real
/// token has been received. Cleared only once a stream delivers its first non-empty chunk.
pub const WEB_AUTO_RECOVERY_COOLDOWN_SECS: u64 = 90;
/// Phase marker placed on `GatewayError::TimeoutDetail` when the transport layer already
/// performed its one-shot WebView recovery inside the current turn, preventing a redundant
/// second `recover_session` call in `WebAccountProvider`.
pub const WEB_RECOVERY_ALREADY_ATTEMPTED_MARKER: &str = "recovery already attempted";
/// Queue-wait threshold (ms) above which timeout diagnostics append the per-tab queue wait
/// duration so multi-worker swarm contention is immediately visible in error messages.
const QUEUE_WAIT_REPORT_THRESHOLD_MS: u64 = 5_000;
const MIN_PRE_FIRST_TOKEN_RECOVERY_BUDGET: Duration = Duration::from_secs(20);
const RECOVERABLE_BRIDGE_ERROR_CODES: &[&str] = &[
    "STREAM_START_TIMEOUT",
    "BRIDGE_NOT_READY",
    "BRIDGE_EVAL_ERROR",
    "XHR_NETWORK_ERROR",
    "XHR_ERROR",
    "XHR_TIMEOUT",
    "FETCH_ERROR",
    "EMPTY_STREAM_RESPONSE",
];

fn format_timeout_phase_with_queue_wait(base_phase: &str, lock_wait_ms: u64) -> String {
    if lock_wait_ms > QUEUE_WAIT_REPORT_THRESHOLD_MS {
        let wait_secs = lock_wait_ms as f64 / 1000.0;
        format!("{base_phase}; queued {wait_secs:.1}s in per-tab queue")
    } else {
        base_phase.to_string()
    }
}

fn is_recoverable_pre_first_token_error(err: &GatewayError) -> bool {
    match err {
        GatewayError::Timeout { .. } => true,
        GatewayError::TimeoutDetail { phase, .. } => {
            let lower = phase.to_ascii_lowercase();
            // Inspect only the primary phase before any `; queued ...` suffix so TTFT
            // timeouts after a queue wait keep their existing recovery contract.
            let base_phase = lower.split("; ").next().unwrap_or(&lower);
            !base_phase.contains("queue") && !lower.contains(WEB_RECOVERY_ALREADY_ATTEMPTED_MARKER)
        }
        GatewayError::Api {
            status: 500..=599,
            body,
            ..
        } => RECOVERABLE_BRIDGE_ERROR_CODES
            .iter()
            .any(|code| body.contains(code)),
        GatewayError::AuthenticationRequired { .. } | GatewayError::RateLimited { .. } => false,
        _ => false,
    }
}

#[derive(Debug, Clone)]
struct ConversationSyncState {
    last_system_hash: String,
    last_conversation_hash: String,
    last_input_len: usize,
    last_assistant_hash: String,
    known_tool_hashes: HashMap<String, String>,
    has_sent_tool_protocol: bool,
    last_model_variant: Option<String>,
}

/// Computes a deterministic BLAKE3 hex hash over a slice of conversation messages.
pub fn compute_conversation_hash(messages: &[Message]) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&(messages.len() as u64).to_le_bytes());
    for msg in messages {
        hash_message(&mut hasher, msg);
    }
    hasher.finalize().to_hex().to_string()
}

fn is_ephemeral_turn_context_msg(msg: &Message) -> bool {
    msg.role == MessageRole::User && msg.content.trim_start().starts_with("[Turn Context]")
}

fn non_ephemeral_indices(messages: &[Message]) -> Vec<usize> {
    messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| (!is_ephemeral_turn_context_msg(m)).then_some(i))
        .collect()
}

/// Computes separate BLAKE3 hashes for leading system messages vs non-system conversation
/// messages so dynamic per-turn system prompt updates and ephemeral `[Turn Context]` notes
/// do not force a full new web chat.
fn compute_split_hashes(messages: &[Message]) -> (String, String) {
    let mut sys_hasher = blake3::Hasher::new();
    let mut conv_hasher = blake3::Hasher::new();
    let mut sys_count = 0u64;
    let mut conv_count = 0u64;
    for msg in messages {
        if is_ephemeral_turn_context_msg(msg) {
            continue;
        }
        if msg.role == MessageRole::System {
            sys_count += 1;
            hash_message(&mut sys_hasher, msg);
        } else {
            conv_count += 1;
            hash_message(&mut conv_hasher, msg);
        }
    }
    sys_hasher.update(&sys_count.to_le_bytes());
    conv_hasher.update(&conv_count.to_le_bytes());
    (
        sys_hasher.finalize().to_hex().to_string(),
        conv_hasher.finalize().to_hex().to_string(),
    )
}

struct Blake3Writer<'a>(&'a mut blake3::Hasher);

impl io::Write for Blake3Writer<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn hash_message_parts(
    hasher: &mut blake3::Hasher,
    role: MessageRole,
    content: &str,
    tool_name: Option<&str>,
    tool_call_id: Option<&str>,
    tool_calls: &[ToolCall],
) {
    let role_tag = match role {
        MessageRole::System => b"system" as &[u8],
        MessageRole::User => b"user",
        MessageRole::Assistant => b"assistant",
        MessageRole::Tool => b"tool",
    };
    hasher.update(role_tag);
    hasher.update(b"\x1f");
    hasher.update(content.as_bytes());
    hasher.update(b"\x1f");
    if let Some(name) = tool_name {
        hasher.update(name.as_bytes());
    }
    hasher.update(b"\x1f");
    if let Some(id) = tool_call_id {
        hasher.update(id.as_bytes());
    }
    hasher.update(b"\x1f");
    hasher.update(&(tool_calls.len() as u64).to_le_bytes());
    for tc in tool_calls {
        hasher.update(tc.name.as_bytes());
        hasher.update(b"\x1e");
        let _ = serde_json::to_writer(Blake3Writer(hasher), &tc.arguments);
        hasher.update(b"\x1e");
    }
    hasher.update(b"\x1d");
}

fn hash_message(hasher: &mut blake3::Hasher, msg: &Message) {
    hash_message_parts(
        hasher,
        msg.role,
        &msg.content,
        msg.tool_name.as_deref(),
        msg.tool_call_id.as_deref(),
        &msg.tool_calls,
    );
}

fn hash_assistant_reply(content: &str, tool_calls: &[ToolCall]) -> String {
    let mut hasher = blake3::Hasher::new();
    hash_message_parts(&mut hasher, MessageRole::Assistant, content, None, None, tool_calls);
    hasher.finalize().to_hex().to_string()
}

fn hash_single_tool(tool: &ToolSpec) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(tool.name.as_bytes());
    hasher.update(b"\x1f");
    hasher.update(tool.description.as_bytes());
    hasher.update(b"\x1f");
    let _ = serde_json::to_writer(Blake3Writer(&mut hasher), &tool.input_schema);
    hasher.finalize().to_hex().to_string()
}

fn compute_tool_hashes_and_diff(
    tools: &[ToolSpec],
    known_tool_hashes: Option<&HashMap<String, String>>,
) -> (Vec<ToolSpec>, Vec<(String, String)>) {
    let mut all_hashes = Vec::with_capacity(tools.len());
    let mut changed = Vec::new();
    for t in tools {
        let h = hash_single_tool(t);
        if let Some(known) = known_tool_hashes
            && known.get(&t.name) != Some(&h)
        {
            changed.push(t.clone());
        }
        all_hashes.push((t.name.clone(), h));
    }
    (changed, all_hashes)
}

/// Composes a full context prompt for a fresh web chat (`is_new_chat = true`).
pub fn compose_full_context_prompt(messages: &[Message], tools: &[ToolSpec]) -> String {
    let mut sections: Vec<String> = Vec::new();

    if let Some(polyfill) = build_tool_polyfill_system_prompt(tools) {
        sections.push(polyfill);
    }

    for msg in messages {
        let rendered = render_single_message(msg);
        if !rendered.trim().is_empty() {
            sections.push(rendered);
        }
    }
    if messages.last().is_some_and(|m| m.role == MessageRole::Tool) {
        sections.push(TOOL_RESULT_CONTINUATION_HINT.to_string());
    }

    sections.join("\n\n")
}

/// Composes a delta prompt for an existing web chat (`is_new_chat = false`), sending only the
/// newest appended messages (e.g. `role: "tool"` results or the next user turn).
pub fn compose_incremental_prompt(
    new_messages: &[Message],
    tools: &[ToolSpec],
    tools_changed: bool,
) -> String {
    let delta_tools = if tools_changed { tools } else { &[] };
    compose_incremental_prompt_with_delta(new_messages, delta_tools, true)
}

fn compose_incremental_prompt_with_delta(
    new_messages: &[Message],
    delta_tools: &[ToolSpec],
    send_full_protocol: bool,
) -> String {
    let mut sections: Vec<String> = Vec::new();

    if !delta_tools.is_empty() {
        let header = if send_full_protocol {
            build_tool_polyfill_system_prompt(delta_tools)
        } else {
            build_incremental_tools_prompt(delta_tools)
        };
        if let Some(polyfill) = header {
            sections.push(polyfill);
        }
    }

    let mut saw_tool_result = false;
    for msg in new_messages {
        let rendered = match msg.role {
            MessageRole::Tool => {
                saw_tool_result = true;
                format_tool_result_block(
                    msg.tool_name.as_deref(),
                    msg.tool_call_id.as_deref(),
                    &msg.content,
                )
            }
            MessageRole::User => msg.content.clone(),
            MessageRole::System => format!("[System Update]\n{}", msg.content),
            MessageRole::Assistant => render_single_message(msg),
        };
        if !rendered.trim().is_empty() {
            sections.push(rendered);
        }
    }
    if saw_tool_result {
        sections.push(TOOL_RESULT_CONTINUATION_HINT.to_string());
    }

    sections.join("\n\n")
}

#[derive(Serialize)]
struct BorrowedToolCallPayload<'a> {
    name: &'a str,
    arguments: &'a serde_json::Value,
}

fn render_single_message(msg: &Message) -> String {
    match msg.role {
        MessageRole::System => format!("[System]\n{}", msg.content),
        MessageRole::User => format!("[User]\n{}", msg.content),
        MessageRole::Assistant => {
            let mut out = String::new();
            if !msg.content.trim().is_empty() {
                let _ = write!(out, "[Assistant]\n{}", msg.content);
            }
            for tc in &msg.tool_calls {
                let payload = BorrowedToolCallPayload {
                    name: &tc.name,
                    arguments: &tc.arguments,
                };
                let serialized = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
                if !out.is_empty() {
                    out.push('\n');
                }
                let _ = write!(
                    out,
                    "[Assistant Tool Call]\n<eaa_tool>\n{serialized}\n</eaa_tool>"
                );
            }
            out
        }
        MessageRole::Tool => format_tool_result_block(
            msg.tool_name.as_deref(),
            msg.tool_call_id.as_deref(),
            &msg.content,
        ),
    }
}

/// Gateway backend that drives a logged-in consumer web AI account (ChatGPT, Claude, Gemini)
/// through a `WebSessionTransport` with:
/// - Per-provider `tokio::sync::Mutex` serialization (default 120s timeout)
/// - Stateful `conversation_hash` sync (`is_new_chat = false` on direct prefix extension)
/// - XML `<eaa_tool>` polyfill prompt injection & streaming parser
/// - Local token estimation & `$0.0` (`Web Subscription`) cost accounting
pub struct WebAccountProvider {
    id: String,
    web_kind: WebProviderKind,
    model: String,
    transport: Arc<dyn WebSessionTransport>,
    timeout_secs: u64,
    queue_wait_timeout_secs: u64,
    first_token_timeout_secs: u64,
    chunk_idle_timeout_secs: u64,
    auto_recovery_cooldown_secs: u64,
    last_auto_recovery_at: StdMutex<Option<Instant>>,
    request_lock: AsyncMutex<()>,
    sync_state: StdMutex<Option<ConversationSyncState>>,
}

impl WebAccountProvider {
    pub fn new(web_kind: WebProviderKind, transport: Arc<dyn WebSessionTransport>) -> Self {
        Self {
            id: web_kind.route_id().to_string(),
            web_kind,
            model: web_kind.model_alias().to_string(),
            transport,
            timeout_secs: DEFAULT_WEB_PROVIDER_TIMEOUT_SECS,
            queue_wait_timeout_secs: DEFAULT_WEB_QUEUE_WAIT_TIMEOUT_SECS,
            first_token_timeout_secs: DEFAULT_WEB_FIRST_TOKEN_TIMEOUT_SECS,
            chunk_idle_timeout_secs: DEFAULT_WEB_CHUNK_IDLE_TIMEOUT_SECS,
            auto_recovery_cooldown_secs: WEB_AUTO_RECOVERY_COOLDOWN_SECS,
            last_auto_recovery_at: StdMutex::new(None),
            request_lock: AsyncMutex::new(()),
            sync_state: StdMutex::new(None),
        }
    }

    pub fn with_id_and_model(
        mut self,
        id: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        self.id = id.into();
        self.model = model.into();
        self
    }

    pub fn with_timeout_secs(mut self, timeout_secs: u64) -> Self {
        self.timeout_secs = timeout_secs.max(1);
        self
    }

    pub fn with_queue_wait_timeout_secs(mut self, secs: u64) -> Self {
        self.queue_wait_timeout_secs = secs.max(1);
        self
    }

    pub fn with_first_token_timeout_secs(mut self, secs: u64) -> Self {
        self.first_token_timeout_secs = secs.max(1);
        self
    }

    pub fn with_chunk_idle_timeout_secs(mut self, secs: u64) -> Self {
        self.chunk_idle_timeout_secs = secs.max(1);
        self
    }

    pub fn with_auto_recovery_cooldown_secs(mut self, secs: u64) -> Self {
        self.auto_recovery_cooldown_secs = secs;
        self
    }

    fn try_consume_auto_recovery_budget(&self) -> bool {
        let cooldown = Duration::from_secs(self.auto_recovery_cooldown_secs);
        let Ok(mut guard) = self.last_auto_recovery_at.lock() else {
            return false;
        };
        if guard.is_some_and(|t| t.elapsed() < cooldown) {
            return false;
        }
        *guard = Some(Instant::now());
        true
    }

    fn clear_auto_recovery_budget(&self) {
        if let Ok(mut guard) = self.last_auto_recovery_at.lock() {
            *guard = None;
        }
    }

    pub fn web_kind(&self) -> WebProviderKind {
        self.web_kind
    }

    /// Returns a stable per-tab / per-account concurrency key so distinct consumer
    /// web tabs (e.g. `web/chatgpt`, `web/gemini`, `web/claude`) can execute in parallel
    /// while requests targeting the same tab serialize cleanly.
    pub fn tab_concurrency_key(&self) -> String {
        let id_trimmed = self.id.trim();
        if !id_trimmed.is_empty() && !id_trimmed.eq_ignore_ascii_case(self.web_kind.route_id()) {
            format!(
                "web:{}:{}",
                self.web_kind.as_str(),
                id_trimmed.to_ascii_lowercase()
            )
        } else {
            format!("web:{}", self.web_kind.as_str())
        }
    }

    pub fn reset_conversation_state(&self) {
        if let Ok(mut guard) = self.sync_state.lock() {
            *guard = None;
        }
    }

    /// Decides whether `req` directly extends the previous conversation in this WebView tab
    /// (`is_new_chat = false`) or requires a fresh chat (`is_new_chat = true`), returning
    /// `(is_new_chat, prompt_text)`.
    pub fn prepare_prompt(&self, req: &ChatRequest) -> (bool, String) {
        let (is_new_chat, prompt, _) = self.prepare_prompt_for_model(
            req,
            WebProviderKind::extract_model_variant(&self.model).as_deref(),
        );
        (is_new_chat, prompt)
    }

    fn prepare_prompt_for_model(
        &self,
        req: &ChatRequest,
        model_variant: Option<&str>,
    ) -> (bool, String, Vec<(String, String)>) {
        let non_ephemeral = non_ephemeral_indices(&req.messages);
        // Inspect sync_state under lock without cloning ConversationSyncState/known_tool_hashes.
        let incremental_plan = {
            let guard = self.sync_state.lock().ok();
            guard.as_deref().and_then(|state_opt| {
                let state = state_opt.as_ref()?;
                if state.last_model_variant.as_deref() != model_variant
                    || non_ephemeral.len() <= state.last_input_len
                {
                    return None;
                }
                let prefix_end = if state.last_input_len == 0 {
                    0
                } else {
                    non_ephemeral[state.last_input_len - 1] + 1
                };
                let (prefix_sys_hash, prefix_conv_hash) =
                    compute_split_hashes(&req.messages[..prefix_end]);
                if prefix_conv_hash != state.last_conversation_hash {
                    return None;
                }
                if prefix_sys_hash != state.last_system_hash {
                    tracing::debug!(
                        provider = %self.id,
                        "system prompt drifted but conversation prefix matched; keeping incremental web session"
                    );
                }
                let next_idx = non_ephemeral[state.last_input_len];
                let next_msg = &req.messages[next_idx];
                let start_idx = if next_msg.role == MessageRole::Assistant {
                    let next_hash =
                        hash_assistant_reply(&next_msg.content, &next_msg.tool_calls);
                    if next_hash == state.last_assistant_hash
                        && non_ephemeral.len() > state.last_input_len + 1
                    {
                        non_ephemeral[state.last_input_len + 1]
                    } else {
                        return None;
                    }
                } else {
                    next_idx
                };
                let (delta_tools, tool_hashes) =
                    compute_tool_hashes_and_diff(&req.tools, Some(&state.known_tool_hashes));
                Some((
                    start_idx,
                    delta_tools,
                    tool_hashes,
                    !state.has_sent_tool_protocol,
                ))
            })
        };

        if let Some((start_idx, delta_tools, tool_hashes, send_full_protocol)) = incremental_plan {
            let prompt = compose_incremental_prompt_with_delta(
                &req.messages[start_idx..],
                &delta_tools,
                send_full_protocol,
            );
            return (false, prompt, tool_hashes);
        }

        let (_, tool_hashes) = compute_tool_hashes_and_diff(&req.tools, None);
        let prompt = compose_full_context_prompt(&req.messages, &req.tools);
        (true, prompt, tool_hashes)
    }

    async fn execute_chat(
        &self,
        req: ChatRequest,
        opts: &GatewayRequestOptions,
        on_event: Option<StreamEventCallback>,
    ) -> GatewayResult<NormalizedChatResponse> {
        let request_started = Instant::now();
        let timeout_dur = Duration::from_secs(self.timeout_secs);
        let queue_wait_dur = Duration::from_secs(self.queue_wait_timeout_secs).max(timeout_dur);
        let first_token_timeout_dur =
            Duration::from_secs(self.first_token_timeout_secs).min(timeout_dur);
        let idle_timeout_dur =
            Duration::from_secs(self.chunk_idle_timeout_secs).min(timeout_dur);

        // Serialize requests per WebView tab with a dedicated queue-wait budget so callers
        // queued behind an active turn do not lose their per-turn execution deadline.
        let _guard = tokio::time::timeout(queue_wait_dur, self.request_lock.lock())
            .await
            .map_err(|_| GatewayError::TimeoutDetail {
                provider: self.id.clone(),
                timeout_secs: queue_wait_dur.as_secs(),
                phase: "waiting in per-tab queue behind another active turn".to_string(),
            })?;
        let lock_wait_ms = request_started.elapsed().as_millis() as u64;
        if lock_wait_ms > QUEUE_WAIT_REPORT_THRESHOLD_MS {
            tracing::info!(
                provider = %self.id,
                lock_wait_ms,
                "acquired per-tab WebView lock after non-trivial queue wait"
            );
        }
        // Start the per-turn execution deadline only after acquiring the per-tab lock.
        let turn_started = Instant::now();
        let overall_deadline = turn_started + timeout_dur;

        let effective_model = opts
            .model_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.model)
            .to_string();
        let model_variant = WebProviderKind::extract_model_variant(&effective_model);

        let (mut is_new_chat, mut prompt, mut tool_hashes) =
            self.prepare_prompt_for_model(&req, model_variant.as_deref());

        for attempt in 0u8..=1 {
            let request_id = format!("web_{}", Uuid::new_v4().simple());
            let prompt_chars = prompt.chars().count();
            let prompt_tokens = estimate_tokens_local(&prompt);

            let remaining_for_send = overall_deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| GatewayError::TimeoutDetail {
                    provider: self.id.clone(),
                    timeout_secs: self.timeout_secs,
                    phase: format_timeout_phase_with_queue_wait(
                        "turn deadline expired before sending prompt to WebView",
                        lock_wait_ms,
                    ),
                })?;

            let send_started = Instant::now();
            let send_res = tokio::time::timeout(
                remaining_for_send,
                self.transport.send_prompt_with_model(
                    self.web_kind,
                    &request_id,
                    &prompt,
                    is_new_chat,
                    model_variant.as_deref(),
                ),
            )
            .await
            .map_err(|_| GatewayError::TimeoutDetail {
                provider: self.id.clone(),
                timeout_secs: self.timeout_secs,
                phase: format_timeout_phase_with_queue_wait(
                    "sending prompt to WebView bridge",
                    lock_wait_ms,
                ),
            });
            let send_ms = send_started.elapsed().as_millis() as u64;
            let mut rx = match send_res.and_then(|r| r) {
                Ok(rx) => rx,
                Err(err) => {
                    tracing::warn!(
                        provider = %self.id,
                        model = %effective_model,
                        attempt,
                        lock_wait_ms,
                        send_ms,
                        error = %err,
                        "web account transport send_prompt failed"
                    );
                    self.reset_conversation_state();
                    let remaining = overall_deadline
                        .checked_duration_since(Instant::now())
                        .unwrap_or_default();
                    if attempt == 0
                        && is_recoverable_pre_first_token_error(&err)
                        && remaining >= MIN_PRE_FIRST_TOKEN_RECOVERY_BUDGET
                        && self.try_consume_auto_recovery_budget()
                    {
                        tracing::warn!(
                            provider = %self.id,
                            model = %effective_model,
                            remaining_secs = remaining.as_secs(),
                            error = %err,
                            "attempting automatic WebView session recovery after pre-first-token send failure"
                        );
                        if self
                            .transport
                            .recover_session(self.web_kind, &err.to_string())
                            .await
                        {
                            self.reset_conversation_state();
                            is_new_chat = true;
                            prompt = compose_full_context_prompt(&req.messages, &req.tools);
                            let (_, fresh_tool_hashes) =
                                compute_tool_hashes_and_diff(&req.tools, None);
                            tool_hashes = fresh_tool_hashes;
                            continue;
                        }
                    }
                    return Err(err);
                }
            };

            let mut parser = StreamXmlToolParser::new();
            let mut full_content = String::new();
            let mut completion_token_counter = LocalTokenCounter::default();
            let mut tool_calls: Vec<ToolCall> = Vec::new();
            let mut saw_first_chunk = false;
            let mut ttft_ms: Option<u64> = None;

            let stream_result: GatewayResult<()> = async {
                loop {
                    let remaining = overall_deadline
                        .checked_duration_since(Instant::now())
                        .ok_or_else(|| GatewayError::TimeoutDetail {
                            provider: self.id.clone(),
                            timeout_secs: self.timeout_secs,
                            phase: format_timeout_phase_with_queue_wait(
                                "overall turn deadline expired",
                                lock_wait_ms,
                            ),
                        })?;
                    let per_step_cap = if saw_first_chunk {
                        idle_timeout_dur
                    } else {
                        first_token_timeout_dur
                    };
                    let step_timeout = remaining.min(per_step_cap);
                    let next_event = tokio::time::timeout(step_timeout, rx.recv())
                        .await
                        .map_err(|_| {
                            let elapsed_secs = send_started
                                .elapsed()
                                .as_secs()
                                .max(step_timeout.as_secs())
                                .max(1);
                            let overall_expired_mid_stream =
                                saw_first_chunk && remaining <= per_step_cap;
                            let base_phase = if overall_expired_mid_stream {
                                "overall turn deadline expired mid-stream"
                            } else if saw_first_chunk {
                                "mid-stream chunk idle timeout"
                            } else {
                                "waiting for first token (TTFT) from WebView tab"
                            };
                            GatewayError::TimeoutDetail {
                                provider: self.id.clone(),
                                timeout_secs: if !saw_first_chunk || overall_expired_mid_stream {
                                    elapsed_secs
                                } else {
                                    step_timeout.as_secs().max(1)
                                },
                                phase: format_timeout_phase_with_queue_wait(
                                    base_phase,
                                    lock_wait_ms,
                                ),
                            }
                        })?;

                    let Some(event) = next_event else {
                        // Channel closed cleanly -> flush parser.
                        for parsed in parser.finish() {
                            dispatch_parser_event(
                                parsed,
                                &mut full_content,
                                &mut tool_calls,
                                on_event.as_ref(),
                            );
                        }
                        break;
                    };

                    match event {
                        WebStreamEvent::Delta(chunk) => {
                            if !saw_first_chunk && !chunk.is_empty() {
                                saw_first_chunk = true;
                                ttft_ms = Some(send_started.elapsed().as_millis() as u64);
                                self.clear_auto_recovery_budget();
                            }
                            completion_token_counter.push_str(&chunk);
                            for parsed in parser.push_chunk(&chunk) {
                                dispatch_parser_event(
                                    parsed,
                                    &mut full_content,
                                    &mut tool_calls,
                                    on_event.as_ref(),
                                );
                            }
                        }
                        WebStreamEvent::Replace(snapshot) => {
                            if !saw_first_chunk && !snapshot.is_empty() {
                                saw_first_chunk = true;
                                ttft_ms = Some(send_started.elapsed().as_millis() as u64);
                                self.clear_auto_recovery_budget();
                            }
                            // Rebuild parser, content, and tool calls cleanly from the authoritative
                            // cumulative snapshot so mid-stream prefix mutations (e.g. Gemini URL
                            // auto-linking) never corrupt `<eaa_tool>` JSON or Markdown links.
                            let prev_len = full_content.len();
                            parser = StreamXmlToolParser::new();
                            full_content.clear();
                            tool_calls.clear();
                            completion_token_counter = LocalTokenCounter::default();
                            completion_token_counter.push_str(&snapshot);
                            for parsed in parser.push_chunk(&snapshot) {
                                dispatch_parser_event(
                                    parsed,
                                    &mut full_content,
                                    &mut tool_calls,
                                    None,
                                );
                            }
                            if let Some(cb) = on_event.as_ref()
                                && full_content.len() > prev_len
                                && full_content.is_char_boundary(prev_len)
                            {
                                cb(StreamEvent::TextDelta(
                                    full_content[prev_len..].to_string(),
                                ));
                            }
                        }
                        WebStreamEvent::Heartbeat => {
                            tracing::trace!(
                                provider = %self.id,
                                request_id = %request_id,
                                elapsed_ms = send_started.elapsed().as_millis() as u64,
                                saw_first_chunk,
                                "web account stream heartbeat received"
                            );
                            continue;
                        }
                        WebStreamEvent::Done => {
                            for parsed in parser.finish() {
                                dispatch_parser_event(
                                    parsed,
                                    &mut full_content,
                                    &mut tool_calls,
                                    on_event.as_ref(),
                                );
                            }
                            break;
                        }
                        WebStreamEvent::RateLimited { retry_after_secs } => {
                            return Err(GatewayError::RateLimited {
                                provider: self.id.clone(),
                                retry_after_secs,
                                message: format!(
                                    "{} web session rate limited",
                                    self.web_kind.display_label()
                                ),
                            });
                        }
                        WebStreamEvent::AuthRequired => {
                            let status = self.transport.check_status(self.web_kind).await.status;
                            let auth_reason = if status == crate::web_transport::WebProviderStatus::RequiresAttention {
                                "auth_reason=session_requires_attention"
                            } else {
                                "auth_reason=bridge_auth_required"
                            };
                            tracing::warn!(
                                provider = %self.id,
                                model = %effective_model,
                                request_id = %request_id,
                                attempt,
                                lock_wait_ms,
                                send_ms,
                                elapsed_ms = send_started.elapsed().as_millis() as u64,
                                account_status = %status.as_str(),
                                auth_reason,
                                "web account stream received AuthRequired event"
                            );
                            return Err(GatewayError::AuthenticationRequired {
                                provider: self.id.clone(),
                                message: format!(
                                    "{} web session requires re-authentication or CAPTCHA verification (status={}; {auth_reason})",
                                    self.web_kind.display_label(),
                                    status.as_str()
                                ),
                            });
                        }
                        WebStreamEvent::Error(msg) => {
                            return Err(GatewayError::Api {
                                provider: self.id.clone(),
                                status: 502,
                                body: msg,
                            });
                        }
                    }
                }
                Ok(())
            }
            .await;

            // Drop rx explicitly before any recovery call so transport drop guards release
            // any per-tab semaphore permit.
            drop(rx);

            if let Err(err) = stream_result {
                tracing::warn!(
                    provider = %self.id,
                    model = %effective_model,
                    attempt,
                    is_new_chat,
                    prompt_chars,
                    lock_wait_ms,
                    send_ms,
                    ttft_ms = ?ttft_ms,
                    turn_ms = turn_started.elapsed().as_millis() as u64,
                    total_ms = request_started.elapsed().as_millis() as u64,
                    error = %err,
                    "web account stream failed"
                );
                // Reset sync_state on any failure (both new chat and incremental turn) so the
                // next turn does not assume the web tab DOM stayed in sync.
                self.reset_conversation_state();
                let remaining = overall_deadline
                    .checked_duration_since(Instant::now())
                    .unwrap_or_default();
                if attempt == 0
                    && !saw_first_chunk
                    && is_recoverable_pre_first_token_error(&err)
                    && remaining >= MIN_PRE_FIRST_TOKEN_RECOVERY_BUDGET
                    && self.try_consume_auto_recovery_budget()
                {
                    tracing::warn!(
                        provider = %self.id,
                        model = %effective_model,
                        remaining_secs = remaining.as_secs(),
                        error = %err,
                        "attempting automatic WebView session recovery after pre-first-token stream failure"
                    );
                    if self
                        .transport
                        .recover_session(self.web_kind, &err.to_string())
                        .await
                    {
                        self.reset_conversation_state();
                        is_new_chat = true;
                        prompt = compose_full_context_prompt(&req.messages, &req.tools);
                        let (_, fresh_tool_hashes) =
                            compute_tool_hashes_and_diff(&req.tools, None);
                        tool_hashes = fresh_tool_hashes;
                        continue;
                    }
                }
                return Err(err);
            }

            let completion_tokens = completion_token_counter.finish();
            tracing::info!(
                provider = %self.id,
                model = %effective_model,
                attempt,
                is_new_chat,
                prompt_chars,
                lock_wait_ms,
                send_ms,
                ttft_ms = ?ttft_ms,
                turn_ms = turn_started.elapsed().as_millis() as u64,
                total_ms = request_started.elapsed().as_millis() as u64,
                completion_tokens,
                tool_calls = tool_calls.len(),
                "web account turn completed"
            );
            let usage = UsageStats {
                prompt_tokens,
                completion_tokens,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            };
            let finish_reason = if !tool_calls.is_empty() {
                Some("tool_calls".to_string())
            } else {
                Some("stop".to_string())
            };

            if let Some(ref cb) = on_event {
                cb(StreamEvent::Usage(usage));
                cb(StreamEvent::Done {
                    finish_reason: finish_reason.clone(),
                });
            }

            // Persist stateful conversation sync snapshot in-place (single lock, zero HashMap clones).
            let (last_system_hash, last_conversation_hash) = compute_split_hashes(&req.messages);
            let last_input_len = non_ephemeral_indices(&req.messages).len();
            let last_assistant_hash = hash_assistant_reply(&full_content, &tool_calls);
            let has_tools = !req.tools.is_empty();
            if let Ok(mut guard) = self.sync_state.lock() {
                let (mut known_tool_hashes, prev_has_sent_protocol) = if is_new_chat {
                    (HashMap::with_capacity(tool_hashes.len()), false)
                } else if let Some(prev) = guard.take() {
                    (prev.known_tool_hashes, prev.has_sent_tool_protocol)
                } else {
                    (HashMap::with_capacity(tool_hashes.len()), false)
                };
                known_tool_hashes.extend(tool_hashes);
                *guard = Some(ConversationSyncState {
                    last_system_hash,
                    last_conversation_hash,
                    last_input_len,
                    last_assistant_hash,
                    known_tool_hashes,
                    has_sent_tool_protocol: prev_has_sent_protocol || has_tools,
                    last_model_variant: model_variant,
                });
            }

            return Ok(NormalizedChatResponse {
                content: full_content,
                tool_calls,
                usage,
                finish_reason,
                model: effective_model,
            });
        }

        Err(GatewayError::Api {
            provider: self.id.clone(),
            status: 502,
            body: "web account retry loop exited unexpectedly".to_string(),
        })
    }
}

fn dispatch_parser_event(
    event: XmlParserEvent,
    full_content: &mut String,
    tool_calls: &mut Vec<ToolCall>,
    on_event: Option<&StreamEventCallback>,
) {
    match event {
        XmlParserEvent::TextDelta(delta) => {
            full_content.push_str(&delta);
            if let Some(cb) = on_event {
                cb(StreamEvent::TextDelta(delta));
            }
        }
        XmlParserEvent::ToolCall(tc) => {
            let index = tool_calls.len();
            if let Some(cb) = on_event {
                cb(StreamEvent::ToolCallDelta {
                    index,
                    id: tc.id.clone(),
                    name: Some(tc.name.clone()),
                    arguments_delta: tc.arguments.to_string(),
                });
            }
            tool_calls.push(tc);
        }
    }
}

#[async_trait]
impl GatewayBackend for WebAccountProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::WebAccount
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    async fn chat_normalized(
        &self,
        req: ChatRequest,
        opts: &GatewayRequestOptions,
    ) -> GatewayResult<NormalizedChatResponse> {
        self.execute_chat(req, opts, None).await
    }

    async fn chat_stream_normalized(
        &self,
        req: ChatRequest,
        opts: &GatewayRequestOptions,
        on_event: Option<StreamEventCallback>,
    ) -> GatewayResult<NormalizedChatResponse> {
        self.execute_chat(req, opts, on_event).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_transport::{WebAccountInfo, WebProviderStatus};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc;

    struct RecordingMockTransport {
        calls: StdMutex<Vec<(WebProviderKind, String, bool)>>,
        scripted: StdMutex<Vec<Vec<WebStreamEvent>>>,
        delay_ms: u64,
        in_flight: AtomicUsize,
        max_concurrent: AtomicUsize,
    }

    impl RecordingMockTransport {
        fn new(scripted: Vec<Vec<WebStreamEvent>>) -> Self {
            Self {
                calls: StdMutex::new(Vec::new()),
                scripted: StdMutex::new(scripted),
                delay_ms: 0,
                in_flight: AtomicUsize::new(0),
                max_concurrent: AtomicUsize::new(0),
            }
        }

        fn with_delay_ms(mut self, delay_ms: u64) -> Self {
            self.delay_ms = delay_ms;
            self
        }

        fn recorded_calls(&self) -> Vec<(WebProviderKind, String, bool)> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl WebSessionTransport for RecordingMockTransport {
        async fn send_prompt(
            &self,
            provider: WebProviderKind,
            _request_id: &str,
            prompt: &str,
            is_new_chat: bool,
        ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>> {
            let cur = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_concurrent.fetch_max(cur, Ordering::SeqCst);

            self.calls
                .lock()
                .unwrap()
                .push((provider, prompt.to_string(), is_new_chat));

            let events = {
                let mut guard = self.scripted.lock().unwrap();
                if guard.is_empty() {
                    vec![WebStreamEvent::Delta("ok".into()), WebStreamEvent::Done]
                } else {
                    guard.remove(0)
                }
            };

            let delay_ms = self.delay_ms;
            if delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            self.in_flight.fetch_sub(1, Ordering::SeqCst);

            let (tx, rx) = mpsc::channel(32);
            tokio::spawn(async move {
                for ev in events {
                    if tx.send(ev).await.is_err() {
                        break;
                    }
                }
            });
            Ok(rx)
        }

        async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
            WebAccountInfo {
                provider,
                status: WebProviderStatus::Connected,
                display_name: Some("test@corp.com".into()),
                last_verified_at: Some(1_700_000_000),
            }
        }
    }

    #[test]
    fn conversation_hash_detects_edits_and_prefix_extensions() {
        let m1 = vec![Message::system("sys"), Message::user("hello")];
        let m2 = vec![Message::system("sys"), Message::user("hello")];
        let m3 = vec![Message::system("sys"), Message::user("hello edited")];
        assert_eq!(
            compute_conversation_hash(&m1),
            compute_conversation_hash(&m2)
        );
        assert_ne!(
            compute_conversation_hash(&m1),
            compute_conversation_hash(&m3)
        );
    }

    #[tokio::test]
    async fn stateful_sync_uses_incremental_turn_for_tool_result_and_new_chat_on_branch() {
        let transport = Arc::new(RecordingMockTransport::new(vec![
            vec![
                WebStreamEvent::Delta("Checking... <eaa_tool>".into()),
                WebStreamEvent::Delta(
                    r#"{"name":"read_file","arguments":{"path":"a.txt"}}"#.into(),
                ),
                WebStreamEvent::Delta("</eaa_tool>".into()),
                WebStreamEvent::Done,
            ],
            vec![
                WebStreamEvent::Delta("The file says hello.".into()),
                WebStreamEvent::Done,
            ],
            vec![
                WebStreamEvent::Delta("Fresh branched answer.".into()),
                WebStreamEvent::Done,
            ],
        ]));

        let provider = WebAccountProvider::new(WebProviderKind::ChatGptWeb, transport.clone());
        let tools = vec![ToolSpec {
            name: "read_file".into(),
            description: "Read a file".into(),
            input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        }];

        // Turn 1: fresh chat -> is_new_chat = true
        let msgs_turn1 = vec![Message::system("You are EAA"), Message::user("Read a.txt")];
        let resp1 = provider
            .chat_normalized(
                ChatRequest {
                    messages: msgs_turn1.clone(),
                    tools: tools.clone(),
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(resp1.tool_calls.len(), 1);
        assert_eq!(resp1.tool_calls[0].name, "read_file");
        assert_eq!(resp1.finish_reason.as_deref(), Some("tool_calls"));
        assert!(resp1.usage.prompt_tokens > 0);
        assert!(resp1.usage.completion_tokens > 0);

        // Turn 2: direct extension with assistant + tool result -> is_new_chat = false
        let mut msgs_turn2 = msgs_turn1.clone();
        msgs_turn2.push(Message::assistant(resp1.content.clone(), resp1.tool_calls.clone()));
        msgs_turn2.push(Message::tool_result(
            "read_file",
            resp1.tool_calls[0].id.clone(),
            "hello",
        ));
        let resp2 = provider
            .chat_normalized(
                ChatRequest {
                    messages: msgs_turn2,
                    tools: tools.clone(),
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(resp2.content, "The file says hello.");
        assert!(resp2.tool_calls.is_empty());

        // Turn 3: edited/branched history -> is_new_chat = true
        let msgs_branched = vec![
            Message::system("You are EAA"),
            Message::user("Different question"),
        ];
        let resp3 = provider
            .chat_normalized(
                ChatRequest {
                    messages: msgs_branched,
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(resp3.content, "Fresh branched answer.");

        let calls = transport.recorded_calls();
        assert_eq!(calls.len(), 3);
        assert!(calls[0].2, "Turn 1 must be is_new_chat=true");
        assert!(calls[0].1.contains("<eaa_tool>"));
        assert!(!calls[1].2, "Turn 2 tool result must be is_new_chat=false");
        assert!(calls[1].1.contains("<eaa_tool_result"));
        assert!(!calls[1].1.contains("[System]"), "Incremental turn must not resend full system prompt");
        assert!(calls[2].2, "Turn 3 branched history must be is_new_chat=true");
    }

    #[tokio::test]
    async fn per_provider_mutex_serializes_concurrent_requests() {
        let transport = Arc::new(
            RecordingMockTransport::new(vec![
                vec![WebStreamEvent::Delta("first".into()), WebStreamEvent::Done],
                vec![WebStreamEvent::Delta("second".into()), WebStreamEvent::Done],
            ])
            .with_delay_ms(40),
        );
        let provider = Arc::new(WebAccountProvider::new(
            WebProviderKind::ClaudeWeb,
            transport.clone(),
        ));

        let p1 = provider.clone();
        let p2 = provider.clone();
        let opts1 = GatewayRequestOptions::default();
        let opts2 = GatewayRequestOptions::default();
        let (r1, r2) = tokio::join!(
            p1.chat_normalized(
                ChatRequest {
                    messages: vec![Message::user("q1")],
                    tools: vec![],
                },
                &opts1,
            ),
            p2.chat_normalized(
                ChatRequest {
                    messages: vec![Message::user("q2")],
                    tools: vec![],
                },
                &opts2,
            ),
        );
        assert!(r1.is_ok());
        assert!(r2.is_ok());
        assert_eq!(
            transport.max_concurrent.load(Ordering::SeqCst),
            1,
            "per-provider mutex must allow at most 1 in-flight request per WebView tab"
        );
    }

    #[tokio::test]
    async fn incremental_tool_changes_send_only_delta_without_repeating_protocol_header() {
        let transport = Arc::new(RecordingMockTransport::new(vec![
            vec![WebStreamEvent::Delta("Initial reply".into()), WebStreamEvent::Done],
            vec![WebStreamEvent::Delta("Second reply".into()), WebStreamEvent::Done],
            vec![WebStreamEvent::Delta("Third reply".into()), WebStreamEvent::Done],
        ]));
        let provider = WebAccountProvider::new(WebProviderKind::ChatGptWeb, transport.clone());

        let tool_a = ToolSpec {
            name: "read_file".into(),
            description: "Read a file".into(),
            input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
        };
        let tool_b = ToolSpec {
            name: "write_file".into(),
            description: "Write a file".into(),
            input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
        };

        let mut msgs = vec![Message::system("sys"), Message::user("turn 1")];
        let r1 = provider
            .chat_normalized(
                ChatRequest {
                    messages: msgs.clone(),
                    tools: vec![tool_a.clone()],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap();

        msgs.push(Message::assistant(r1.content, r1.tool_calls));
        msgs.push(Message::user("turn 2 with new tool_b"));
        let r2 = provider
            .chat_normalized(
                ChatRequest {
                    messages: msgs.clone(),
                    tools: vec![tool_a.clone(), tool_b.clone()],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap();

        msgs.push(Message::assistant(r2.content, r2.tool_calls));
        msgs.push(Message::user("turn 3 with subset [tool_b]"));
        provider
            .chat_normalized(
                ChatRequest {
                    messages: msgs,
                    tools: vec![tool_b],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap();

        let calls = transport.recorded_calls();
        assert_eq!(calls.len(), 3);
        assert!(calls[0].2);
        assert!(calls[0].1.contains("## Tools (EAA XML Protocol)"));
        assert!(calls[0].1.contains("read_file(path: string)"));

        assert!(!calls[1].2);
        assert!(calls[1].1.contains("[Additional Tools]"));
        assert!(calls[1].1.contains("write_file(path: string)"));
        assert!(!calls[1].1.contains("read_file("));
        assert!(!calls[1].1.contains("## Tools (EAA XML Protocol)"));

        assert!(!calls[2].2);
        assert!(!calls[2].1.contains("[Additional Tools]"));
        assert!(!calls[2].1.contains("## Tools (EAA XML Protocol)"));
    }

    #[tokio::test]
    async fn system_prompt_drift_keeps_incremental_session_and_hint_emitted_once_per_batch() {
        let transport = Arc::new(RecordingMockTransport::new(vec![
            vec![WebStreamEvent::Delta("turn1 ok".into()), WebStreamEvent::Done],
            vec![WebStreamEvent::Delta("turn2 ok".into()), WebStreamEvent::Done],
            vec![WebStreamEvent::Error("tab crashed".into())],
            vec![WebStreamEvent::Delta("turn4 fresh".into()), WebStreamEvent::Done],
        ]));
        let provider = WebAccountProvider::new(WebProviderKind::GeminiWeb, transport.clone());

        let m1 = vec![Message::system("sys v1"), Message::user("hello")];
        let r1 = provider
            .chat_normalized(
                ChatRequest {
                    messages: m1.clone(),
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap();

        // Turn 2: system prompt changed to "sys v2" + two parallel tool results appended.
        // Because conversation hash is separated from system hash, it must stay incremental (is_new_chat=false)
        // and emit TOOL_RESULT_CONTINUATION_HINT only ONCE for the batch of 2 tool results!
        let m2 = vec![
            Message::system("sys v2 (dynamic tool hint changed)"),
            Message::user("hello"),
            Message::assistant(r1.content, r1.tool_calls),
            Message::tool_result("tool_a", Some("id_1".into()), "res_a"),
            Message::tool_result("tool_b", Some("id_2".into()), "res_b"),
        ];
        let r2 = provider
            .chat_normalized(
                ChatRequest {
                    messages: m2.clone(),
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap();

        // Turn 3: incremental turn fails -> sync_state must be reset!
        let mut m3 = m2.clone();
        m3.push(Message::assistant(r2.content, r2.tool_calls));
        m3.push(Message::user("next"));
        let err = provider
            .chat_normalized(
                ChatRequest {
                    messages: m3.clone(),
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await;
        assert!(err.is_err());

        // Turn 4: after incremental failure, must start a fresh chat (is_new_chat=true).
        provider
            .chat_normalized(
                ChatRequest {
                    messages: m3,
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap();

        let calls = transport.recorded_calls();
        assert_eq!(calls.len(), 4);
        assert!(calls[0].2, "turn 1 new chat");
        assert!(!calls[1].2, "turn 2 must stay incremental despite system drift");
        assert_eq!(
            calls[1].1.matches(TOOL_RESULT_CONTINUATION_HINT).count(),
            1,
            "continuation hint must be emitted once per batch, not repeated per tool result"
        );
        assert!(calls[3].2, "turn 4 must be fresh chat after turn 3 incremental failure");
    }

    #[tokio::test]
    async fn first_token_timeout_allows_thinking_delay_longer_than_chunk_idle_timeout() {
        struct DelayedFirstTokenTransport {
            first_delay_ms: u64,
        }

        #[async_trait]
        impl WebSessionTransport for DelayedFirstTokenTransport {
            async fn send_prompt(
                &self,
                _provider: WebProviderKind,
                _request_id: &str,
                _prompt: &str,
                _is_new_chat: bool,
            ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>> {
                let delay = self.first_delay_ms;
                let (tx, rx) = mpsc::channel(8);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    let _ = tx.send(WebStreamEvent::Delta("thought complete".into())).await;
                    let _ = tx.send(WebStreamEvent::Done).await;
                });
                Ok(rx)
            }

            async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
                WebAccountInfo {
                    provider,
                    status: WebProviderStatus::Connected,
                    display_name: Some("Gemini".into()),
                    last_verified_at: Some(1_700_000_000),
                }
            }
        }

        // First token arrives after 1200ms > chunk_idle_timeout (1s), but < first_token_timeout (3s).
        let transport = Arc::new(DelayedFirstTokenTransport {
            first_delay_ms: 1_200,
        });
        let provider = WebAccountProvider::new(WebProviderKind::GeminiWeb, transport)
            .with_timeout_secs(5)
            .with_first_token_timeout_secs(3)
            .with_chunk_idle_timeout_secs(1);

        let resp = provider
            .chat_normalized(
                ChatRequest {
                    messages: vec![Message::user("think deeply")],
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .expect("thinking model should not prematurely time out before first token");
        assert_eq!(resp.content, "thought complete");
    }

    #[tokio::test]
    async fn first_token_timeout_reports_ttft_phase_in_error_message() {
        struct SilentWebTransport;

        #[async_trait]
        impl WebSessionTransport for SilentWebTransport {
            async fn send_prompt(
                &self,
                _provider: WebProviderKind,
                _request_id: &str,
                _prompt: &str,
                _is_new_chat: bool,
            ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>> {
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    drop(tx);
                });
                Ok(rx)
            }

            async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
                WebAccountInfo {
                    provider,
                    status: WebProviderStatus::Connected,
                    display_name: Some("Gemini".into()),
                    last_verified_at: Some(1_700_000_000),
                }
            }
        }

        let provider = WebAccountProvider::new(WebProviderKind::GeminiWeb, Arc::new(SilentWebTransport))
            .with_timeout_secs(3)
            .with_first_token_timeout_secs(1)
            .with_chunk_idle_timeout_secs(1);

        let err = provider
            .chat_normalized(
                ChatRequest {
                    messages: vec![Message::user("hello")],
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            matches!(err, GatewayError::TimeoutDetail { timeout_secs: 1, .. }),
            "expected TimeoutDetail, got: {err:?}"
        );
        assert!(
            msg.contains("first token (TTFT)"),
            "expected TTFT phase diagnostic, got: {msg}"
        );
    }

    #[tokio::test]
    async fn heartbeat_keeps_turn_alive_past_ttft_without_polluting_content() {
        struct HeartbeatTransport {
            heartbeats_before_delta: usize,
            interval_ms: u64,
        }

        #[async_trait]
        impl WebSessionTransport for HeartbeatTransport {
            async fn send_prompt(
                &self,
                _provider: WebProviderKind,
                _request_id: &str,
                _prompt: &str,
                _is_new_chat: bool,
            ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>> {
                let count = self.heartbeats_before_delta;
                let interval_ms = self.interval_ms;
                let (tx, rx) = mpsc::channel(16);
                tokio::spawn(async move {
                    for _ in 0..count {
                        tokio::time::sleep(Duration::from_millis(interval_ms)).await;
                        if tx.send(WebStreamEvent::Heartbeat).await.is_err() {
                            return;
                        }
                    }
                    let _ = tx.send(WebStreamEvent::Delta("final thought".into())).await;
                    let _ = tx.send(WebStreamEvent::Done).await;
                });
                Ok(rx)
            }

            async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
                WebAccountInfo {
                    provider,
                    status: WebProviderStatus::Connected,
                    display_name: Some("Gemini".into()),
                    last_verified_at: Some(1_700_000_000),
                }
            }
        }

        // Total wait ~1600ms (4 * 400ms) exceeds first_token_timeout_secs (1s),
        // but stays within overall timeout_secs (5s).
        let transport = Arc::new(HeartbeatTransport {
            heartbeats_before_delta: 4,
            interval_ms: 400,
        });
        let provider = WebAccountProvider::new(WebProviderKind::GeminiWeb, transport)
            .with_timeout_secs(5)
            .with_first_token_timeout_secs(1)
            .with_chunk_idle_timeout_secs(1);

        let resp = provider
            .chat_normalized(
                ChatRequest {
                    messages: vec![Message::user("think")],
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .expect("heartbeats should keep turn alive past TTFT timeout");
        assert_eq!(resp.content, "final thought");
        assert_eq!(resp.usage.completion_tokens, estimate_tokens_local("final thought"));

        // Infinite heartbeats must still fail at overall_deadline and report total elapsed
        // turn duration rather than the truncated final step_timeout.
        let infinite_transport = Arc::new(HeartbeatTransport {
            heartbeats_before_delta: 50,
            interval_ms: 300,
        });
        let bounded = WebAccountProvider::new(WebProviderKind::GeminiWeb, infinite_transport)
            .with_timeout_secs(2)
            .with_first_token_timeout_secs(1)
            .with_chunk_idle_timeout_secs(1);
        let err = bounded
            .chat_normalized(
                ChatRequest {
                    messages: vec![Message::user("stuck thinking")],
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap_err();
        match err {
            GatewayError::TimeoutDetail {
                timeout_secs,
                ref phase,
                ..
            } => {
                assert!(
                    timeout_secs >= 2,
                    "expected total elapsed >= 2s after heartbeats, got {timeout_secs}s (phase={phase})"
                );
                assert!(
                    phase.contains("first token (TTFT)") || phase.contains("overall turn deadline"),
                    "unexpected phase diagnostic: {phase}"
                );
            }
            other => panic!("expected TimeoutDetail when overall_deadline expires, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn heartbeat_ttft_expiry_reports_total_elapsed_not_final_step_timeout() {
        struct StalledHeartbeatTransport;

        #[async_trait]
        impl WebSessionTransport for StalledHeartbeatTransport {
            async fn send_prompt(
                &self,
                _provider: WebProviderKind,
                _request_id: &str,
                _prompt: &str,
                _is_new_chat: bool,
            ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>> {
                let (tx, rx) = mpsc::channel(8);
                tokio::spawn(async move {
                    // Heartbeat at ~1.6s keeps turn alive past the 2s cap, then goes silent so the
                    // final step_timeout is truncated to ~1.4s (< 2s) out of a 3s overall budget.
                    tokio::time::sleep(Duration::from_millis(1600)).await;
                    let _ = tx.send(WebStreamEvent::Heartbeat).await;
                    tokio::time::sleep(Duration::from_secs(5)).await;
                });
                Ok(rx)
            }

            async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
                WebAccountInfo {
                    provider,
                    status: WebProviderStatus::Connected,
                    display_name: Some("Gemini".into()),
                    last_verified_at: Some(1_700_000_000),
                }
            }
        }

        let provider =
            WebAccountProvider::new(WebProviderKind::GeminiWeb, Arc::new(StalledHeartbeatTransport))
                .with_timeout_secs(3)
                .with_first_token_timeout_secs(2)
                .with_chunk_idle_timeout_secs(2);
        let err = provider
            .chat_normalized(
                ChatRequest {
                    messages: vec![Message::user("slow start")],
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap_err();
        match err {
            GatewayError::TimeoutDetail {
                timeout_secs,
                ref phase,
                ..
            } => {
                assert!(
                    timeout_secs >= 2,
                    "expected total elapsed >= 2s (not final truncated step_timeout), got {timeout_secs}s"
                );
                assert!(
                    phase.contains("first token (TTFT)"),
                    "expected TTFT phase diagnostic, got: {phase}"
                );
            }
            other => panic!("expected TimeoutDetail, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn recoverable_pre_first_token_error_triggers_single_recovery_and_retries_fresh_chat() {
        struct RecoveryMockTransport {
            scripted: StdMutex<Vec<Vec<WebStreamEvent>>>,
            calls: StdMutex<Vec<(WebProviderKind, String, bool)>>,
            recover_calls: AtomicUsize,
            recover_ok: bool,
        }

        #[async_trait]
        impl WebSessionTransport for RecoveryMockTransport {
            async fn send_prompt(
                &self,
                provider: WebProviderKind,
                _request_id: &str,
                prompt: &str,
                is_new_chat: bool,
            ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>> {
                self.calls
                    .lock()
                    .unwrap()
                    .push((provider, prompt.to_string(), is_new_chat));
                let events = {
                    let mut guard = self.scripted.lock().unwrap();
                    if guard.is_empty() {
                        vec![WebStreamEvent::Delta("ok".into()), WebStreamEvent::Done]
                    } else {
                        guard.remove(0)
                    }
                };
                let (tx, rx) = mpsc::channel(16);
                tokio::spawn(async move {
                    for ev in events {
                        if tx.send(ev).await.is_err() {
                            break;
                        }
                    }
                });
                Ok(rx)
            }

            async fn recover_session(&self, _provider: WebProviderKind, _reason: &str) -> bool {
                self.recover_calls.fetch_add(1, Ordering::SeqCst);
                self.recover_ok
            }

            async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
                WebAccountInfo {
                    provider,
                    status: WebProviderStatus::Connected,
                    display_name: Some("Gemini".into()),
                    last_verified_at: Some(1_700_000_000),
                }
            }
        }

        // Case (b): Turn 1 succeeds, Turn 2 hits STREAM_START_TIMEOUT before first chunk ->
        // triggers exactly 1 recover_session call and retries with is_new_chat = true.
        let transport = Arc::new(RecoveryMockTransport {
            scripted: StdMutex::new(vec![
                vec![WebStreamEvent::Delta("turn1".into()), WebStreamEvent::Done],
                vec![WebStreamEvent::Error("STREAM_START_TIMEOUT".into())],
                vec![
                    WebStreamEvent::Delta("recovered".into()),
                    WebStreamEvent::Done,
                ],
            ]),
            calls: StdMutex::new(Vec::new()),
            recover_calls: AtomicUsize::new(0),
            recover_ok: true,
        });
        let provider = WebAccountProvider::new(WebProviderKind::GeminiWeb, transport.clone())
            .with_timeout_secs(30);

        let mut msgs = vec![Message::system("sys"), Message::user("q1")];
        let r1 = provider
            .chat_normalized(
                ChatRequest {
                    messages: msgs.clone(),
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap();
        msgs.push(Message::assistant(r1.content, vec![]));
        msgs.push(Message::user("q2"));

        let r2 = provider
            .chat_normalized(
                ChatRequest {
                    messages: msgs,
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap();
        assert_eq!(r2.content, "recovered");
        assert_eq!(transport.recover_calls.load(Ordering::SeqCst), 1);
        {
            let calls = transport.calls.lock().unwrap();
            assert_eq!(calls.len(), 3);
            assert!(calls[0].2);
            assert!(!calls[1].2);
            assert!(calls[2].2, "retry after recovery must use is_new_chat = true");
            assert!(calls[2].1.contains("q1"));
            assert!(calls[2].1.contains("q2"));
        }

        // If recover_session returns false, do not retry.
        let no_recover = Arc::new(RecoveryMockTransport {
            scripted: StdMutex::new(vec![vec![WebStreamEvent::Error(
                "STREAM_START_TIMEOUT".into(),
            )]]),
            calls: StdMutex::new(Vec::new()),
            recover_calls: AtomicUsize::new(0),
            recover_ok: false,
        });
        let p_no_recover =
            WebAccountProvider::new(WebProviderKind::GeminiWeb, no_recover.clone())
                .with_timeout_secs(30);
        let err = p_no_recover
            .chat_normalized(
                ChatRequest {
                    messages: vec![Message::user("q")],
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, GatewayError::Api { .. }));
        assert_eq!(no_recover.recover_calls.load(Ordering::SeqCst), 1);
        assert_eq!(no_recover.calls.lock().unwrap().len(), 1);

        // Case (c): AuthRequired and RateLimited NEVER trigger recover_session.
        for ev in [
            WebStreamEvent::AuthRequired,
            WebStreamEvent::RateLimited {
                retry_after_secs: Some(30),
            },
        ] {
            let t = Arc::new(RecoveryMockTransport {
                scripted: StdMutex::new(vec![vec![ev]]),
                calls: StdMutex::new(Vec::new()),
                recover_calls: AtomicUsize::new(0),
                recover_ok: true,
            });
            let p = WebAccountProvider::new(WebProviderKind::ChatGptWeb, t.clone())
                .with_timeout_secs(30);
            let _ = p
                .chat_normalized(
                    ChatRequest {
                        messages: vec![Message::user("q")],
                        tools: vec![],
                    },
                    &GatewayRequestOptions::default(),
                )
                .await
                .unwrap_err();
            assert_eq!(t.recover_calls.load(Ordering::SeqCst), 0);
            assert_eq!(t.calls.lock().unwrap().len(), 1);
        }

        // Case (d): Mid-stream errors AFTER first token NEVER trigger recover_session.
        let mid = Arc::new(RecoveryMockTransport {
            scripted: StdMutex::new(vec![vec![
                WebStreamEvent::Delta("first chunk".into()),
                WebStreamEvent::Error("STREAM_START_TIMEOUT".into()),
            ]]),
            calls: StdMutex::new(Vec::new()),
            recover_calls: AtomicUsize::new(0),
            recover_ok: true,
        });
        let p_mid = WebAccountProvider::new(WebProviderKind::ClaudeWeb, mid.clone())
            .with_timeout_secs(30);
        let _ = p_mid
            .chat_normalized(
                ChatRequest {
                    messages: vec![Message::user("q")],
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap_err();
        assert_eq!(mid.recover_calls.load(Ordering::SeqCst), 0);
        assert_eq!(mid.calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn recoverable_error_classifier_respects_error_variants_and_codes() {
        assert!(is_recoverable_pre_first_token_error(&GatewayError::Timeout {
            provider: "web".into(),
            timeout_secs: 90,
        }));
        assert!(is_recoverable_pre_first_token_error(
            &GatewayError::TimeoutDetail {
                provider: "web".into(),
                timeout_secs: 90,
                phase: "waiting for first token (TTFT) from WebView tab".into(),
            }
        ));
        assert!(!is_recoverable_pre_first_token_error(
            &GatewayError::TimeoutDetail {
                provider: "web".into(),
                timeout_secs: 600,
                phase: "waiting in per-tab queue behind another active turn".into(),
            }
        ));
        assert!(!is_recoverable_pre_first_token_error(
            &GatewayError::TimeoutDetail {
                provider: "web".into(),
                timeout_secs: 20,
                phase: format!(
                    "waiting for WebView readiness ({WEB_RECOVERY_ALREADY_ATTEMPTED_MARKER})"
                ),
            }
        ));
        assert!(is_recoverable_pre_first_token_error(
            &GatewayError::TimeoutDetail {
                provider: "web".into(),
                timeout_secs: 120,
                phase: format_timeout_phase_with_queue_wait(
                    "waiting for first token (TTFT) from WebView tab",
                    114_500,
                ),
            }
        ));
        for code in RECOVERABLE_BRIDGE_ERROR_CODES {
            assert!(is_recoverable_pre_first_token_error(&GatewayError::Api {
                provider: "web".into(),
                status: 502,
                body: format!("bridge failed: {code}"),
            }));
        }
        assert!(!is_recoverable_pre_first_token_error(&GatewayError::Api {
            provider: "web".into(),
            status: 400,
            body: "STREAM_START_TIMEOUT".into(),
        }));
        assert!(!is_recoverable_pre_first_token_error(&GatewayError::Api {
            provider: "web".into(),
            status: 502,
            body: "some non-recoverable backend error".into(),
        }));
        assert!(!is_recoverable_pre_first_token_error(
            &GatewayError::AuthenticationRequired {
                provider: "web".into(),
                message: "login".into(),
            }
        ));
        assert!(!is_recoverable_pre_first_token_error(
            &GatewayError::RateLimited {
                provider: "web".into(),
                retry_after_secs: Some(10),
                message: "limit".into(),
            }
        ));
    }

    #[test]
    fn tab_concurrency_key_separates_providers_and_custom_accounts() {
        struct DummyTransport;
        #[async_trait]
        impl WebSessionTransport for DummyTransport {
            async fn send_prompt(
                &self,
                _provider: WebProviderKind,
                _request_id: &str,
                _prompt: &str,
                _is_new_chat: bool,
            ) -> GatewayResult<tokio::sync::mpsc::Receiver<WebStreamEvent>> {
                let (_tx, rx) = tokio::sync::mpsc::channel(1);
                Ok(rx)
            }

            async fn check_status(
                &self,
                provider: WebProviderKind,
            ) -> crate::web_transport::WebAccountInfo {
                crate::web_transport::WebAccountInfo {
                    provider,
                    status: crate::web_transport::WebProviderStatus::Connected,
                    display_name: None,
                    last_verified_at: None,
                }
            }
        }

        let transport: Arc<dyn WebSessionTransport> = Arc::new(DummyTransport);
        let chatgpt = WebAccountProvider::new(WebProviderKind::ChatGptWeb, Arc::clone(&transport));
        let gemini = WebAccountProvider::new(WebProviderKind::GeminiWeb, Arc::clone(&transport));
        let claude = WebAccountProvider::new(WebProviderKind::ClaudeWeb, Arc::clone(&transport));
        let chatgpt_work = WebAccountProvider::new(WebProviderKind::ChatGptWeb, transport)
            .with_id_and_model("chatgpt-work", "web/chatgpt-default");

        assert_eq!(chatgpt.tab_concurrency_key(), "web:chatgpt_web");
        assert_eq!(gemini.tab_concurrency_key(), "web:gemini_web");
        assert_eq!(claude.tab_concurrency_key(), "web:claude_web");
        assert_eq!(
            chatgpt_work.tab_concurrency_key(),
            "web:chatgpt_web:chatgpt-work"
        );
        assert_ne!(chatgpt.tab_concurrency_key(), gemini.tab_concurrency_key());
        assert_ne!(
            chatgpt.tab_concurrency_key(),
            chatgpt_work.tab_concurrency_key()
        );
    }

    #[tokio::test]
    async fn web_stream_replace_event_rebuilds_clean_content_without_url_corruption() {
        let transport = Arc::new(RecordingMockTransport::new(vec![vec![
            WebStreamEvent::Delta(
                "Theo [VTC News]([https://vtcnews.vn/gia-dau-](https://vtcnews.vn/gia-dau-)".into(),
            ),
            WebStreamEvent::Replace(
                "Theo [VTC News](https://vtcnews.vn/gia-dau-28-12.html) hôm nay.".into(),
            ),
            WebStreamEvent::Done,
        ]]));
        let provider = WebAccountProvider::new(WebProviderKind::GeminiWeb, transport);
        let req = ChatRequest {
            messages: vec![Message::user("check oil price")],
            tools: Vec::new(),
        };
        let resp = provider
            .chat_normalized(req, &GatewayRequestOptions::default())
            .await
            .expect("replace snapshot stream should succeed");
        assert_eq!(
            resp.content,
            "Theo [VTC News](https://vtcnews.vn/gia-dau-28-12.html) hôm nay."
        );
    }

    #[tokio::test]
    async fn ephemeral_turn_context_preserves_incremental_web_session() {
        let transport = Arc::new(RecordingMockTransport::new(vec![
            vec![WebStreamEvent::Delta("step 1".into()), WebStreamEvent::Done],
            vec![WebStreamEvent::Delta("step 2".into()), WebStreamEvent::Done],
            vec![WebStreamEvent::Delta("step 3".into()), WebStreamEvent::Done],
        ]));
        let provider = WebAccountProvider::new(WebProviderKind::ChatGptWeb, transport.clone());

        // Turn 1 includes trailing ephemeral [Turn Context]
        let m1 = vec![
            Message::system("sys"),
            Message::user("draw wall"),
            Message::user("[Turn Context]\n<relevant_subtools>cad.line</relevant_subtools>"),
        ];
        let r1 = provider
            .chat_normalized(
                ChatRequest {
                    messages: m1,
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap();

        // Turn 2: Turn 1's [Turn Context] was removed, assistant+tool appended, new [Turn Context] added
        let m2 = vec![
            Message::system("sys"),
            Message::user("draw wall"),
            Message::assistant(r1.content, r1.tool_calls),
            Message::tool_result("cad__execute", Some("c1".into()), "ok_r1"),
            Message::user("[Turn Context]\n<relevant_subtools>cad.save</relevant_subtools>"),
        ];
        let r2 = provider
            .chat_normalized(
                ChatRequest {
                    messages: m2,
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap();

        // Turn 3: Turn 2's [Turn Context] was removed, no new [Turn Context]
        let m3 = vec![
            Message::system("sys"),
            Message::user("draw wall"),
            Message::assistant("step 1", vec![]),
            Message::tool_result("cad__execute", Some("c1".into()), "ok_r1"),
            Message::assistant(r2.content, r2.tool_calls),
            Message::tool_result("cad__save", Some("c2".into()), "saved_r2"),
        ];
        provider
            .chat_normalized(
                ChatRequest {
                    messages: m3,
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap();

        let calls = transport.recorded_calls();
        assert_eq!(calls.len(), 3);
        assert!(calls[0].2, "turn 1 must be new chat");
        assert!(
            !calls[1].2,
            "turn 2 must stay incremental after dropping Turn 1 [Turn Context]"
        );
        assert!(calls[1].1.contains("ok_r1"));
        assert!(calls[1].1.contains("cad.save"));
        assert!(!calls[1].1.contains("[System]"));
        assert!(!calls[1].1.contains("cad.line"));
        assert!(
            !calls[2].2,
            "turn 3 must stay incremental after dropping Turn 2 [Turn Context]"
        );
        assert!(calls[2].1.contains("saved_r2"));
        assert!(!calls[2].1.contains("[System]"));
    }

    #[tokio::test]
    async fn transport_recovery_already_attempted_prevents_second_recover_session() {
        struct AlreadyRecoveredTransport {
            send_calls: AtomicUsize,
            recover_calls: AtomicUsize,
        }

        #[async_trait]
        impl WebSessionTransport for AlreadyRecoveredTransport {
            async fn send_prompt(
                &self,
                provider: WebProviderKind,
                _request_id: &str,
                _prompt: &str,
                _is_new_chat: bool,
            ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>> {
                self.send_calls.fetch_add(1, Ordering::SeqCst);
                Err(GatewayError::TimeoutDetail {
                    provider: provider.as_str().to_string(),
                    timeout_secs: 20,
                    phase: format!(
                        "waiting for WebView readiness ({WEB_RECOVERY_ALREADY_ATTEMPTED_MARKER})"
                    ),
                })
            }

            async fn recover_session(&self, _provider: WebProviderKind, _reason: &str) -> bool {
                self.recover_calls.fetch_add(1, Ordering::SeqCst);
                true
            }

            async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
                WebAccountInfo {
                    provider,
                    status: WebProviderStatus::Connected,
                    display_name: Some("Gemini".into()),
                    last_verified_at: Some(1_700_000_000),
                }
            }
        }

        let transport = Arc::new(AlreadyRecoveredTransport {
            send_calls: AtomicUsize::new(0),
            recover_calls: AtomicUsize::new(0),
        });
        let provider = WebAccountProvider::new(WebProviderKind::GeminiWeb, transport.clone())
            .with_timeout_secs(120);

        let err = provider
            .chat_normalized(
                ChatRequest {
                    messages: vec![Message::user("hello")],
                    tools: vec![],
                },
                &GatewayRequestOptions::default(),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, GatewayError::TimeoutDetail { .. }));
        assert_eq!(transport.send_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            transport.recover_calls.load(Ordering::SeqCst),
            0,
            "must not trigger a second recover_session after transport already recovered"
        );
    }

    #[tokio::test]
    async fn auth_required_stream_event_preserves_status_and_auth_reason() {
        struct StatusAwareAuthTransport {
            status: WebProviderStatus,
        }

        #[async_trait]
        impl WebSessionTransport for StatusAwareAuthTransport {
            async fn send_prompt(
                &self,
                _provider: WebProviderKind,
                _request_id: &str,
                _prompt: &str,
                _is_new_chat: bool,
            ) -> GatewayResult<mpsc::Receiver<WebStreamEvent>> {
                let (tx, rx) = mpsc::channel(4);
                let _ = tx.send(WebStreamEvent::AuthRequired).await;
                Ok(rx)
            }

            async fn check_status(&self, provider: WebProviderKind) -> WebAccountInfo {
                WebAccountInfo {
                    provider,
                    status: self.status,
                    display_name: Some("Gemini".into()),
                    last_verified_at: None,
                }
            }
        }

        for (status, expected_reason) in [
            (
                WebProviderStatus::RequiresAttention,
                "auth_reason=session_requires_attention",
            ),
            (
                WebProviderStatus::Connected,
                "auth_reason=bridge_auth_required",
            ),
        ] {
            let provider = WebAccountProvider::new(
                WebProviderKind::GeminiWeb,
                Arc::new(StatusAwareAuthTransport { status }),
            );
            let err = provider
                .chat_normalized(
                    ChatRequest {
                        messages: vec![Message::user("hi")],
                        tools: vec![],
                    },
                    &GatewayRequestOptions::default(),
                )
                .await
                .unwrap_err();
            match err {
                GatewayError::AuthenticationRequired { message, .. } => {
                    assert!(
                        message.contains(&format!("status={}", status.as_str())),
                        "missing status in message: {message}"
                    );
                    assert!(
                        message.contains(expected_reason),
                        "missing auth_reason in message: {message}"
                    );
                }
                other => panic!("expected AuthenticationRequired, got: {other:?}"),
            }
        }
    }

    #[test]
    fn queue_wait_phase_formatting_reports_only_above_threshold() {
        assert_eq!(
            format_timeout_phase_with_queue_wait("waiting for first token (TTFT)", 0),
            "waiting for first token (TTFT)"
        );
        assert_eq!(
            format_timeout_phase_with_queue_wait(
                "waiting for first token (TTFT)",
                QUEUE_WAIT_REPORT_THRESHOLD_MS,
            ),
            "waiting for first token (TTFT)"
        );
        assert_eq!(
            format_timeout_phase_with_queue_wait(
                "waiting for first token (TTFT) from WebView tab",
                114_500,
            ),
            "waiting for first token (TTFT) from WebView tab; queued 114.5s in per-tab queue"
        );
    }
}
