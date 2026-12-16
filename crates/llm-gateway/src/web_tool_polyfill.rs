use std::sync::atomic::{AtomicU64, Ordering};

use agent_types::{ToolCall, ToolSpec};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::normalize::{compact_json_schema, normalize_tool_arguments, strip_code_fences, strip_trailing_commas};

pub const EAA_TOOL_OPEN_TAG: &str = "<eaa_tool>";
pub const EAA_TOOL_CLOSE_TAG: &str = "</eaa_tool>";

static WEB_TOOL_CALL_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_web_tool_call_id() -> String {
    let seq = WEB_TOOL_CALL_SEQ.fetch_add(1, Ordering::Relaxed);
    let short_uuid = Uuid::new_v4().simple().to_string();
    format!("call_web_{}_{}", &short_uuid[..8], seq)
}

/// Builds the Top-K XML tool-calling polyfill system instruction block for WebAccountProvider.
///
/// Expects `tools` to already be filtered to Top-K (typically 5-8) by the dynamic router.
/// Returns `None` when no tools are provided.
pub fn build_tool_polyfill_system_prompt(tools: &[ToolSpec]) -> Option<String> {
    if tools.is_empty() {
        return None;
    }

    let mut out = String::new();
    out.push_str(
        "## Tool Calling Protocol (EAA Web Polyfill)\n\
You have access to the following local enterprise tools. When you need to invoke a tool, output ONLY a single XML block in this exact format:\n\
<eaa_tool>\n\
{\"name\": \"<tool_name>\", \"arguments\": {<json_arguments>}}\n\
</eaa_tool>\n\n\
Strict rules:\n\
1. The JSON inside `<eaa_tool>...</eaa_tool>` MUST be valid JSON with keys `\"name\"` (string) and `\"arguments\"` (object).\n\
2. Do NOT wrap the JSON in markdown code fences if possible, and STOP generating immediately right after `</eaa_tool>` so the host can execute the tool and return the result.\n\
3. If you do not need any tool to answer the user, reply directly in plain text without `<eaa_tool>` tags.\n\n\
Available tools:\n",
    );

    for tool in tools {
        let compact_schema = compact_json_schema(&tool.input_schema);
        let schema_str =
            serde_json::to_string(&compact_schema).unwrap_or_else(|_| "{}".to_string());
        out.push_str(&format!(
            "- `{}`: {}\n  Parameters JSON Schema: {}\n",
            tool.name,
            tool.description.trim(),
            schema_str
        ));
    }

    Some(out)
}

/// Formats a tool execution result (`role: "tool"`) for injection into a follow-up web chat turn.
pub fn format_tool_result_message(
    tool_name: Option<&str>,
    tool_call_id: Option<&str>,
    content: &str,
) -> String {
    let name = tool_name.unwrap_or("tool");
    match tool_call_id.filter(|s| !s.trim().is_empty()) {
        Some(id) => format!(
            "<eaa_tool_result name=\"{name}\" id=\"{id}\">\n{content}\n</eaa_tool_result>\n\
Continue solving the user's request using this tool result. If another tool is needed, emit `<eaa_tool>...</eaa_tool>` and stop."
        ),
        None => format!(
            "<eaa_tool_result name=\"{name}\">\n{content}\n</eaa_tool_result>\n\
Continue solving the user's request using this tool result. If another tool is needed, emit `<eaa_tool>...</eaa_tool>` and stop."
        ),
    }
}

