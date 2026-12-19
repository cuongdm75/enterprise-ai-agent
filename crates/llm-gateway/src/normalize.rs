use agent_types::ToolCall;
use serde_json::{Value, json};

use crate::types::{GatewayError, GatewayResult};

pub const MAX_REQUEST_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_MAX_OUTPUT_TOKENS: u64 = agent_llm::DEFAULT_MAX_OUTPUT_TOKENS;

pub fn compact_json_schema(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if v.is_null() {
                    continue;
                }
                if matches!(
                    k.as_str(),
                    "$schema" | "$id" | "$comment" | "examples" | "title"
                ) {
                    continue;
                }
                if k == "description" && v.as_str().is_some_and(|s| s.trim().is_empty()) {
                    continue;
                }
                if k == "required" && v.as_array().is_some_and(|arr| arr.is_empty()) {
                    continue;
                }
                out.insert(k.clone(), compact_json_schema(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(compact_json_schema).collect()),
        other => other.clone(),
    }
}

pub fn strip_code_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(after_open) = trimmed.strip_prefix("```") {
        let after_lang = match after_open.find('\n') {
            Some(idx) => &after_open[idx + 1..],
            None => after_open,
        };
        if let Some(before_close) = after_lang.strip_suffix("```") {
            return before_close.trim();
        }
    }
    trimmed
}

