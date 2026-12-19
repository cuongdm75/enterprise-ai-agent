use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

use agent_types::{ToolCall, ToolSpec};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::normalize::{normalize_tool_arguments, strip_code_fences, strip_trailing_commas};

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

    let mut out = String::with_capacity(256 + tools.len() * 128);
    out.push_str(
        "## Tools (EAA XML Protocol)\n\
To invoke a tool, emit:\n\
<eaa_tool>\n\
{\"name\": \"<tool_name>\", \"arguments\": {<json_arguments>}}\n\
</eaa_tool>\n\
Rules:\n\
1. Valid JSON only (`\"name\"` string + `\"arguments\"` object), no markdown code fences.\n\
2. You may emit multiple `<eaa_tool>...</eaa_tool>` blocks in one reply for independent tool calls, then stop right after the final `</eaa_tool>`.\n\
3. If no tool is needed, reply directly in plain text.\n\n\
Tools:\n",
    );

    append_compact_tool_signatures(&mut out, tools);
    Some(out)
}

/// Builds a lightweight delta prompt listing only newly added or updated tools for an existing
/// chat where the `<eaa_tool>` protocol header was already sent.
pub fn build_incremental_tools_prompt(tools: &[ToolSpec]) -> Option<String> {
    if tools.is_empty() {
        return None;
    }

    let mut out = String::with_capacity(32 + tools.len() * 128);
    out.push_str("[Additional Tools]\n");
    append_compact_tool_signatures(&mut out, tools);
    Some(out)
}

fn append_compact_tool_signatures(out: &mut String, tools: &[ToolSpec]) {
    for tool in tools {
        let sig = format_compact_tool_signature(tool);
        let desc = truncate_inline_text(tool.description.trim(), 160);
        if desc.is_empty() {
            let _ = writeln!(out, "- `{sig}`");
        } else {
            let _ = writeln!(out, "- `{sig}`: {desc}");
        }
    }
}

fn truncate_inline_text(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut out = String::with_capacity(text.len().min(max_chars));
    let mut char_count = 0usize;
    let mut first = true;
    for word in text.split_whitespace() {
        let word_chars = word.chars().count();
        let sep_chars = usize::from(!first);
        if char_count + sep_chars + word_chars <= max_chars {
            if !first {
                out.push(' ');
            }
            out.push_str(word);
            char_count += sep_chars + word_chars;
            first = false;
        } else {
            // Exceeds max_chars: rebuild truncated prefix up to max_chars - 3 and append "...".
            let limit = max_chars.saturating_sub(3);
            if !first {
                out.push(' ');
            }
            out.push_str(word);
            let truncated: String = out.chars().take(limit).collect();
            return format!("{truncated}...");
        }
    }
    out
}

/// Renders a JSON Schema `ToolSpec` as a compact TypeScript-style signature, e.g.
/// `word_write_docx(path: string, content?: string)`.
fn format_compact_tool_signature(tool: &ToolSpec) -> String {
    let params = format_object_params(&tool.input_schema, 0);
    format!("{}({})", tool.name, params)
}

fn format_object_params(schema: &Value, depth: usize) -> String {
    let Some(obj) = schema.as_object() else {
        return String::new();
    };
    let Some(props) = obj.get("properties").and_then(Value::as_object) else {
        return match obj.get("type").and_then(Value::as_str) {
            Some("object") | None => String::new(),
            Some(other) => format!("input: {other}"),
        };
    };
    if props.is_empty() {
        return String::new();
    }

    let required: HashSet<&str> = obj
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    // Sort required parameters first, then alphabetically for deterministic hashing/prompting.
    let mut keys: Vec<&String> = props.keys().collect();
    keys.sort_by(|a, b| {
        let a_req = required.contains(a.as_str());
        let b_req = required.contains(b.as_str());
        b_req.cmp(&a_req).then_with(|| a.cmp(b))
    });

    let mut parts = Vec::with_capacity(keys.len());
    for key in keys {
        let prop_schema = &props[key];
        let opt = if required.contains(key.as_str()) {
            ""
        } else {
            "?"
        };
        let ty = format_schema_type(prop_schema, depth + 1);
        parts.push(format!("{key}{opt}: {ty}"));
    }
    parts.join(", ")
}

fn format_schema_type(schema: &Value, depth: usize) -> String {
    let Some(obj) = schema.as_object() else {
        return "any".to_string();
    };

    if let Some(enum_vals) = obj.get("enum").and_then(Value::as_array)
        && !enum_vals.is_empty()
        && enum_vals.len() <= 4
    {
        let rendered: Vec<String> = enum_vals
            .iter()
            .map(|v| match v {
                Value::String(s) => format!("\"{s}\""),
                other => other.to_string(),
            })
            .collect();
        let joined = rendered.join("|");
        if joined.len() <= 48 {
            return joined;
        }
    }

    if let Some(any_of) = obj
        .get("anyOf")
        .or_else(|| obj.get("oneOf"))
        .and_then(Value::as_array)
        && !any_of.is_empty()
    {
        let mut variants: Vec<String> = any_of
            .iter()
            .take(3)
            .map(|v| format_schema_type(v, depth + 1))
            .collect();
        variants.dedup();
        return variants.join("|");
    }

    let ty = obj.get("type").and_then(|t| match t {
        Value::String(s) => Some(s.as_str()),
        Value::Array(arr) => arr.iter().find_map(Value::as_str),
        _ => None,
    });

    match ty {
        Some("array") => {
            if depth <= 2
                && let Some(items) = obj.get("items")
            {
                let item_ty = format_schema_type(items, depth + 1);
                return format!("{item_ty}[]");
            }
            "any[]".to_string()
        }
        Some("object") => {
            if depth <= 2
                && obj
                    .get("properties")
                    .and_then(Value::as_object)
                    .is_some_and(|p| !p.is_empty() && p.len() <= 4)
            {
                let inner = format_object_params(schema, depth);
                return format!("{{{inner}}}");
            }
            "object".to_string()
        }
        Some(other) => other.to_string(),
        None => {
            if obj.contains_key("properties") {
                "object".to_string()
            } else {
                "any".to_string()
            }
        }
    }
}

