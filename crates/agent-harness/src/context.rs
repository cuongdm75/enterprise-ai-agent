use std::fs;
use std::path::Path;

use agent_llm::{ChatRequest, ChatResponse};
use agent_types::{HarnessConfig, Message, MessageRole, ToolSpec};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const STAGE1_TOOL_PRUNE_BYTES: usize = 1200;
const STAGE3_MSG_TRIM_BYTES: usize = 1200;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CompactionReport {
    pub compacted: bool,
    pub stage_reached: u8,
    pub before_tokens: usize,
    pub after_tokens: usize,
    pub pruned_tool_messages: usize,
    pub archived_messages: usize,
    pub archive_path: Option<String>,
    pub trimmed_messages: usize,
    pub trimmed_system_prompt: bool,
}

/// Estimates tokens in UTF-8/Vietnamese-aware fashion:
/// ASCII characters/bytes ~4 bytes/token, non-ASCII characters ~1.5 chars/token.
pub fn estimate_text_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut ascii_count = 0usize;
    let mut non_ascii_count = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_count += 1;
        } else {
            non_ascii_count += 1;
        }
    }
    let est = (ascii_count as f64 / 4.0) + (non_ascii_count as f64 / 1.5);
    (est.ceil() as usize).max(1)
}

pub fn estimate_message_tokens(msg: &Message) -> usize {
    let mut tokens = 4 + estimate_text_tokens(&msg.content);
    if let Some(ref name) = msg.tool_name {
        tokens += 2 + estimate_text_tokens(name);
    }
    for tc in &msg.tool_calls {
        tokens += 8
            + estimate_text_tokens(&tc.name)
            + estimate_text_tokens(&tc.arguments.to_string());
    }
    tokens += msg.images.len() * 512;
    tokens
}

pub fn estimate_messages_tokens(messages: &[Message]) -> usize {
    messages.iter().map(estimate_message_tokens).sum()
}

pub fn estimate_tools_tokens(tools: &[ToolSpec]) -> usize {
    tools
        .iter()
        .map(|t| {
            12 + estimate_text_tokens(&t.name)
                + estimate_text_tokens(&t.description)
                + estimate_text_tokens(&t.input_schema.to_string())
        })
        .sum()
}

pub fn resolve_token_usage(req: &ChatRequest, resp: &ChatResponse) -> (i64, i64) {
    let in_tokens = if resp.usage.prompt_tokens > 0 {
        resp.usage.prompt_tokens as i64
    } else {
        (estimate_messages_tokens(&req.messages) + estimate_tools_tokens(&req.tools)) as i64
    };

    let out_tokens = if resp.usage.completion_tokens > 0 {
        resp.usage.completion_tokens as i64
    } else {
        let content_toks = estimate_text_tokens(&resp.content);
        let tc_toks: usize = resp
            .tool_calls
            .iter()
            .map(|tc| {
                8 + estimate_text_tokens(&tc.name)
                    + estimate_text_tokens(&tc.arguments.to_string())
            })
            .sum();
        (content_toks + tc_toks) as i64
    };

    (in_tokens, out_tokens)
}

pub fn check_token_budget(
    used_total: i64,
    limit: Option<u64>,
    label: &str,
) -> Result<(), String> {
    if let Some(max_tokens) = limit {
        let used = used_total.max(0) as u64;
        if used >= max_tokens {
            return Err(format!(
                "Token budget exceeded for {label}: used {used} tokens (limit {max_tokens})"
            ));
        }
    }
    Ok(())
}

pub fn truncate_for_prompt(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let suffix = "\n...[truncated]";
    let suffix_chars = suffix.chars().count();
    if max_chars <= suffix_chars + 4 {
        return text.chars().take(max_chars).collect();
    }
    let head: String = text.chars().take(max_chars - suffix_chars).collect();
    format!("{head}{suffix}")
}

fn sanitize_file_stem(file_stem: &str) -> String {
    let trimmed = file_stem.trim().trim_end_matches(".txt");
    let cleaned: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('.');
    if cleaned.is_empty() {
        "payload".to_string()
    } else {
        cleaned.replace("..", "_")
    }
}