pub fn strip_trailing_commas(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_str = false;
    let mut escape = false;
    for (byte_idx, c) in input.char_indices() {
        if in_str {
            out.push(c);
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            continue;
        }
        if c == ',' {
            let rest = input[byte_idx + 1..].trim_start();
            if matches!(rest.as_bytes().first(), Some(b'}' | b']')) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

pub fn normalize_tool_arguments(raw: Value) -> Value {
    match raw {
        Value::Null => json!({}),
        Value::Object(_) => raw,
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return json!({});
            }
            let cleaned = strip_code_fences(trimmed);
            if let Ok(parsed) = serde_json::from_str::<Value>(cleaned) {
                return match parsed {
                    Value::Null => json!({}),
                    Value::Object(_) => parsed,
                    other => json!({ "_value": other }),
                };
            }
            let repaired = strip_trailing_commas(cleaned);
            if let Ok(parsed) = serde_json::from_str::<Value>(&repaired) {
                return match parsed {
                    Value::Null => json!({}),
                    Value::Object(_) => parsed,
                    other => json!({ "_value": other }),
                };
            }
            json!({ "_raw_arguments": s })
        }
        other => json!({ "_value": other }),
    }
}

pub fn extract_inline_tool_calls(content: &str) -> (String, Vec<ToolCall>) {
    const OPEN: &str = "<tool_call>";
    const CLOSE: &str = "</tool_call>";
    if !content.contains(OPEN) {
        return (content.to_string(), Vec::new());
    }
    let mut cleaned = String::with_capacity(content.len());
    let mut extracted = Vec::new();
    let mut cursor = 0usize;
    let mut idx = 0usize;

    while let Some(rel_start) = content[cursor..].find(OPEN) {
        let start = cursor + rel_start;
        cleaned.push_str(&content[cursor..start]);
        let inner_start = start + OPEN.len();
        let Some(rel_end) = content[inner_start..].find(CLOSE) else {
            cleaned.push_str(&content[start..]);
            cursor = content.len();
            break;
        };
        let inner = strip_code_fences(content[inner_start..inner_start + rel_end].trim());
        let parsed_opt = serde_json::from_str::<Value>(inner)
            .or_else(|_| {
                let repaired = strip_trailing_commas(inner);
                serde_json::from_str::<Value>(&repaired)
            })
            .ok();
        if let Some(v) = parsed_opt {
            let fn_obj = v.get("function").unwrap_or(&v);
            if let Some(name) = fn_obj.get("name").and_then(|n| n.as_str()) {
                let args = fn_obj
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let id = v
                    .get("id")
                    .and_then(|x| x.as_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("inline_tc_{idx}"));
                idx += 1;
                extracted.push(ToolCall {
                    id: Some(id),
                    name: name.to_string(),
                    arguments: normalize_tool_arguments(args),
                });
            }
        }
        cursor = inner_start + rel_end + CLOSE.len();
    }
    if cursor < content.len() {
        cleaned.push_str(&content[cursor..]);
    }
    (cleaned.trim().to_string(), extracted)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

#[derive(Debug, Default)]
pub struct SseParser {
    buffer: Vec<u8>,
    current_event: Option<String>,
    data_lines: Vec<String>,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        let mut events = Vec::new();
        let _ = self.push_bytes_with(bytes, |ev| {
            events.push(ev);
            Ok::<(), std::convert::Infallible>(())
        });
        events
    }

    pub fn push_bytes_with<E>(
        &mut self,
        bytes: &[u8],
        mut on_event: impl FnMut(SseEvent) -> Result<(), E>,
    ) -> Result<(), E> {
        self.buffer.extend_from_slice(bytes);
        let mut consumed = 0usize;

        while let Some(rel_nl) = self.buffer[consumed..].iter().position(|&b| b == b'\n') {
            let line_end = consumed + rel_nl;
            let raw_line = &self.buffer[consumed..line_end];
            let line_no_cr = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
            let line = String::from_utf8_lossy(line_no_cr);
            consumed = line_end + 1;
            if let Some(ev) = Self::process_line_fields(
                &mut self.current_event,
                &mut self.data_lines,
                &line,
            ) && let Err(err) = on_event(ev)
            {
                if consumed == self.buffer.len() {
                    self.buffer.clear();
                } else {
                    self.buffer.drain(..consumed);
                }
                return Err(err);
            }
        }

        if consumed > 0 {
            if consumed == self.buffer.len() {
                self.buffer.clear();
            } else {
                self.buffer.drain(..consumed);
            }
        }
        Ok(())
    }

    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut events = Vec::new();
        let _ = self.finish_with(|ev| {
            events.push(ev);
            Ok::<(), std::convert::Infallible>(())
        });
        events
    }

    pub fn finish_with<E>(
        &mut self,
        mut on_event: impl FnMut(SseEvent) -> Result<(), E>,
    ) -> Result<(), E> {
        if !self.buffer.is_empty() {
            let raw = std::mem::take(&mut self.buffer);
            let line_no_cr = raw.strip_suffix(b"\r").unwrap_or(&raw);
            let line = String::from_utf8_lossy(line_no_cr);
            if let Some(ev) = Self::process_line_fields(
                &mut self.current_event,
                &mut self.data_lines,
                &line,
            ) {
                on_event(ev)?;
            }
        }
        if let Some(ev) = Self::flush_event_fields(&mut self.current_event, &mut self.data_lines) {
            on_event(ev)?;
        }
        Ok(())
    }

    fn process_line_fields(
        current_event: &mut Option<String>,
        data_lines: &mut Vec<String>,
        line: &str,
    ) -> Option<SseEvent> {
        if line.is_empty() {
            return Self::flush_event_fields(current_event, data_lines);
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => {
                *current_event = Some(value.to_string());
            }
            "data" => {
                data_lines.push(value.to_string());
            }
            _ => {}
        }
        None
    }

    fn flush_event_fields(
        current_event: &mut Option<String>,
        data_lines: &mut Vec<String>,
    ) -> Option<SseEvent> {
        if data_lines.is_empty() {
            *current_event = None;
            return None;
        }
        let data = if data_lines.len() == 1 {
            data_lines.pop().unwrap_or_default()
        } else {
            let joined = data_lines.join("\n");
            data_lines.clear();
            joined
        };
        let event = current_event.take();
        Some(SseEvent { event, data })
    }
}

#[derive(Debug, Default)]
pub struct NdjsonParser {
    buffer: Vec<u8>,
}