#[derive(Debug, Clone)]
pub enum XmlParserEvent {
    TextDelta(String),
    ToolCall(ToolCall),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParserState {
    Outside,
    InsideTool,
}

/// Streaming state-machine parser for `<eaa_tool>...</eaa_tool>` XML tool polyfills.
///
/// - Emits text outside `<eaa_tool>...</eaa_tool>` immediately as `XmlParserEvent::TextDelta`.
/// - Safely handles split open/close tags across arbitrary chunk boundaries (including multi-byte UTF-8).
/// - Strips markdown code fences (```` ```json ... ``` ````) and trailing commas inside `<eaa_tool>`.
/// - Parses valid JSON into OpenAI-style `ToolCall` (`call_web_...`).
/// - Falls back to emitting plain text if JSON inside `<eaa_tool>` is unrecoverable.
#[derive(Debug)]
pub struct StreamXmlToolParser {
    state: ParserState,
    buffer: String,
    tool_calls: Vec<ToolCall>,
}

impl Default for StreamXmlToolParser {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamXmlToolParser {
    pub fn new() -> Self {
        Self {
            state: ParserState::Outside,
            buffer: String::new(),
            tool_calls: Vec::new(),
        }
    }

    /// Returns all parsed tool calls accumulated so far.
    pub fn tool_calls(&self) -> &[ToolCall] {
        &self.tool_calls
    }

    /// Feeds the next streamed text chunk and returns any immediately ready events.
    pub fn push_chunk(&mut self, chunk: &str) -> Vec<XmlParserEvent> {
        if chunk.is_empty() {
            return Vec::new();
        }
        self.buffer.push_str(chunk);
        let mut events = Vec::new();
        self.drain(&mut events);
        events
    }

    /// Flushes any remaining buffered bytes at end-of-stream (`WebStreamEvent::Done`).
    pub fn finish(&mut self) -> Vec<XmlParserEvent> {
        let mut events = Vec::new();
        self.drain(&mut events);

        if self.buffer.is_empty() {
            return events;
        }

        let remaining = std::mem::take(&mut self.buffer);
        match self.state {
            ParserState::Outside => {
                if !remaining.is_empty() {
                    events.push(XmlParserEvent::TextDelta(remaining));
                }
            }
            ParserState::InsideTool => {
                // Model ended stream without closing `</eaa_tool>`. Try to salvage if JSON is
                // complete; otherwise fall back to plain text so no output is dropped.
                match parse_tool_payload(&remaining) {
                    Some(calls) => {
                        for call in calls {
                            self.tool_calls.push(call.clone());
                            events.push(XmlParserEvent::ToolCall(call));
                        }
                    }
                    None => {
                        events.push(XmlParserEvent::TextDelta(format!(
                            "{EAA_TOOL_OPEN_TAG}{remaining}"
                        )));
                    }
                }
                self.state = ParserState::Outside;
            }
        }

        events
    }