fn head_and_tail_chars(text: &str, head_chars: usize, tail_chars: usize) -> (String, String) {
    let total_chars = text.chars().count();
    let head: String = text.chars().take(head_chars).collect();
    let tail: String = if total_chars <= head_chars {
        String::new()
    } else {
        let skip = total_chars.saturating_sub(tail_chars).max(head_chars);
        text.chars().skip(skip).collect()
    };
    (head, tail)
}

pub fn offload_large_payload(
    scratch_dir: &Path,
    job_id: &str,
    file_stem: &str,
    text: &str,
    max_bytes: usize,
) -> std::io::Result<(String, bool)> {
    if text.len() <= max_bytes {
        return Ok((text.to_string(), false));
    }

    let dir = scratch_dir.join(job_id);
    fs::create_dir_all(&dir)?;
    let stem = sanitize_file_stem(file_stem);
    let rel_name = format!("{stem}.txt");
    let out_path = dir.join(&rel_name);
    fs::write(&out_path, text)?;

    let total_bytes = text.len();
    let total_lines = text.lines().count().max(1);
    let (head, tail) = head_and_tail_chars(text, 600, 300);

    let mut preview = format!(
        "[Payload offloaded ({total_bytes} bytes, {total_lines} lines) to `{}` (`{rel_name}`) — call `scratch__read_chunk` with {{\"path\": \"{rel_name}\", \"offset\": 0, \"max_bytes\": 4096}} OR {{\"path\": \"{rel_name}\", \"start_line\": 1, \"max_lines\": 100}} to read more]\n--- HEAD (first 600 chars) ---\n{head}",
        out_path.display()
    );
    if !tail.is_empty() {
        preview.push_str(&format!("\n--- TAIL (last 300 chars) ---\n{tail}"));
    }

    Ok((preview, true))
}

pub struct ContextManager<'a> {
    config: &'a HarnessConfig,
    scratch_dir: &'a Path,
    job_id: &'a str,
    scope_label: &'a str,
}

impl<'a> ContextManager<'a> {
    pub fn new(
        config: &'a HarnessConfig,
        scratch_dir: &'a Path,
        job_id: &'a str,
        scope_label: &'a str,
    ) -> Self {
        Self {
            config,
            scratch_dir,
            job_id,
            scope_label,
        }
    }

    pub fn prepare_messages(
        &self,
        messages: &mut Vec<Message>,
        tools: &[ToolSpec],
    ) -> CompactionReport {
        self.prepare_messages_inner(messages, tools, true)
    }

    /// Compacts messages for tool-less LLM calls (Planner, Evaluator, Skill-Improver):
    /// trims oversized messages in-place instead of offloading to `scratch__read_chunk`,
    /// which tool-less agents cannot invoke.
    pub fn prepare_toolless_messages(&self, messages: &mut Vec<Message>) -> CompactionReport {
        self.prepare_messages_inner(messages, &[], false)
    }

