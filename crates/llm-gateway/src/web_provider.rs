use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use agent_llm::ChatRequest;
use agent_types::{Message, MessageRole, ToolCall, ToolSpec};
use async_trait::async_trait;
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
    WebProviderKind, WebSessionTransport, WebStreamEvent, estimate_tokens_local,
};

pub const DEFAULT_WEB_PROVIDER_TIMEOUT_SECS: u64 = 120;
pub const DEFAULT_WEB_CHUNK_IDLE_TIMEOUT_SECS: u64 = 45;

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

/// Computes separate BLAKE3 hashes for leading system messages vs non-system conversation
/// messages so dynamic per-turn system prompt updates do not force a full new web chat.
fn compute_split_hashes(messages: &[Message]) -> (String, String) {
    let mut sys_hasher = blake3::Hasher::new();
    let mut conv_hasher = blake3::Hasher::new();
    let mut sys_count = 0u64;
    let mut conv_count = 0u64;
    for msg in messages {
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

fn hash_message(hasher: &mut blake3::Hasher, msg: &Message) {
    let role_tag = match msg.role {
        MessageRole::System => b"system" as &[u8],
        MessageRole::User => b"user",
        MessageRole::Assistant => b"assistant",
        MessageRole::Tool => b"tool",
    };
    hasher.update(role_tag);
    hasher.update(b"\x1f");
    hasher.update(msg.content.as_bytes());
    hasher.update(b"\x1f");
    if let Some(ref name) = msg.tool_name {
        hasher.update(name.as_bytes());
    }
    hasher.update(b"\x1f");
    if let Some(ref id) = msg.tool_call_id {
        hasher.update(id.as_bytes());
    }
    hasher.update(b"\x1f");
    hasher.update(&(msg.tool_calls.len() as u64).to_le_bytes());
    for tc in &msg.tool_calls {
        hasher.update(tc.name.as_bytes());
        hasher.update(b"\x1e");
        let args_str = serde_json::to_string(&tc.arguments).unwrap_or_default();
        hasher.update(args_str.as_bytes());
        hasher.update(b"\x1e");
    }
    hasher.update(b"\x1d");
}

fn hash_assistant_reply(content: &str, tool_calls: &[ToolCall]) -> String {
    let msg = Message::assistant(content.to_string(), tool_calls.to_vec());
    let mut hasher = blake3::Hasher::new();
    hash_message(&mut hasher, &msg);
    hasher.finalize().to_hex().to_string()
}

fn hash_single_tool(tool: &ToolSpec) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(tool.name.as_bytes());
    hasher.update(b"\x1f");
    hasher.update(tool.description.as_bytes());
    hasher.update(b"\x1f");
    let schema_str = serde_json::to_string(&tool.input_schema).unwrap_or_default();
    hasher.update(schema_str.as_bytes());
    hasher.finalize().to_hex().to_string()
}

fn collect_tool_hashes(tools: &[ToolSpec]) -> HashMap<String, String> {
    let mut map = HashMap::with_capacity(tools.len());
    for t in tools {
        map.insert(t.name.clone(), hash_single_tool(t));
    }
    map
}

fn diff_changed_tools<'a>(
    tools: &'a [ToolSpec],
    known_tool_hashes: &HashMap<String, String>,
) -> Vec<ToolSpec> {
    let mut changed = Vec::new();
    for t in tools {
        let h = hash_single_tool(t);
        if known_tool_hashes.get(&t.name) != Some(&h) {
            changed.push(t.clone());
        }
    }
    changed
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

fn render_single_message(msg: &Message) -> String {
    match msg.role {
        MessageRole::System => format!("[System]\n{}", msg.content),
        MessageRole::User => format!("[User]\n{}", msg.content),
        MessageRole::Assistant => {
            let mut out = String::new();
            if !msg.content.trim().is_empty() {
                out.push_str(&format!("[Assistant]\n{}", msg.content));
            }
            for tc in &msg.tool_calls {
                let payload = serde_json::json!({
                    "name": tc.name,
                    "arguments": tc.arguments,
                });
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&format!(
                    "[Assistant Tool Call]\n<eaa_tool>\n{}\n</eaa_tool>",
                    payload
                ));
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

    pub fn web_kind(&self) -> WebProviderKind {
        self.web_kind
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
        self.prepare_prompt_for_model(req, WebProviderKind::extract_model_variant(&self.model).as_deref())
    }

    fn prepare_prompt_for_model(
        &self,
        req: &ChatRequest,
        model_variant: Option<&str>,
    ) -> (bool, String) {
        let state_opt = self
            .sync_state
            .lock()
            .ok()
            .and_then(|guard| guard.clone());

        if let Some(state) = state_opt
            && state.last_model_variant.as_deref() == model_variant
            && req.messages.len() > state.last_input_len
        {
            let (prefix_sys_hash, prefix_conv_hash) =
                compute_split_hashes(&req.messages[..state.last_input_len]);
            if prefix_conv_hash == state.last_conversation_hash {
                if prefix_sys_hash != state.last_system_hash {
                    tracing::debug!(
                        provider = %self.id,
                        "system prompt drifted but conversation prefix matched; keeping incremental web session"
                    );
                }
                // Check if the message right after the previous input is the assistant reply
                // we returned (normal orchestrator loop: [..., Assistant(ours), Tool/User...]).
                let next_msg = &req.messages[state.last_input_len];
                if next_msg.role == MessageRole::Assistant {
                    let next_hash =
                        hash_assistant_reply(&next_msg.content, &next_msg.tool_calls);
                    if next_hash == state.last_assistant_hash
                        && req.messages.len() > state.last_input_len + 1
                    {
                        let new_msgs = &req.messages[state.last_input_len + 1..];
                        let delta_tools =
                            diff_changed_tools(&req.tools, &state.known_tool_hashes);
                        let prompt = compose_incremental_prompt_with_delta(
                            new_msgs,
                            &delta_tools,
                            !state.has_sent_tool_protocol,
                        );
                        return (false, prompt);
                    }
                } else {
                    // Caller appended a new message directly without echoing our assistant turn.
                    let new_msgs = &req.messages[state.last_input_len..];
                    let delta_tools = diff_changed_tools(&req.tools, &state.known_tool_hashes);
                    let prompt = compose_incremental_prompt_with_delta(
                        new_msgs,
                        &delta_tools,
                        !state.has_sent_tool_protocol,
                    );
                    return (false, prompt);
                }
            }
        }

        let prompt = compose_full_context_prompt(&req.messages, &req.tools);
        (true, prompt)
    }

    async fn execute_chat(
        &self,
        req: ChatRequest,
        opts: &GatewayRequestOptions,
        on_event: Option<StreamEventCallback>,
    ) -> GatewayResult<NormalizedChatResponse> {
        let timeout_dur = Duration::from_secs(self.timeout_secs);
        let overall_deadline = Instant::now() + timeout_dur;
        let idle_timeout_dur =
            Duration::from_secs(DEFAULT_WEB_CHUNK_IDLE_TIMEOUT_SECS).min(timeout_dur);

        // Serialize requests per WebView tab with timeout.
        let _guard = tokio::time::timeout(timeout_dur, self.request_lock.lock())
            .await
            .map_err(|_| GatewayError::Timeout {
                provider: self.id.clone(),
                timeout_secs: self.timeout_secs,
            })?;

        let effective_model = opts
            .model_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.model)
            .to_string();
        let model_variant = WebProviderKind::extract_model_variant(&effective_model);

        let (is_new_chat, prompt) =
            self.prepare_prompt_for_model(&req, model_variant.as_deref());
        let request_id = format!("web_{}", Uuid::new_v4().simple());
        let prompt_tokens = estimate_tokens_local(&prompt);

        let remaining_for_send = overall_deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| GatewayError::Timeout {
                provider: self.id.clone(),
                timeout_secs: self.timeout_secs,
            })?;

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
        .map_err(|_| GatewayError::Timeout {
            provider: self.id.clone(),
            timeout_secs: self.timeout_secs,
        });
        let mut rx = match send_res {
            Ok(Ok(rx)) => rx,
            Ok(Err(err)) => {
                self.reset_conversation_state();
                return Err(err);
            }
            Err(err) => {
                self.reset_conversation_state();
                return Err(err);
            }
        };

        let mut parser = StreamXmlToolParser::new();
        let mut full_content = String::new();
        let mut raw_output = String::new();
        let mut tool_calls: Vec<ToolCall> = Vec::new();

        let stream_result: GatewayResult<()> = async {
            loop {
                let remaining = overall_deadline
                    .checked_duration_since(Instant::now())
                    .ok_or_else(|| GatewayError::Timeout {
                        provider: self.id.clone(),
                        timeout_secs: self.timeout_secs,
                    })?;
                let step_timeout = remaining.min(idle_timeout_dur);
                let next_event = tokio::time::timeout(step_timeout, rx.recv())
                    .await
                    .map_err(|_| GatewayError::Timeout {
                        provider: self.id.clone(),
                        timeout_secs: step_timeout.as_secs().max(1),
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
                        raw_output.push_str(&chunk);
                        for parsed in parser.push_chunk(&chunk) {
                            dispatch_parser_event(
                                parsed,
                                &mut full_content,
                                &mut tool_calls,
                                on_event.as_ref(),
                            );
                        }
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
                        return Err(GatewayError::AuthenticationRequired {
                            provider: self.id.clone(),
                            message: format!(
                                "{} web session requires re-authentication or CAPTCHA verification",
                                self.web_kind.display_label()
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

        if let Err(err) = stream_result {
            // Reset sync_state on any failure (both new chat and incremental turn) so the
            // next turn does not assume the web tab DOM stayed in sync.
            self.reset_conversation_state();
            return Err(err);
        }

        let completion_tokens = estimate_tokens_local(&raw_output);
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

        // Persist stateful conversation sync snapshot for incremental follow-up turns.
        let mut known_tool_hashes = if is_new_chat {
            HashMap::new()
        } else {
            self.sync_state
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|s| s.known_tool_hashes.clone()))
                .unwrap_or_default()
        };
        let prev_has_sent_protocol = if is_new_chat {
            false
        } else {
            self.sync_state
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|s| s.has_sent_tool_protocol))
                .unwrap_or(false)
        };
        known_tool_hashes.extend(collect_tool_hashes(&req.tools));
        let has_sent_tool_protocol = prev_has_sent_protocol || !req.tools.is_empty();

        let (last_system_hash, last_conversation_hash) = compute_split_hashes(&req.messages);
        let new_state = ConversationSyncState {
            last_system_hash,
            last_conversation_hash,
            last_input_len: req.messages.len(),
            last_assistant_hash: hash_assistant_reply(&full_content, &tool_calls),
            known_tool_hashes,
            has_sent_tool_protocol,
            last_model_variant: model_variant,
        };
        if let Ok(mut guard) = self.sync_state.lock() {
            *guard = Some(new_state);
        }

        Ok(NormalizedChatResponse {
            content: full_content,
            tool_calls,
            usage,
            finish_reason,
            model: effective_model,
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
}