impl NdjsonParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        let _ = self.push_bytes_with(bytes, |line| {
            lines.push(line.to_string());
            Ok::<(), std::convert::Infallible>(())
        });
        lines
    }

    pub fn push_bytes_with<E>(
        &mut self,
        bytes: &[u8],
        mut on_line: impl FnMut(&str) -> Result<(), E>,
    ) -> Result<(), E> {
        self.buffer.extend_from_slice(bytes);
        let mut consumed = 0usize;

        while let Some(rel_nl) = self.buffer[consumed..].iter().position(|&b| b == b'\n') {
            let line_end = consumed + rel_nl;
            let raw_line = &self.buffer[consumed..line_end];
            let line_no_cr = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
            let line = String::from_utf8_lossy(line_no_cr);
            let trimmed = line.trim();
            consumed = line_end + 1;
            if !trimmed.is_empty()
                && let Err(err) = on_line(trimmed)
            {
                if consumed == self.buffer.len() {
                    self.buffer.clear();
                } else {
                    self.buffer.drain(..consumed);
                }
                return Err(err);
            }
        }

        if consumed > 0 {
            if consumed == self.buffer.len() {
                self.buffer.clear();
            } else {
                self.buffer.drain(..consumed);
            }
        }
        Ok(())
    }

    pub fn finish(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        let _ = self.finish_with(|line| {
            lines.push(line.to_string());
            Ok::<(), std::convert::Infallible>(())
        });
        lines
    }

    pub fn finish_with<E>(
        &mut self,
        mut on_line: impl FnMut(&str) -> Result<(), E>,
    ) -> Result<(), E> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let raw = std::mem::take(&mut self.buffer);
        let line_no_cr = raw.strip_suffix(b"\r").unwrap_or(&raw);
        let line = String::from_utf8_lossy(line_no_cr);
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            on_line(trimmed)?;
        }
        Ok(())
    }
}

pub fn check_payload_size(payload: &Value, max_bytes: usize) -> GatewayResult<Vec<u8>> {
    let bytes = serde_json::to_vec(payload)?;
    if bytes.len() > max_bytes {
        return Err(GatewayError::PayloadTooLarge {
            size_bytes: bytes.len(),
            max_bytes,
        });
    }
    Ok(bytes)
}

pub fn check_payload_size_bytes(payload: &Value, max_bytes: usize) -> GatewayResult<bytes::Bytes> {
    check_payload_size(payload, max_bytes).map(bytes::Bytes::from)
}

pub fn is_local_url(base_url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(base_url.trim()) else {
        return false;
    };
    match parsed.host_str() {
        Some(host) => {
            let h = host.to_ascii_lowercase();
            h == "localhost"
                || h == "127.0.0.1"
                || h == "::1"
                || h == "[::1]"
                || h.ends_with(".localhost")
        }
        None => false,
    }
}

pub fn uses_max_completion_tokens(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(lower.as_str());
    tail.starts_with("o1")
        || tail.starts_with("o3")
        || tail.starts_with("o4")
        || tail.starts_with("gpt-5")
}