    fn prepare_messages_inner(
        &self,
        messages: &mut Vec<Message>,
        tools: &[ToolSpec],
        allow_scratch_offload: bool,
    ) -> CompactionReport {
        let trigger_budget = (self.config.context_window_tokens as f64
            * self.config.compact_trigger_ratio.clamp(0.4, 0.92))
            as usize;
        let hard_budget = (self.config.context_window_tokens as f64 * 0.90) as usize;
        let before_tokens = estimate_messages_tokens(messages) + estimate_tools_tokens(tools);

        let mut report = CompactionReport {
            compacted: false,
            stage_reached: 0,
            before_tokens,
            after_tokens: before_tokens,
            ..Default::default()
        };

        if before_tokens <= trigger_budget {
            return report;
        }

        let scope_clean = sanitize_file_stem(self.scope_label);
        let keep_recent = self.config.compact_keep_recent_messages;

        // Stage 1: prune old Tool messages outside trailing keep_recent
        let protect_from = messages.len().saturating_sub(keep_recent);
        for (idx, msg) in messages.iter_mut().take(protect_from).enumerate() {
            if msg.role != MessageRole::Tool {
                continue;
            }
            let mut changed = false;
            if !msg.images.is_empty() {
                msg.images.clear();
                changed = true;
            }
            if msg.content.len() > STAGE1_TOOL_PRUNE_BYTES
                && !msg.content.starts_with("[Pruned tool result")
            {
                let original_len = msg.content.len();
                let short_head: String = msg.content.chars().take(180).collect();
                let uuid8 = &Uuid::new_v4().to_string()[..8];
                let pointer = if allow_scratch_offload {
                    match write_scratch_text(
                        self.scratch_dir,
                        self.job_id,
                        &format!("pruned_{scope_clean}_{idx}_{uuid8}.txt"),
                        &msg.content,
                    ) {
                        Ok(rel_name) => format!(
                            "[Pruned tool result ({original_len} bytes) archived to `{rel_name}` — call `scratch__read_chunk` with {{\"path\": \"{rel_name}\", \"offset\": 0, \"max_bytes\": 4096}} or {{\"path\": \"{rel_name}\", \"start_line\": 1, \"max_lines\": 100}}. Preview: {short_head}...]"
                        ),
                        Err(_) => format!(
                            "[Pruned tool result ({original_len} bytes). Preview: {short_head}...]"
                        ),
                    }
                } else {
                    format!("[Pruned tool result ({original_len} bytes). Preview: {short_head}...]")
                };
                msg.content = pointer;
                changed = true;
            }
            if changed {
                report.pruned_tool_messages += 1;
                report.compacted = true;
                report.stage_reached = report.stage_reached.max(1);
            }
        }

        let after_stage1 = estimate_messages_tokens(messages) + estimate_tools_tokens(tools);
        if after_stage1 <= trigger_budget {
            report.after_tokens = after_stage1;
            return report;
        }

        // Stage 2: archive evicted middle while keeping System, initial User, and trailing keep_recent
        // WITHOUT splitting an Assistant(tool_calls) from its Tool results.
        let mut keep_head = 0usize;
        if messages.first().is_some_and(|m| m.role == MessageRole::System) {
            keep_head = 1;
        }
        if messages
            .get(keep_head)
            .is_some_and(|m| m.role == MessageRole::User)
        {
            keep_head += 1;
        }

        let mut tail_start = messages.len().saturating_sub(keep_recent).max(keep_head);
        while tail_start > keep_head
            && tail_start < messages.len()
            && messages[tail_start].role == MessageRole::Tool
        {
            tail_start -= 1;
        }
        if tail_start > keep_head
            && tail_start == messages.len()
            && messages[tail_start - 1].role == MessageRole::Assistant
            && !messages[tail_start - 1].tool_calls.is_empty()
        {
            tail_start -= 1;
        }

        let middle_len = tail_start.saturating_sub(keep_head);
        let single_existing_digest = middle_len == 1
            && messages[keep_head]
                .content
                .trim_start()
                .starts_with("<compacted_context>");

        if middle_len > 0 && !single_existing_digest {
            let evicted = &messages[keep_head..tail_start];
            let archived_count = evicted.len();
            let digest_lines = summarize_evicted_messages(evicted, 750);
            let digest_body = if allow_scratch_offload {
                let archive_text = format_archived_messages(evicted);
                let archive_bytes = archive_text.len();
                let uuid8 = &Uuid::new_v4().to_string()[..8];
                let archive_rel = format!("compacted_{scope_clean}_{uuid8}.txt");

                let archive_location = match write_scratch_text(
                    self.scratch_dir,
                    self.job_id,
                    &archive_rel,
                    &archive_text,
                ) {
                    Ok(rel) => {
                        let full = self.scratch_dir.join(self.job_id).join(&rel);
                        report.archive_path = Some(full.to_string_lossy().to_string());
                        format!("`{}` (`{rel}`)", full.display())
                    }
                    Err(_) => format!("`(archive write failed: {archive_rel})`"),
                };

                format!(
                    "<compacted_context>\n\
                     Archived {archived_count} earlier message(s) ({archive_bytes} bytes) to {archive_location}.\n\
                     Use `scratch__read_chunk` with {{\"path\": \"{archive_rel}\", \"offset\": 0, \"max_bytes\": 4096}} or {{\"path\": \"{archive_rel}\", \"start_line\": 1, \"max_lines\": 100}} if you need exact earlier details.\n\
                     {digest_lines}\n\
                     </compacted_context>"
                )
            } else {
                format!(
                    "<compacted_context>\n\
                     Compacted {archived_count} earlier message(s):\n\
                     {digest_lines}\n\
                     </compacted_context>"
                )
            };
            let digest_msg = Message::user(digest_body);

            messages.splice(keep_head..tail_start, std::iter::once(digest_msg));
            report.archived_messages = archived_count;
            report.compacted = true;
            report.stage_reached = report.stage_reached.max(2);
        }

        let after_stage2 = estimate_messages_tokens(messages) + estimate_tools_tokens(tools);
        if after_stage2 <= hard_budget {
            report.after_tokens = after_stage2;
            return report;
        }

        // Stage 3: if still > hard_budget, trim oversized non-system messages (head+tail, offload full to scratch
        // when scratch tools are available; preserve <compacted_context> wrapper intact), and if system prompt
        // > 50% hard_budget trim XML sections safely.
        let mut current_tokens = after_stage2;
        for idx in 0..messages.len() {
            if current_tokens <= hard_budget {
                break;
            }
            if messages[idx].role == MessageRole::System {
                continue;
            }
            let mut modified = false;
            if !messages[idx].images.is_empty() {
                messages[idx].images.clear();
                modified = true;
            }
            if messages[idx].content.len() > STAGE3_MSG_TRIM_BYTES {
                if messages[idx]
                    .content
                    .trim_start()
                    .starts_with("<compacted_context>")
                {
                    if trim_compacted_digest_in_place(&mut messages[idx].content, 360) {
                        modified = true;
                    }
                } else if allow_scratch_offload {
                    let uuid8 = &Uuid::new_v4().to_string()[..8];
                    let stem = format!("trimmed_{scope_clean}_{idx}_{uuid8}");
                    match offload_large_payload(
                        self.scratch_dir,
                        self.job_id,
                        &stem,
                        &messages[idx].content,
                        STAGE3_MSG_TRIM_BYTES,
                    ) {
                        Ok((trimmed, true)) => {
                            messages[idx].content = trimmed;
                            modified = true;
                        }
                        Ok((_, false)) => {}
                        Err(_) => {
                            let (head, tail) = head_and_tail_chars(&messages[idx].content, 600, 300);
                            messages[idx].content = format!(
                                "[Message trimmed to fit hard context budget]\n{head}\n...\n{tail}"
                            );
                            modified = true;
                        }
                    }
                } else {
                    let (head, tail) = head_and_tail_chars(&messages[idx].content, 600, 300);
                    messages[idx].content = format!(
                        "[Message trimmed to fit hard context budget]\n{head}\n...\n{tail}"
                    );
                    modified = true;
                }
            }
            if modified {
                report.trimmed_messages += 1;
                report.compacted = true;
                report.stage_reached = report.stage_reached.max(3);
                current_tokens = estimate_messages_tokens(messages) + estimate_tools_tokens(tools);
            }
        }

        let sys_limit = hard_budget / 2;
        if let Some(sys) = messages.iter_mut().find(|m| m.role == MessageRole::System)
            && estimate_message_tokens(sys) > sys_limit
        {
            let mut sys_trimmed = false;
            for cap in [1200usize, 400, 120, 0] {
                if estimate_message_tokens(sys) <= sys_limit {
                    break;
                }
                for tag in [
                    "knowledge",
                    "active_skills",
                    "app_playbooks",
                    "server_instructions",
                    "active_tools",
                    "user_rules",
                ] {
                    if estimate_message_tokens(sys) <= sys_limit {
                        break;
                    }
                    if trim_xml_section_tail(&mut sys.content, tag, cap) {
                        sys_trimmed = true;
                    }
                }
            }
            if sys_trimmed {
                report.trimmed_system_prompt = true;
                report.compacted = true;
                report.stage_reached = report.stage_reached.max(3);
            }
        }

        report.after_tokens = estimate_messages_tokens(messages) + estimate_tools_tokens(tools);
        report
    }
}