    fn drain(&mut self, events: &mut Vec<XmlParserEvent>) {
        loop {
            match self.state {
                ParserState::Outside => {
                    if let Some(open_idx) = self.buffer.find(EAA_TOOL_OPEN_TAG) {
                        if open_idx > 0 {
                            let prefix = self.buffer[..open_idx].to_string();
                            events.push(XmlParserEvent::TextDelta(prefix));
                        }
                        let after = open_idx + EAA_TOOL_OPEN_TAG.len();
                        self.buffer.drain(..after);
                        self.state = ParserState::InsideTool;
                        continue;
                    }

                    // Keep only the longest suffix that could be a partial prefix of `<eaa_tool>`.
                    let keep_len = longest_tag_prefix_suffix(&self.buffer, EAA_TOOL_OPEN_TAG);
                    let emit_len = self.buffer.len() - keep_len;
                    if emit_len > 0 {
                        let text = self.buffer[..emit_len].to_string();
                        self.buffer.drain(..emit_len);
                        events.push(XmlParserEvent::TextDelta(text));
                    }
                    break;
                }
                ParserState::InsideTool => {
                    if let Some(close_idx) = self.buffer.find(EAA_TOOL_CLOSE_TAG) {
                        let raw_payload = self.buffer[..close_idx].to_string();
                        let after = close_idx + EAA_TOOL_CLOSE_TAG.len();
                        self.buffer.drain(..after);
                        self.state = ParserState::Outside;

                        match parse_tool_payload(&raw_payload) {
                            Some(calls) => {
                                for call in calls {
                                    self.tool_calls.push(call.clone());
                                    events.push(XmlParserEvent::ToolCall(call));
                                }
                            }
                            None => {
                                // Unrecoverable JSON error -> fallback to plain text.
                                events.push(XmlParserEvent::TextDelta(format!(
                                    "{EAA_TOOL_OPEN_TAG}{raw_payload}{EAA_TOOL_CLOSE_TAG}"
                                )));
                            }
                        }
                        continue;
                    }
                    break;
                }
            }
        }
    }
}

/// Finds the byte length of the longest suffix of `buf` that is a prefix of `tag` (ASCII tag).
fn longest_tag_prefix_suffix(buf: &str, tag: &str) -> usize {
    let max_len = buf.len().min(tag.len().saturating_sub(1));
    let buf_bytes = buf.as_bytes();
    let tag_bytes = tag.as_bytes();
    for len in (1..=max_len).rev() {
        let start = buf_bytes.len() - len;
        if buf.is_char_boundary(start) && &buf_bytes[start..] == &tag_bytes[..len] {
            return len;
        }
    }
    0
}

/// Parses the body inside `<eaa_tool>...</eaa_tool>`, stripping markdown code fences and
/// trailing commas. Returns `None` if unrecoverable.
fn parse_tool_payload(raw: &str) -> Option<Vec<ToolCall>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let cleaned = strip_code_fences(trimmed);
    let parsed = serde_json::from_str::<Value>(cleaned)
        .or_else(|_| {
            let repaired = strip_trailing_commas(cleaned);
            serde_json::from_str::<Value>(&repaired)
        })
        .ok()?;