pub fn detect_image_media_type(raw: &str) -> (&'static str, &str) {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("data:")
        && let Some((header, data)) = rest.split_once(',')
    {
        let mime_part = header
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let mime = match mime_part.as_str() {
            "image/jpeg" | "image/jpg" => "image/jpeg",
            "image/png" => "image/png",
            "image/gif" => "image/gif",
            "image/webp" => "image/webp",
            "image/svg+xml" => "image/svg+xml",
            _ => "image/png",
        };
        return (mime, data.trim());
    }

    let mime = if trimmed.starts_with("/9j/") {
        "image/jpeg"
    } else if trimmed.starts_with("iVBOR") {
        "image/png"
    } else if trimmed.starts_with("R0lGOD") {
        "image/gif"
    } else if trimmed.starts_with("UklGR") {
        "image/webp"
    } else {
        "image/png"
    };
    (mime, trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compacts_schema_and_repairs_tool_arguments() {
        let schema = json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": "https://example.com/tool.json",
            "title": "Demo",
            "type": "object",
            "required": [],
            "properties": {
                "path": {
                    "type": "string",
                    "description": "   ",
                    "default": null,
                    "examples": ["a.txt"]
                }
            }
        });
        let compacted = compact_json_schema(&schema);
        assert!(compacted.get("$schema").is_none());
        assert!(compacted.get("$id").is_none());
        assert!(compacted.get("title").is_none());
        assert!(compacted.get("required").is_none());
        assert!(compacted["properties"]["path"].get("description").is_none());
        assert!(compacted["properties"]["path"].get("default").is_none());
        assert!(compacted["properties"]["path"].get("examples").is_none());

        assert_eq!(
            normalize_tool_arguments(Value::String(
                "```json\n{\"sheet\": \"Sheet1\",}\n```".to_string()
            )),
            json!({"sheet": "Sheet1"})
        );
        assert_eq!(normalize_tool_arguments(Value::Null), json!({}));
        assert_eq!(
            normalize_tool_arguments(Value::String("bad".to_string())),
            json!({"_raw_arguments": "bad"})
        );
    }

    #[test]
    fn extracts_inline_tool_calls() {
        let raw = "Thinking...\n<tool_call>{\"name\":\"grid__read\",\"arguments\":{\"range\":\"A1\",}}</tool_call>";
        let (cleaned, calls) = extract_inline_tool_calls(raw);
        assert_eq!(cleaned, "Thinking...");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "grid__read");
        assert_eq!(calls[0].arguments["range"], "A1");
    }

    #[test]
    fn sse_parser_handles_chunked_utf8_crlf_and_multiline_data() {
        let mut parser = SseParser::new();
        let full = b"event: message\r\ndata: hello\r\ndata: world \xF0\x9F\x98\x80\r\n\r\n: keepalive\ndata: [DONE]\n";
        // Split right inside the 4-byte UTF-8 emoji!
        let split_at = full.windows(4).position(|w| w == b"\xF0\x9F\x98\x80").unwrap() + 2;
        let mut out = parser.push_bytes(&full[..split_at]);
        assert!(out.is_empty());
        out.extend(parser.push_bytes(&full[split_at..]));
        out.extend(parser.finish());

        assert_eq!(out.len(), 2);
        assert_eq!(out[0].event.as_deref(), Some("message"));
        assert_eq!(out[0].data, "hello\nworld 😀");
        assert_eq!(out[1].event, None);
        assert_eq!(out[1].data, "[DONE]");
    }

    #[test]
    fn ndjson_parser_splits_chunks_and_flushes_tail() {
        let mut parser = NdjsonParser::new();
        let p1 = parser.push_bytes(b"{\"a\":1}\r\n{\"b\":");
        assert_eq!(p1, vec!["{\"a\":1}".to_string()]);
        let p2 = parser.push_bytes(b"2}\n\n{\"c\":3}");
        assert_eq!(p2, vec!["{\"b\":2}".to_string()]);
        let tail = parser.finish();
        assert_eq!(tail, vec!["{\"c\":3}".to_string()]);
    }

    #[test]
    fn detects_image_media_types_and_local_urls() {
        assert_eq!(
            detect_image_media_type("data:image/jpeg;base64,ABC=="),
            ("image/jpeg", "ABC==")
        );
        assert_eq!(
            detect_image_media_type("/9j/4AAQSk"),
            ("image/jpeg", "/9j/4AAQSk")
        );
        assert_eq!(
            detect_image_media_type("iVBORw0KGgo"),
            ("image/png", "iVBORw0KGgo")
        );
        assert!(is_local_url("http://127.0.0.1:11434"));
        assert!(is_local_url("http://localhost:8080/v1"));
        assert!(is_local_url("http://[::1]:8080/v1"));
        assert!(!is_local_url("https://api.openai.com"));
        assert!(!is_local_url("https://evil.com/localhost"));
        assert!(!is_local_url("https://localhost.evil.com/v1"));
        assert!(uses_max_completion_tokens("o3-mini"));
        assert!(uses_max_completion_tokens("openai/o3-mini"));
        assert!(uses_max_completion_tokens("gpt-5"));
        assert!(uses_max_completion_tokens("openai/gpt-5"));
        assert!(!uses_max_completion_tokens("gpt-4o-mini"));
    }
}