fn trim_compacted_digest_in_place(content: &mut String, max_summary_chars: usize) -> bool {
    const CLOSE: &str = "</compacted_context>";
    let Some(close_idx) = content.rfind(CLOSE) else {
        return false;
    };
    let body = content[..close_idx].trim_end();
    if body.chars().count() <= max_summary_chars {
        return false;
    }
    let truncated: String = body.chars().take(max_summary_chars).collect();
    *content = format!("{truncated}\n...[digest trimmed]\n{CLOSE}");
    true
}

fn write_scratch_text(
    scratch_dir: &Path,
    job_id: &str,
    rel_name: &str,
    content: &str,
) -> std::io::Result<String> {
    let dir = scratch_dir.join(job_id);
    fs::create_dir_all(&dir)?;
    let out_path = dir.join(rel_name);
    fs::write(&out_path, content)?;
    Ok(rel_name.to_string())
}

fn format_archived_messages(messages: &[Message]) -> String {
    let mut out = String::new();
    for (idx, m) in messages.iter().enumerate() {
        let role = match m.role {
            MessageRole::System => "system",
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::Tool => "tool",
        };
        out.push_str(&format!("=== Message #{idx} [{role}]"));
        if let Some(ref tool_name) = m.tool_name {
            out.push_str(&format!(" tool={tool_name}"));
        }
        out.push_str(" ===\n");
        if !m.tool_calls.is_empty() {
            let names: Vec<&str> = m.tool_calls.iter().map(|t| t.name.as_str()).collect();
            out.push_str(&format!("[tool_calls: {}]\n", names.join(", ")));
        }
        if !m.content.is_empty() {
            out.push_str(&m.content);
            out.push('\n');
        }
        if !m.images.is_empty() {
            out.push_str(&format!("[images: {}]\n", m.images.len()));
        }
        out.push('\n');
    }
    out
}