    match parsed {
        Value::Object(_) => value_to_tool_call(parsed).map(|tc| vec![tc]),
        Value::Array(items) => {
            let mut calls = Vec::with_capacity(items.len());
            for item in items {
                calls.push(value_to_tool_call(item)?);
            }
            if calls.is_empty() { None } else { Some(calls) }
        }
        _ => None,
    }
}

fn value_to_tool_call(val: Value) -> Option<ToolCall> {
    let obj = val.as_object()?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();

    let raw_args = obj
        .get("arguments")
        .or_else(|| obj.get("args"))
        .or_else(|| obj.get("parameters"))
        .cloned()
        .unwrap_or_else(|| json!({}));

    let arguments = normalize_tool_arguments(raw_args);
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(next_web_tool_call_id);

    Some(ToolCall {
        id: Some(id),
        name,
        arguments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn polyfill_system_prompt_lists_top_k_tools_and_xml_protocol() {
        assert!(build_tool_polyfill_system_prompt(&[]).is_none());

        let tools = vec![
            ToolSpec {
                name: "word_write_docx".to_string(),
                description: "Create or update a Word document".to_string(),
                input_schema: json!({
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" }
                    },
                    "required": ["path"]
                }),
            },
            ToolSpec {
                name: "grid_read_sheet".to_string(),
                description: "Read cells from a spreadsheet".to_string(),
                input_schema: json!({ "type": "object" }),
            },
        ];

        let prompt = build_tool_polyfill_system_prompt(&tools).unwrap();
        assert!(prompt.contains("<eaa_tool>"));
        assert!(prompt.contains("</eaa_tool>"));
        assert!(prompt.contains("word_write_docx"));
        assert!(prompt.contains("grid_read_sheet"));
        // $schema should be compacted away
        assert!(!prompt.contains("json-schema.org"));
    }

    #[test]
    fn parser_handles_split_tags_across_chunks() {
        let mut parser = StreamXmlToolParser::new();
        let chunks = [
            "Để tôi kiểm tra file ",
            "<eaa_",
            "tool>\n{\"name\": \"read_file\", ",
            "\"arguments\": {\"path\": \"report.docx\"}}\n</eaa_",
            "tool> xong rồi.",
        ];

        let mut text = String::new();
        let mut calls = Vec::new();
        for chunk in chunks {
            for ev in parser.push_chunk(chunk) {
                match ev {
                    XmlParserEvent::TextDelta(d) => text.push_str(&d),
                    XmlParserEvent::ToolCall(tc) => calls.push(tc),
                }
            }
        }
        for ev in parser.finish() {
            match ev {
                XmlParserEvent::TextDelta(d) => text.push_str(&d),
                XmlParserEvent::ToolCall(tc) => calls.push(tc),
            }
        }

        assert_eq!(text, "Để tôi kiểm tra file  xong rồi.");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments, json!({"path": "report.docx"}));
        assert!(calls[0].id.as_deref().unwrap().starts_with("call_web_"));
    }

    #[test]
    fn parser_strips_markdown_code_fences_and_trailing_commas() {
        let mut parser = StreamXmlToolParser::new();
        let input = "Checking...\n<eaa_tool>\n```json\n{\n  \"name\": \"search_kb\",\n  \"arguments\": {\"query\": \"Q4 budget\",},\n}\n```\n</eaa_tool>";
        let mut events = parser.push_chunk(input);
        events.extend(parser.finish());

        let tool_calls: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                XmlParserEvent::ToolCall(tc) => Some(tc.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(tool_calls.len(), 1);
        assert_eq!(tool_calls[0].name, "search_kb");
        assert_eq!(tool_calls[0].arguments, json!({"query": "Q4 budget"}));
    }

    #[test]
    fn parser_falls_back_to_plain_text_on_malformed_json() {
        let mut parser = StreamXmlToolParser::new();
        let input = "Before <eaa_tool>{not valid json at all</eaa_tool> After";
        let mut events = parser.push_chunk(input);
        events.extend(parser.finish());

        let mut text = String::new();
        let mut calls = Vec::new();
        for ev in events {
            match ev {
                XmlParserEvent::TextDelta(d) => text.push_str(&d),
                XmlParserEvent::ToolCall(tc) => calls.push(tc),
            }
        }

        assert!(calls.is_empty());
        assert_eq!(text, input);
    }

    #[test]
    fn parser_supports_multiple_tools_in_single_stream() {
        let mut parser = StreamXmlToolParser::new();
        let input = "Step 1 <eaa_tool>{\"name\":\"t1\",\"arguments\":{\"a\":1}}</eaa_tool> middle <eaa_tool>{\"name\":\"t2\",\"arguments\":{\"b\":2}}</eaa_tool> end";

        let mut text = String::new();
        let mut calls = Vec::new();
        // Feed 1 char at a time to stress-test every boundary!
        for ch in input.chars() {
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            for ev in parser.push_chunk(s) {
                match ev {
                    XmlParserEvent::TextDelta(d) => text.push_str(&d),
                    XmlParserEvent::ToolCall(tc) => calls.push(tc),
                }
            }
        }
        for ev in parser.finish() {
            match ev {
                XmlParserEvent::TextDelta(d) => text.push_str(&d),
                XmlParserEvent::ToolCall(tc) => calls.push(tc),
            }
        }

        assert_eq!(text, "Step 1  middle  end");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].name, "t1");
        assert_eq!(calls[0].arguments, json!({"a": 1}));
        assert_eq!(calls[1].name, "t2");
        assert_eq!(calls[1].arguments, json!({"b": 2}));
        assert_ne!(calls[0].id, calls[1].id);
    }

    #[test]
    fn parser_handles_unclosed_tag_and_false_open_prefix() {
        let mut parser = StreamXmlToolParser::new();
        let mut events = parser.push_chunk("x < y and <eaa_nope>");
        events.extend(parser.finish());
        let text: String = events
            .into_iter()
            .filter_map(|e| match e {
                XmlParserEvent::TextDelta(d) => Some(d),
                _ => None,
            })
            .collect();
        assert_eq!(text, "x < y and <eaa_nope>");
    }
}