pub const TOOL_RESULT_CONTINUATION_HINT: &str =
    "Use this result to continue; emit `<eaa_tool>...</eaa_tool>` if more tools are needed.";

/// Formats a single `<eaa_tool_result>` XML block without repeating the continuation hint.
pub fn format_tool_result_block(
    tool_name: Option<&str>,
    tool_call_id: Option<&str>,
    content: &str,
) -> String {
    let name = tool_name.unwrap_or("tool");
    match tool_call_id.filter(|s| !s.trim().is_empty()) {
        Some(id) => format!("<eaa_tool_result name=\"{name}\" id=\"{id}\">\n{content}\n</eaa_tool_result>"),
        None => format!("<eaa_tool_result name=\"{name}\">\n{content}\n</eaa_tool_result>"),
    }
}

/// Formats a tool execution result (`role: "tool"`) for injection into a follow-up web chat turn.
pub fn format_tool_result_message(
    tool_name: Option<&str>,
    tool_call_id: Option<&str>,
    content: &str,
) -> String {
    format!(
        "{}\n{}",
        format_tool_result_block(tool_name, tool_call_id, content),
        TOOL_RESULT_CONTINUATION_HINT
    )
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
    close_scan_pos: usize,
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
            close_scan_pos: 0,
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
        // Fast path: plain prose chunk with no tag start character and empty carry buffer.
        if self.state == ParserState::Outside && self.buffer.is_empty() && !chunk.contains('<') {
            return vec![XmlParserEvent::TextDelta(chunk.to_string())];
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
        self.close_scan_pos = 0;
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
                        self.close_scan_pos = 0;
                        self.state = ParserState::InsideTool;
                        continue;
                    }

                    // Keep only the longest suffix that could be a partial prefix of `<eaa_tool>`.
                    let keep_len = longest_tag_prefix_suffix(&self.buffer, EAA_TOOL_OPEN_TAG);
                    let emit_len = self.buffer.len() - keep_len;
                    if emit_len > 0 {
                        let text = if keep_len == 0 {
                            std::mem::take(&mut self.buffer)
                        } else {
                            let t = self.buffer[..emit_len].to_string();
                            self.buffer.drain(..emit_len);
                            t
                        };
                        events.push(XmlParserEvent::TextDelta(text));
                    }
                    break;
                }
                ParserState::InsideTool => {
                    let search_start = self.close_scan_pos.min(self.buffer.len());
                    if let Some(rel_idx) = self.buffer[search_start..].find(EAA_TOOL_CLOSE_TAG) {
                        let close_idx = search_start + rel_idx;
                        let raw_payload = self.buffer[..close_idx].to_string();
                        let after = close_idx + EAA_TOOL_CLOSE_TAG.len();
                        self.buffer.drain(..after);
                        self.close_scan_pos = 0;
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
                    // Advance scan cursor so large streamed JSON payloads are scanned in O(N)
                    // rather than rescanning from byte 0 on every chunk.
                    let mut next_pos = self
                        .buffer
                        .len()
                        .saturating_sub(EAA_TOOL_CLOSE_TAG.len().saturating_sub(1));
                    while next_pos > 0 && !self.buffer.is_char_boundary(next_pos) {
                        next_pos -= 1;
                    }
                    self.close_scan_pos = next_pos;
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
        assert!(prompt.contains("word_write_docx(path: string)"));
        assert!(prompt.contains("grid_read_sheet()"));
        assert!(prompt.contains("multiple `<eaa_tool>...</eaa_tool>`"));
        // $schema and verbose JSON Schema boilerplate should be compacted away
        assert!(!prompt.contains("json-schema.org"));
        assert!(!prompt.contains("Parameters JSON Schema"));

        let delta = build_incremental_tools_prompt(&tools[..1]).unwrap();
        assert!(delta.contains("word_write_docx(path: string)"));
        assert!(!delta.contains("## Tools (EAA XML Protocol)"));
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

    #[test]
    fn parser_incremental_close_scan_handles_large_unicode_tool_payloads() {
        let mut parser = StreamXmlToolParser::new();
        let body = "Nội dung báo cáo tài chính Quý 4 — ".repeat(200);
        let full = format!(
            "Start <eaa_tool>{{\"name\":\"write_doc\",\"arguments\":{{\"text\":\"{body}\"}}}}</eaa_tool> End"
        );
        let mut text = String::new();
        let mut calls = Vec::new();
        // Feed in small multi-byte-safe slices to exercise close_scan_pos cursor advances
        let mut idx = 0;
        let bytes = full.as_bytes();
        while idx < bytes.len() {
            let mut end = (idx + 17).min(bytes.len());
            while end < bytes.len() && !full.is_char_boundary(end) {
                end += 1;
            }
            for ev in parser.push_chunk(&full[idx..end]) {
                match ev {
                    XmlParserEvent::TextDelta(d) => text.push_str(&d),
                    XmlParserEvent::ToolCall(tc) => calls.push(tc),
                }
            }
            idx = end;
        }
        for ev in parser.finish() {
            match ev {
                XmlParserEvent::TextDelta(d) => text.push_str(&d),
                XmlParserEvent::ToolCall(tc) => calls.push(tc),
            }
        }
        assert_eq!(text, "Start  End");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "write_doc");
        assert_eq!(calls[0].arguments["text"].as_str(), Some(body.as_str()));
    }
}