fn summarize_evicted_messages(messages: &[Message], max_chars: usize) -> String {
    let mut lines = Vec::new();
    for (i, m) in messages.iter().enumerate() {
        let role = match m.role {
            MessageRole::System => "system",
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::Tool => "tool",
        };
        let mut label = role.to_string();
        if let Some(ref tname) = m.tool_name {
            label.push(':');
            label.push_str(tname);
        } else if !m.tool_calls.is_empty() {
            let calls: Vec<&str> = m.tool_calls.iter().map(|c| c.name.as_str()).collect();
            label.push_str(&format!("->[{}]", calls.join(", ")));
        }
        let one_line: String = m
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(120)
            .collect();
        lines.push(format!("- #{i} {label}: {one_line}"));
    }
    truncate_for_prompt(&lines.join("\n"), max_chars)
}

fn trim_xml_section_tail(content: &mut String, tag: &str, max_inner_chars: usize) -> bool {
    let open_tag = format!("<{tag}>");
    let close_tag = format!("</{tag}>");
    let Some(start) = content.find(&open_tag) else {
        return false;
    };
    let inner_start = start + open_tag.len();
    let Some(rel_end) = content[inner_start..].find(&close_tag) else {
        return false;
    };
    let inner_end = inner_start + rel_end;
    let inner = content[inner_start..inner_end].trim();
    if inner.chars().count() <= max_inner_chars {
        return false;
    }

    let replacement = if max_inner_chars == 0 {
        "\n[trimmed to fit context budget]\n".to_string()
    } else {
        let head: String = inner.chars().take(max_inner_chars).collect();
        format!("\n{head}\n...[trimmed to fit context budget]\n")
    };
    content.replace_range(inner_start..inner_end, &replacement);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_llm::TokenUsage;
    use agent_types::ToolCall;
    use serde_json::json;
    use tempfile::TempDir;

    fn test_config(window: usize, ratio: f64, keep_recent: usize) -> HarnessConfig {
        HarnessConfig {
            context_window_tokens: window,
            compact_trigger_ratio: ratio,
            compact_keep_recent_messages: keep_recent,
            ..Default::default()
        }
    }

    #[test]
    fn vietnamese_and_ascii_token_estimation() {
        assert_eq!(estimate_text_tokens(""), 0);
        // 400 ASCII chars -> 100 tokens
        let ascii = "a".repeat(400);
        assert_eq!(estimate_text_tokens(&ascii), 100);

        // Non-ASCII Vietnamese diacritics ~1.5 chars/tok (higher than bytes/4)
        let vn = "àáạảãâầấậẩẫăằắặẳẵ".repeat(10); // 170 non-ASCII chars -> ~114 tokens
        let vn_tokens = estimate_text_tokens(&vn);
        assert!((110..=120).contains(&vn_tokens), "got {vn_tokens}");

        // Image message adds 512 per image
        let msg = Message::user_with_images("hello", vec!["img1".into(), "img2".into()]);
        assert!(estimate_message_tokens(&msg) >= 1024);

        let tools = vec![ToolSpec {
            name: "file__read_chunk".into(),
            description: "Read a chunk of a file".into(),
            input_schema: json!({"type":"object","required":["path"]}),
        }];
        assert!(estimate_tools_tokens(&tools) > 12);
    }

    #[test]
    fn resolve_token_usage_uses_provider_or_fallback() {
        let req = ChatRequest {
            messages: vec![Message::system("sys"), Message::user("Xin chào Việt Nam")],
            tools: vec![],
        };
        let zero_resp = ChatResponse {
            content: "Đây là câu trả lời tiếng Việt.".into(),
            tool_calls: vec![],
            usage: TokenUsage::default(),
        };
        let (in_est, out_est) = resolve_token_usage(&req, &zero_resp);
        assert!(in_est > 0);
        assert!(out_est > 0);

        let provider_resp = ChatResponse {
            content: "ok".into(),
            tool_calls: vec![],
            usage: TokenUsage {
                prompt_tokens: 123,
                completion_tokens: 45,
            },
        };
        assert_eq!(resolve_token_usage(&req, &provider_resp), (123, 45));
    }

    #[test]
    fn offload_large_payload_writes_scratch_with_head_tail_and_instructions() {
        let tmp = TempDir::new().unwrap();
        let small = offload_large_payload(tmp.path(), "job1", "step_1", "short", 100).unwrap();
        assert_eq!(small, ("short".to_string(), false));

        let head_part = "H".repeat(600);
        let mid_part = "M".repeat(2000);
        let tail_part = "T".repeat(300);
        let big = format!("{head_part}\n{mid_part}\n{tail_part}");
        let (preview, offloaded) =
            offload_large_payload(tmp.path(), "job1", "step_2", &big, 1000).unwrap();
        assert!(offloaded);
        assert!(preview.contains("scratch__read_chunk"));
        assert!(preview.contains("offset"));
        assert!(preview.contains("max_bytes"));
        assert!(preview.contains("start_line"));
        assert!(preview.contains("max_lines"));
        assert!(preview.contains(&head_part));
        assert!(preview.contains(&tail_part));

        let saved = fs::read_to_string(tmp.path().join("job1").join("step_2.txt")).unwrap();
        assert_eq!(saved, big);
    }

    #[test]
    fn compaction_stage1_prunes_old_tool_messages_and_drops_images() {
        let tmp = TempDir::new().unwrap();
        // window=1200, trigger=0.72 -> 864 tokens
        let cfg = test_config(1200, 0.72, 2);
        let mgr = ContextManager::new(&cfg, tmp.path(), "j1", "job");

        let mut old_tool = Message::tool_result("word__read", Some("c1".into()), "X".repeat(3000));
        old_tool.images = vec!["base64data".into()];

        let mut messages = vec![
            Message::system("System"),
            Message::user("Read doc"),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c1".into()),
                    name: "word__read".into(),
                    arguments: json!({}),
                }],
            ),
            old_tool,
            Message::user("Continue"),
            Message::assistant("Done", vec![]),
        ];

        let report = mgr.prepare_messages(&mut messages, &[]);
        assert!(report.compacted);
        assert_eq!(report.stage_reached, 1);
        assert_eq!(report.pruned_tool_messages, 1);
        assert!(messages[3].images.is_empty());
        assert!(messages[3].content.contains("scratch__read_chunk"));
        assert!(report.after_tokens <= 864);
    }

    #[test]
    fn compaction_stage2_archives_middle_without_splitting_tool_pairs() {
        let tmp = TempDir::new().unwrap();
        // window=700, trigger=0.70 -> 490 tokens, keep_recent=2
        let cfg = test_config(700, 0.70, 2);
        let mgr = ContextManager::new(&cfg, tmp.path(), "j2", "worker_a");

        // Index 4 is Assistant with 2 tool calls; indices 5 and 6 are its Tool results.
        // With keep_recent=2, naive slice would start at index 5 (Tool), splitting idx 4 from 5..6!
        // ContextManager must back up tail_start to idx 4 so Assistant+Tools stay paired.
        let mut messages = vec![
            Message::system("Sys"),
            Message::user("Initial user request"),
            Message::assistant("Step 1 ".repeat(180), vec![]),
            Message::user("Followup ".repeat(180)),
            Message::assistant(
                "",
                vec![
                    ToolCall {
                        id: Some("tc1".into()),
                        name: "file__inspect".into(),
                        arguments: json!({"path": "a.txt"}),
                    },
                    ToolCall {
                        id: Some("tc2".into()),
                        name: "file__read_chunk".into(),
                        arguments: json!({"path": "a.txt"}),
                    },
                ],
            ),
            Message::tool_result("file__inspect", Some("tc1".into()), "ok1"),
            Message::tool_result("file__read_chunk", Some("tc2".into()), "ok2"),
        ];

        let report = mgr.prepare_messages(&mut messages, &[]);
        assert!(report.compacted);
        assert_eq!(report.stage_reached, 2);
        assert_eq!(report.archived_messages, 2);
        assert!(report.archive_path.as_ref().is_some_and(|p| Path::new(p).exists()));
        // Layout: [System, User, Digest(<compacted_context>), Assistant(tc1,tc2), Tool(tc1), Tool(tc2)]
        assert_eq!(messages.len(), 6);
        assert_eq!(messages[0].role, MessageRole::System);
        assert_eq!(messages[1].role, MessageRole::User);
        assert!(messages[2].content.contains("<compacted_context>"));
        assert!(messages[2].content.contains("</compacted_context>"));
        assert_eq!(messages[3].role, MessageRole::Assistant);
        assert_eq!(messages[3].tool_calls.len(), 2);
        assert_eq!(messages[4].role, MessageRole::Tool);
        assert_eq!(messages[5].role, MessageRole::Tool);
    }

    #[test]
    fn compaction_stage3_trims_oversized_messages_and_system_sections_safely() {
        let tmp = TempDir::new().unwrap();
        // window=1000, hard_budget=900, 50% hard_budget=450
        let cfg = test_config(1000, 0.72, 4);
        let mgr = ContextManager::new(&cfg, tmp.path(), "j3", "job");

        let huge_kb = format!(
            "Base instructions.\n<knowledge>\n{}\n</knowledge>\n<active_skills>\n{}\n</active_skills>\n<app_playbooks>\n{}\n</app_playbooks>",
            "Knowledge line. ".repeat(200),
            "Skill line. ".repeat(200),
            "Playbook line. ".repeat(200),
        );
        let mut messages = vec![
            Message::system(huge_kb),
            Message::user("Huge input: ".to_string() + &"Z".repeat(5000)),
        ];

        let report = mgr.prepare_messages(&mut messages, &[]);
        assert!(report.compacted);
        assert_eq!(report.stage_reached, 3);
        assert!(report.trimmed_messages >= 1);
        assert!(report.trimmed_system_prompt);
        assert!(messages[0].content.contains("</knowledge>"));
        assert!(messages[0].content.contains("</active_skills>"));
        assert!(messages[0].content.contains("</app_playbooks>"));
        assert!(messages[1].content.contains("scratch__read_chunk"));
    }

    #[test]
    fn budget_checks_and_prompt_truncation() {
        assert!(check_token_budget(500, None, "job").is_ok());
        assert!(check_token_budget(500, Some(1000), "job").is_ok());
        let err = check_token_budget(1000, Some(1000), "job-1").unwrap_err();
        assert!(err.contains("job-1"));

        let vn = "Xin chào Việt Nam ".repeat(20);
        let truncated = truncate_for_prompt(&vn, 30);
        assert!(truncated.chars().count() <= 30);
        assert!(truncated.ends_with("...[truncated]"));
        assert_eq!(truncate_for_prompt("short", 100), "short");
        assert_eq!(truncate_for_prompt("short", 0), "");
    }

    #[test]
    fn stage1_unique_scratch_files_and_stage3_preserves_digest_and_toolless_safety() {
        let tmp = TempDir::new().unwrap();
        let cfg = test_config(900, 0.60, 2);
        let mgr = ContextManager::new(&cfg, tmp.path(), "j_unique", "job");

        // Run Stage 1 twice across shifting indices to verify older pruned files are not overwritten.
        let mut msgs = vec![
            Message::system("Sys"),
            Message::user("Start"),
            Message::tool_result("word__get_text", Some("t1".into()), "A".repeat(3000)),
            Message::user("Mid"),
            Message::assistant("Ok", vec![]),
        ];
        let r1 = mgr.prepare_messages(&mut msgs, &[]);
        assert!(r1.pruned_tool_messages >= 1);

        // Insert another large tool result later and compact again
        msgs.insert(2, Message::tool_result("word__get_text", Some("t0".into()), "B".repeat(3000)));
        let r2 = mgr.prepare_messages(&mut msgs, &[]);
        assert!(r2.compacted);

        let scratch_entries: Vec<_> = fs::read_dir(tmp.path().join("j_unique"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("pruned_"))
            .collect();
        assert!(
            scratch_entries.len() >= 2,
            "expected distinct pruned scratch files, got {}",
            scratch_entries.len()
        );

        // Tool-less compaction must never emit unreachable scratch__read_chunk pointers
        let mut toolless_msgs = vec![
            Message::system("Sys"),
            Message::user("Huge user payload ".to_string() + &"X".repeat(5000)),
        ];
        let r3 = mgr.prepare_toolless_messages(&mut toolless_msgs);
        assert!(r3.compacted);
        assert!(!toolless_msgs[1].content.contains("scratch__read_chunk"));
        assert!(toolless_msgs[1].content.contains("[Message trimmed"));

        // Stage 3 preserves <compacted_context> wrapper and trims <active_tools> when over sys_limit
        let huge_sys = format!(
            "Core.\n<active_tools>\n{}\n</active_tools>",
            "- `tool__x`: description line\n".repeat(200)
        );
        let mut digest_msgs = vec![
            Message::system(huge_sys),
            Message::user("Goal"),
            Message::user(format!(
                "<compacted_context>\nArchived 5 messages.\n{}\n</compacted_context>",
                "- line\n".repeat(400)
            )),
        ];
        let r4 = mgr.prepare_messages(&mut digest_msgs, &[]);
        assert!(r4.compacted);
        assert!(r4.trimmed_system_prompt);
        assert!(digest_msgs[2].content.trim_start().starts_with("<compacted_context>"));
        assert!(digest_msgs[2].content.contains("</compacted_context>"));
        assert!(digest_msgs[0].content.contains("</active_tools>"));
    }
}
