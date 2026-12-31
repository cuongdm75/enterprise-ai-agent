use std::fs;
use std::path::Path;

use agent_llm::{ChatRequest, ChatResponse};
use agent_types::{HarnessConfig, Message, MessageRole, ToolSpec};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const STAGE1_TOOL_PRUNE_BYTES: usize = 600;
const STAGE3_MSG_TRIM_BYTES: usize = 1200;
const STALE_EPHEMERAL_PRUNE_BYTES: usize = 400;
const STALE_EPHEMERAL_KEEP_RECENT: usize = 4;
const MICRO_COMPACT_KEEP_RECENT: usize = 2;

/// Effective early-compaction trigger ratio cap (68% of window) applied when
/// `HarnessConfig::compact_trigger_ratio` is at default (`0.68`) or higher, so compaction
/// triggers inside the 60–70% pre-context-rot band while keeping explicit lower ratios intact.
pub const EARLY_COMPACT_TRIGGER_RATIO_CAP: f64 = 0.68;

/// Dynamic tail boundary markers separating the frozen KV-cacheable static prefix of
/// `messages[0]` from mutable/ephemeral per-job or per-turn sections.
pub const STATIC_DYNAMIC_BOUNDARY_MARKERS: &[&str] = &[
    "\n<knowledge>\n",
    "<knowledge>",
    "\n<externalized_state>\n",
    "<externalized_state>",
    "\n<context_handoff>\n",
    "<context_handoff>",
    "\n<session_handoff>\n",
    "<session_handoff>",
    "\n<round_digest>\n",
    "<round_digest>",
    "\n<board_context>\n",
    "<board_context>",
    "\n<compacted_context>\n",
    "<compacted_context>",
    "\n<scratchpad>\n",
    "<scratchpad>",
    "\n<relevant_subtools>",
    "<relevant_subtools>",
    "\n\n[Runtime Model Identity]",
    "[Runtime Model Identity]",
    "\n[Turn Context]",
    "[Turn Context]",
    "\n\n[Save-Early",
];

/// Extracts the frozen static prefix of a system prompt (`messages[0]`), cutting at the
/// earliest dynamic/ephemeral boundary marker so KV-cache prefix hashing stays invariant
/// across `<knowledge>`, `<externalized_state>`, `<context_handoff>`, `<compacted_context>`,
/// `<scratchpad>`, `<relevant_subtools>`, `[Runtime Model Identity]`, and `[Turn Context]`.
pub fn extract_static_prompt_prefix(system_content: &str) -> &str {
    let earliest = STATIC_DYNAMIC_BOUNDARY_MARKERS
        .iter()
        .filter_map(|marker| system_content.find(marker))
        .min();
    let slice = match earliest {
        Some(idx) => &system_content[..idx],
        None => system_content,
    };
    slice.trim_end()
}

/// Computes a deterministic BLAKE3 hex hash over [`extract_static_prompt_prefix`].
pub fn static_prompt_prefix_hash(system_content: &str) -> String {
    blake3::hash(extract_static_prompt_prefix(system_content).as_bytes())
        .to_hex()
        .to_string()
}

/// Compresses `(round, score, approved, findings)` evaluation history into a compact
/// `<round_digest>...</round_digest>` block keeping the latest round details intact and
/// deduplicating repeated findings from older rounds.
///
/// Returns an empty string when `prior_rounds` is empty or `max_chars == 0`.
pub fn compact_round_digest(
    prior_rounds: &[(i64, i64, bool, Vec<String>)],
    max_chars: usize,
) -> String {
    if prior_rounds.is_empty() || max_chars == 0 {
        return String::new();
    }

    let open_tag = "<round_digest>\n";
    let close_tag = "\n</round_digest>";
    if max_chars <= open_tag.len() + close_tag.len() {
        return "<round_digest></round_digest>"
            .chars()
            .take(max_chars)
            .collect();
    }
    let body_budget = max_chars - open_tag.len() - close_tag.len();

    let latest_idx = prior_rounds.len() - 1;
    let (latest_round, latest_score, latest_approved, ref latest_findings) =
        prior_rounds[latest_idx];
    let latest_status = if latest_approved {
        "approved"
    } else {
        "rejected"
    };
    let mut latest_block = format!("Latest Round {latest_round}: {latest_score}/100 ({latest_status})");
    if !latest_findings.is_empty() {
        latest_block.push_str("\nFindings:");
        for f in latest_findings {
            let trimmed = f.trim();
            if !trimmed.is_empty() {
                latest_block.push_str(&format!("\n- {trimmed}"));
            }
        }
    }

    let mut older_lines: Vec<String> = Vec::new();
    if latest_idx > 0 {
        let mut seen_findings: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for f in latest_findings {
            let key = f.trim().to_ascii_lowercase();
            if !key.is_empty() {
                seen_findings.insert(key);
            }
        }

        let mut deduped_older_findings: Vec<(String, usize)> = Vec::new();
        let mut finding_pos: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for (round, score, approved, findings) in &prior_rounds[..latest_idx] {
            let st = if *approved { "approved" } else { "rejected" };
            let mut new_count = 0usize;
            for f in findings {
                let trimmed = f.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let key = trimmed.to_ascii_lowercase();
                if seen_findings.contains(&key) {
                    if let Some(&pos) = finding_pos.get(&key) {
                        deduped_older_findings[pos].1 += 1;
                    }
                    continue;
                }
                seen_findings.insert(key.clone());
                let pos = deduped_older_findings.len();
                finding_pos.insert(key, pos);
                deduped_older_findings.push((truncate_single_line(trimmed, 140), 1));
                new_count += 1;
            }
            older_lines.push(format!(
                "- Round {round}: {score}/100 ({st}, {new_count} unique prior finding(s))"
            ));
        }

        if !deduped_older_findings.is_empty() {
            older_lines.push("Earlier Unique Findings:".to_string());
            for (text, count) in deduped_older_findings {
                if count > 1 {
                    older_lines.push(format!("- {text} (x{count})"));
                } else {
                    older_lines.push(format!("- {text}"));
                }
            }
        }
    }

    let mut body = latest_block.clone();
    if !older_lines.is_empty() {
        let older_block = format!("\nPrior Rounds:\n{}", older_lines.join("\n"));
        if body.chars().count() + older_block.chars().count() <= body_budget {
            body.push_str(&older_block);
        } else {
            let remaining = body_budget.saturating_sub(body.chars().count());
            if remaining > 24 {
                let clipped_older = truncate_for_prompt(&older_block, remaining);
                body.push_str(&clipped_older);
            }
        }
    }

    if body.chars().count() > body_budget {
        body = truncate_for_prompt(&body, body_budget);
    }

    format!("{open_tag}{body}{close_tag}")
}

/// Computes [`static_prompt_prefix_hash`] for `messages[0]` when it is a `System` message.
pub fn messages_static_prefix_hash(messages: &[Message]) -> Option<String> {
    messages
        .first()
        .filter(|m| m.role == MessageRole::System)
        .map(|m| static_prompt_prefix_hash(&m.content))
}

/// Returns the effective compaction trigger ratio: caps default/higher ratios (`>= 0.70`)
/// at [`EARLY_COMPACT_TRIGGER_RATIO_CAP`] (`0.68`) to avoid context rot, while preserving
/// explicit lower ratios intact (matching `agent-types` default `0.68`).
pub fn effective_compact_trigger_ratio(configured_ratio: f64) -> f64 {
    let clamped = configured_ratio.clamp(0.4, 0.92);
    if clamped >= 0.70 {
        EARLY_COMPACT_TRIGGER_RATIO_CAP
    } else {
        clamped
    }
}

/// Computes the pre-compaction Save-Early warning token threshold (~55–62% window band).
pub fn pre_compaction_warning_tokens(context_window_tokens: usize, configured_ratio: f64) -> usize {
    let effective = effective_compact_trigger_ratio(configured_ratio);
    let warn_ratio = (effective - 0.10).clamp(0.45, 0.62);
    (context_window_tokens.max(1) as f64 * warn_ratio) as usize
}

/// Maximum commands/lines emitted inline by [`compact_list_commands_scoped`] when no explicit filter is given.
pub const SCOPED_LIST_COMMANDS_DEFAULT_CAP: usize = 24;
/// Maximum commands/lines emitted inline by [`compact_list_commands_scoped`] when an explicit filter/query/category is given.
pub const SCOPED_LIST_COMMANDS_FILTERED_CAP: usize = 32;
/// Hard byte ceiling for [`compact_list_commands_scoped`] responses returned into LLM context.
pub const SCOPED_LIST_COMMANDS_MAX_BYTES: usize = 2_400;

/// Normalizes a Craft launcher app identifier (e.g. `"MailCraft"`, `"word-cli"` -> `"mail"`, `"word"`).
pub fn normalize_craft_app_server(app: &str) -> String {
    app.trim()
        .to_ascii_lowercase()
        .trim_end_matches("-cli")
        .trim_end_matches("craft")
        .to_string()
}

/// Returns `true` if the unprefixed raw tool name is a command-discovery tool
/// (`*_list_commands`, `*_command_list`, or `*_list_functions`).
pub fn is_raw_command_discovery_tool(raw_tool: &str) -> bool {
    let raw = raw_tool.trim().to_ascii_lowercase();
    raw == "list_commands"
        || raw.ends_with("_list_commands")
        || raw == "command_list"
        || raw.ends_with("_command_list")
        || raw == "list_functions"
        || raw.ends_with("_list_functions")
}

/// Returns `true` if `tool_name` is a `*_list_commands`, `*_command_list`, or
/// `*_list_functions` discovery tool.
pub fn is_list_commands_tool(tool_name: &str) -> bool {
    tool_name
        .split_once("__")
        .is_some_and(|(_, raw)| is_raw_command_discovery_tool(raw))
}

/// Unwraps a direct discovery call (`*_list_commands`, `*_command_list`, `*_list_functions`,
/// or `*_tool_search`) or a `craft__craft_call_tool { app, tool, ... }` wrapper into
/// `(normalized_server, raw_tool, effective_args)`.
pub fn unwrap_discovery_tool_call(
    tool_name: &str,
    args: &serde_json::Value,
) -> Option<(String, String, serde_json::Value)> {
    if tool_name.trim().eq_ignore_ascii_case("craft__craft_call_tool") {
        let app = args.get("app").and_then(|v| v.as_str())?;
        let inner_tool = args.get("tool").and_then(|v| v.as_str())?.trim();
        let raw_inner = inner_tool
            .split_once("__")
            .map(|(_, r)| r)
            .unwrap_or(inner_tool)
            .trim()
            .to_ascii_lowercase();
        if is_raw_command_discovery_tool(&raw_inner) || raw_inner == "tool_search" {
            let server = normalize_craft_app_server(app);
            if server.is_empty() {
                return None;
            }
            let effective_args = if let Some(inner_obj) = args
                .get("args")
                .or_else(|| args.get("arguments"))
                .and_then(|v| v.as_object())
            {
                let mut merged = inner_obj.clone();
                if let Some(outer_obj) = args.as_object() {
                    for (k, v) in outer_obj {
                        if !matches!(k.as_str(), "app" | "tool" | "args" | "arguments") {
                            merged.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                    }
                }
                serde_json::Value::Object(merged)
            } else {
                args.clone()
            };
            return Some((server, raw_inner, effective_args));
        }
        return None;
    }

    let (server, raw_tool) = tool_name.split_once("__")?;
    let raw = raw_tool.trim().to_ascii_lowercase();
    if is_raw_command_discovery_tool(&raw) || raw == "tool_search" {
        let srv = server.trim().to_ascii_lowercase();
        if srv.is_empty() {
            return None;
        }
        return Some((srv, raw, args.clone()));
    }
    None
}

/// Compacts verbose `*_list_commands` / `*_command_list` JSON output (stripping `label`,
/// `location`, `mutates`, `shortcut`, `menu`, `enabled`, and pretty-printing) into compact
/// `id: params` lines BEFORE scratch offloading or storing into `messages_json`. Returns `None`
/// if `tool_name` is not a command-discovery tool or the text is not a recognized JSON payload.
pub fn compact_list_commands_output(tool_name: &str, raw_text: &str) -> Option<String> {
    if !is_list_commands_tool(tool_name) {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(raw_text.trim()).ok()?;
    let (items, total_hint): (&[serde_json::Value], Option<usize>) = match &val {
        serde_json::Value::Array(arr) => (arr.as_slice(), None),
        serde_json::Value::Object(map) => {
            let arr = map.get("commands")?.as_array()?;
            let total = map
                .get("total")
                .or_else(|| map.get("count"))
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);
            (arr.as_slice(), total)
        }
        _ => return None,
    };

    if items.is_empty() {
        return Some("0 commands.".to_string());
    }

    let mut lines = Vec::with_capacity(items.len());
    for item in items {
        match item {
            serde_json::Value::String(s) => {
                let t = s.trim();
                if !t.is_empty() {
                    lines.push(t.to_string());
                }
            }
            serde_json::Value::Object(obj) => {
                let id = obj
                    .get("id")
                    .or_else(|| obj.get("name"))
                    .or_else(|| obj.get("command"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(id) = id {
                    let params_val = obj
                        .get("params")
                        .or_else(|| obj.get("parameters"))
                        .or_else(|| obj.get("args"));
                    let params_str = match params_val {
                        Some(serde_json::Value::String(s)) => s.trim().to_string(),
                        Some(serde_json::Value::Null) | None => String::new(),
                        Some(other) => other.to_string(),
                    };
                    if params_str.is_empty() {
                        lines.push(id.to_string());
                    } else {
                        let single_line: String =
                            params_str.split_whitespace().collect::<Vec<_>>().join(" ");
                        lines.push(format!("{id}: {}", truncate_for_prompt(&single_line, 240)));
                    }
                } else {
                    lines.push(truncate_for_prompt(&item.to_string(), 240));
                }
            }
            other => lines.push(truncate_for_prompt(&other.to_string(), 240)),
        }
    }

    let header = match total_hint {
        Some(total) if total > lines.len() => format!("{} commands (total {total}):", lines.len()),
        _ => format!("{} commands:", lines.len()),
    };
    Some(format!("{header}\n{}", lines.join("\n")))
}

/// Compacts and bounds runtime command/function/tool discovery responses (`*_list_commands`,
/// `*_command_list`, `*_list_functions`, `*_tool_search`, and `craft__craft_call_tool`-wrapped
/// calls, including non-JSON plain-text outputs) to `<= 24` items/lines (`<= 32` when an explicit
/// `query`/`filter`/`category`/`name`/`subdomain` is supplied) and strictly `<= 2,400` bytes.
/// Excess items are summarized into canonical functional sub-domain counts with a
/// `search_available_tools` hint.
pub fn compact_list_commands_scoped(
    tool_name: &str,
    args: &serde_json::Value,
    raw_text: &str,
    job_query: &str,
    subtool_index: Option<&mcp_router::SubtoolIndex>,
) -> Option<String> {
    let (server, raw_tool, effective_args) = unwrap_discovery_tool_call(tool_name, args)?;
    let domain = mcp_router::AppDomain::from_server_id(&server);
    let dom_hint = domain
        .map(|d| d.canonical_name())
        .unwrap_or(server.as_str());

    let explicit_filters = extract_explicit_filter_terms(&effective_args);
    let explicit_subdomain = effective_args
        .get("subdomain")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| mcp_router::normalize_subdomain_filter(domain, s).or_else(|| Some(s.to_string())));
    let has_explicit_filter = !explicit_filters.is_empty() || explicit_subdomain.is_some();
    let max_items = if has_explicit_filter {
        SCOPED_LIST_COMMANDS_FILTERED_CAP
    } else {
        SCOPED_LIST_COMMANDS_DEFAULT_CAP
    };

    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        return Some("0 commands.".to_string());
    }

    let parsed_json = serde_json::from_str::<serde_json::Value>(trimmed).ok();
    let json_items_and_total: Option<(&[serde_json::Value], Option<usize>)> =
        parsed_json.as_ref().and_then(|val| match val {
            serde_json::Value::Array(arr) => Some((arr.as_slice(), None)),
            serde_json::Value::Object(map) => {
                let arr = ["commands", "functions", "tools", "results", "items"]
                    .iter()
                    .find_map(|key| map.get(*key).and_then(|v| v.as_array()))?;
                let total = ["total", "count", "totalCount", "total_count"]
                    .iter()
                    .find_map(|key| map.get(*key).and_then(|v| v.as_u64()))
                    .map(|n| n as usize);
                Some((arr.as_slice(), total))
            }
            _ => None,
        });

    let Some((items, total_hint)) = json_items_and_total else {
        return Some(bound_plain_text_discovery_output(
            trimmed,
            &server,
            &raw_tool,
            dom_hint,
            max_items,
            SCOPED_LIST_COMMANDS_MAX_BYTES,
        ));
    };

    if items.is_empty() {
        return Some("0 commands.".to_string());
    }

    let default_kind = if raw_tool.contains("function") {
        mcp_router::SubtoolKind::Function
    } else if raw_tool == "tool_search" && server == "pdf" {
        mcp_router::SubtoolKind::CompactTool
    } else {
        mcp_router::SubtoolKind::Command
    };

    let parsed_items: Vec<ScopedDiscoveryItem> = items
        .iter()
        .map(|item| parse_scoped_discovery_item(item, domain, &server, &raw_tool, default_kind))
        .collect();

    let total_count = total_hint.unwrap_or(parsed_items.len()).max(parsed_items.len());

    // Fast path when item count and total are already <= 24 and compact representation fits <= 2,400 bytes.
    if parsed_items.len() <= SCOPED_LIST_COMMANDS_DEFAULT_CAP && total_count <= parsed_items.len() {
        let lines: Vec<String> = parsed_items
            .iter()
            .map(|it| truncate_single_line(&it.line, 180))
            .collect();
        let candidate = format!("{} commands:\n{}", lines.len(), lines.join("\n"));
        if candidate.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES {
            return Some(candidate);
        }
    }

    // Build subdomain counts across all returned items (or augment from SubtoolIndex if partial).
    let mut subdomain_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for it in &parsed_items {
        *subdomain_counts.entry(it.subdomain.clone()).or_insert(0) += 1;
    }
    if total_count > parsed_items.len()
        && let Some(idx) = subtool_index
    {
        let srv_slice = [server.clone()];
        let idx_subdomains = idx.list_subdomains(domain, &srv_slice);
        if !idx_subdomains.is_empty() {
            subdomain_counts.clear();
            for sd in idx_subdomains {
                subdomain_counts.insert(sd.subdomain, sd.count);
            }
        }
    }

    // Build query tokens & optional SubtoolIndex semantic/BM25 boost.
    let explicit_query_str = explicit_filters.join(" ");
    let explicit_tokens = tokenize_discovery_terms(&explicit_query_str);
    let job_tokens = tokenize_discovery_terms(job_query);

    let combined_search_query = if !explicit_query_str.is_empty() && !job_query.trim().is_empty() {
        format!("{explicit_query_str} {}", job_query.trim())
    } else if !explicit_query_str.is_empty() {
        explicit_query_str.clone()
    } else {
        job_query.trim().to_string()
    };

    let mut subtool_rank_boost: std::collections::HashMap<String, f32> =
        std::collections::HashMap::new();
    let mut subtool_sd_boost: std::collections::HashMap<String, f32> =
        std::collections::HashMap::new();
    if let Some(idx) = subtool_index
        && (!combined_search_query.is_empty() || explicit_subdomain.is_some())
    {
        let hits = idx.search(
            &combined_search_query,
            &mcp_router::SubtoolSearchOptions {
                top_k: max_items,
                domain,
                domains: domain.into_iter().collect(),
                subdomain: explicit_subdomain.clone(),
                servers: vec![server.clone()],
                strict_domain_filter: domain.is_some(),
                include_destructive: true,
            },
        );
        for (rank, hit) in hits.into_iter().enumerate() {
            let bonus = (24.0 - (rank as f32 * 0.5)).max(6.0);
            subtool_rank_boost
                .entry(hit.subtool_id.to_ascii_lowercase())
                .and_modify(|v| *v = v.max(bonus))
                .or_insert(bonus);
            let sd_bonus = (8.0 - (rank as f32 * 0.35)).max(1.5);
            subtool_sd_boost
                .entry(hit.subdomain)
                .and_modify(|v| *v = v.max(sd_bonus))
                .or_insert(sd_bonus);
        }
    }

    let has_any_signal = !explicit_tokens.is_empty()
        || !job_tokens.is_empty()
        || explicit_subdomain.is_some()
        || !subtool_rank_boost.is_empty();

    let mut scored: Vec<(f32, usize)> = Vec::with_capacity(parsed_items.len());
    for (idx, it) in parsed_items.iter().enumerate() {
        let mut score = 0.0_f32;
        let id_lower = it.id.to_ascii_lowercase();
        let hay_lower = it.search_haystack.as_str();

        if let Some(ref target_sd) = explicit_subdomain
            && it.subdomain.eq_ignore_ascii_case(target_sd)
        {
            score += 30.0;
        }
        if let Some(&b) = subtool_rank_boost.get(&id_lower) {
            score += b;
        }
        if let Some(&sd_b) = subtool_sd_boost.get(&it.subdomain) {
            score += sd_b;
        }
        for tok in &explicit_tokens {
            if id_lower == *tok {
                score += 18.0;
            } else if id_lower.contains(tok.as_str()) {
                score += 10.0;
            } else if hay_lower.contains(tok.as_str()) {
                score += 5.0;
            }
        }
        for tok in &job_tokens {
            if id_lower == *tok {
                score += 8.0;
            } else if id_lower.contains(tok.as_str()) {
                score += 4.5;
            } else if hay_lower.contains(tok.as_str()) {
                score += 2.0;
            }
        }
        scored.push((score, idx));
    }

    if has_any_signal {
        scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    }

    let selected_indices: Vec<usize> = scored
        .into_iter()
        .take(max_items)
        .map(|(_, idx)| idx)
        .collect();

    let mut candidate_lines: Vec<String> = selected_indices
        .into_iter()
        .map(|idx| truncate_single_line(&parsed_items[idx].line, 160))
        .collect();

    let mut sd_entries: Vec<(String, usize)> = subdomain_counts.into_iter().collect();
    sd_entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let sd_summary: String = sd_entries
        .iter()
        .take(5)
        .map(|(sd, cnt)| format!("{sd}({cnt})"))
        .collect::<Vec<_>>()
        .join(", ");
    let extra_sd = sd_entries.len().saturating_sub(5);
    let sd_summary_full = if extra_sd > 0 {
        format!("{sd_summary}, +{extra_sd} more")
    } else {
        sd_summary
    };

    let build_output = |lines: &[String]| -> String {
        let shown = lines.len();
        let header = format!("{shown} of {total_count} [{server}] commands:");
        let footer = format!(
            "Showing {shown}/{total_count} [{server}] commands. Sub-domains: {sd_summary_full}. Use `search_available_tools` {{\"domain\":\"{dom_hint}\",\"subdomain\":\"...\",\"query\":\"...\"}}."
        );
        if lines.is_empty() {
            format!("{header}\n{footer}")
        } else {
            format!("{header}\n{}\n{footer}", lines.join("\n"))
        }
    };

    let mut out = build_output(&candidate_lines);
    while out.len() > SCOPED_LIST_COMMANDS_MAX_BYTES && !candidate_lines.is_empty() {
        candidate_lines.pop();
        out = build_output(&candidate_lines);
    }

    if out.len() > SCOPED_LIST_COMMANDS_MAX_BYTES {
        out = truncate_utf8_bytes(&out, SCOPED_LIST_COMMANDS_MAX_BYTES);
    }

    Some(out)
}

struct ScopedDiscoveryItem {
    id: String,
    subdomain: String,
    line: String,
    search_haystack: String,
}

fn parse_scoped_discovery_item(
    item: &serde_json::Value,
    domain: Option<mcp_router::AppDomain>,
    server: &str,
    raw_tool: &str,
    default_kind: mcp_router::SubtoolKind,
) -> ScopedDiscoveryItem {
    match item {
        serde_json::Value::String(s) => {
            let id = s.trim().to_string();
            let subdomain = mcp_router::classify_subdomain(domain, server, &id, "", default_kind)
                .to_string();
            let hay = mcp_router::fold_vietnamese_ascii(&format!("{id} {subdomain}"));
            ScopedDiscoveryItem {
                line: id.clone(),
                id,
                subdomain,
                search_haystack: hay,
            }
        }
        serde_json::Value::Object(obj) => {
            let id = obj
                .get("id")
                .or_else(|| obj.get("name"))
                .or_else(|| obj.get("command"))
                .or_else(|| obj.get("tool"))
                .or_else(|| obj.get("function"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| truncate_single_line(&item.to_string(), 80));

            let category = extract_category_string(obj);
            let desc = obj
                .get("label")
                .or_else(|| obj.get("title"))
                .or_else(|| obj.get("description"))
                .or_else(|| obj.get("desc"))
                .or_else(|| obj.get("summary"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");

            let params_val = obj
                .get("params")
                .or_else(|| obj.get("parameters"))
                .or_else(|| obj.get("args"))
                .or_else(|| obj.get("signature"))
                .or_else(|| obj.get("inputSchema"));
            let params_str = match params_val {
                Some(serde_json::Value::String(s)) => s.trim().to_string(),
                Some(serde_json::Value::Null) | None => String::new(),
                Some(other) => other.to_string(),
            };

            let line = if !params_str.is_empty() {
                let single_line: String = params_str.split_whitespace().collect::<Vec<_>>().join(" ");
                format!("{id}: {}", truncate_single_line(&single_line, 120))
            } else if !desc.is_empty() && (raw_tool == "tool_search" || raw_tool.contains("function")) {
                format!("{id} - {}", truncate_single_line(desc, 90))
            } else {
                id.clone()
            };

            let explicit_sub = obj
                .get("subdomain")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|s| mcp_router::normalize_subdomain_filter(domain, s));

            let subdomain = explicit_sub.unwrap_or_else(|| {
                mcp_router::classify_subdomain(domain, server, &id, &category, default_kind)
                    .to_string()
            });

            let hay = mcp_router::fold_vietnamese_ascii(&format!(
                "{id} {category} {desc} {subdomain}"
            ));
            ScopedDiscoveryItem {
                id,
                subdomain,
                line,
                search_haystack: hay,
            }
        }
        other => {
            let text = truncate_single_line(&other.to_string(), 120);
            let subdomain = mcp_router::classify_subdomain(domain, server, &text, "", default_kind)
                .to_string();
            let hay = mcp_router::fold_vietnamese_ascii(&format!("{text} {subdomain}"));
            ScopedDiscoveryItem {
                id: text.clone(),
                subdomain,
                line: text,
                search_haystack: hay,
            }
        }
    }
}

fn extract_category_string(obj: &serde_json::Map<String, serde_json::Value>) -> String {
    for key in ["category", "group", "location", "menu", "namespace"] {
        if let Some(val) = obj.get(key) {
            match val {
                serde_json::Value::String(s) if !s.trim().is_empty() => {
                    return s.trim().to_string();
                }
                serde_json::Value::Array(arr) => {
                    let parts: Vec<&str> = arr
                        .iter()
                        .filter_map(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !parts.is_empty() {
                        return parts.join(" > ");
                    }
                }
                _ => {}
            }
        }
    }
    String::new()
}

fn extract_explicit_filter_terms(args: &serde_json::Value) -> Vec<String> {
    const FILTER_KEYS: &[&str] = &[
        "query", "filter", "category", "name", "pattern", "search", "q", "keyword",
    ];
    let mut out = Vec::new();
    for key in FILTER_KEYS {
        if let Some(s) = args.get(*key).and_then(|v| v.as_str()) {
            let t = s.trim();
            if !t.is_empty() {
                out.push(t.to_string());
            }
        }
    }
    out
}

fn tokenize_discovery_terms(text: &str) -> Vec<String> {
    let folded = mcp_router::fold_vietnamese_ascii(text);
    let mut out = Vec::new();
    for tok in folded.split(|c: char| !c.is_alphanumeric() && c != '.' && c != '_' && c != '-') {
        let t = tok.trim();
        if t.len() >= 2
            && !matches!(
                t,
                "va" | "cho" | "cua" | "voi" | "trong" | "the" | "and" | "for" | "with" | "from"
            )
            && !out.iter().any(|x| x == t)
        {
            out.push(t.to_string());
        }
    }
    out
}

fn truncate_single_line(text: &str, max_chars: usize) -> String {
    let one_line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max_chars {
        return one_line;
    }
    if max_chars <= 3 {
        return one_line.chars().take(max_chars).collect();
    }
    let head: String = one_line.chars().take(max_chars - 3).collect();
    format!("{head}...")
}

fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn bound_plain_text_discovery_output(
    text: &str,
    server: &str,
    raw_tool: &str,
    dom_hint: &str,
    max_lines: usize,
    max_bytes: usize,
) -> String {
    let all_lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let total_lines = all_lines.len().max(1);
    if all_lines.len() <= max_lines && text.len() <= max_bytes {
        return text.to_string();
    }

    let mut kept: Vec<String> = all_lines
        .iter()
        .take(max_lines)
        .map(|l| truncate_single_line(l, 160))
        .collect();

    let build = |lines: &[String]| -> String {
        let shown = lines.len();
        let footer = format!(
            "[Truncated plain-text `{server}__{raw_tool}` output: showing {shown}/{total_lines} lines. Use `search_available_tools` {{\"domain\":\"{dom_hint}\",\"query\":\"...\"}} for targeted commands.]"
        );
        if lines.is_empty() {
            footer
        } else {
            format!("{}\n{footer}", lines.join("\n"))
        }
    };

    let mut out = build(&kept);
    while out.len() > max_bytes && !kept.is_empty() {
        kept.pop();
        out = build(&kept);
    }
    if out.len() > max_bytes {
        out = truncate_utf8_bytes(&out, max_bytes);
    }
    out
}

fn is_stale_ephemeral_tool(tool_name: &str) -> bool {
    let Some((_, raw)) = tool_name.split_once("__") else {
        return false;
    };
    is_raw_command_discovery_tool(raw)
        || raw == "tool_search"
        || raw == "inspect_document"
        || raw == "inspect_slide"
        || raw == "inspect_drawing"
        || raw == "inspect_workbook"
        || raw == "doc_inspect"
        || raw == "get_text"
        || raw == "batch"
        || raw == "execute"
        || raw == "execute_command"
        || raw == "run_command"
        || raw == "tool_call"
}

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

/// Zero-allocation writer that counts ASCII and non-ASCII UTF-8 characters directly
/// from `serde_json::to_writer`, matching `estimate_text_tokens(&val.to_string())` exactly.
struct TokenCountWriter {
    ascii_count: usize,
    non_ascii_count: usize,
}

impl std::io::Write for TokenCountWriter {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        for &b in buf {
            if b < 0x80 {
                self.ascii_count += 1;
            } else if (b & 0xC0) == 0xC0 {
                // UTF-8 leading byte of a multi-byte non-ASCII scalar value.
                self.non_ascii_count += 1;
            }
        }
        Ok(buf.len())
    }

    #[inline]
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Estimates tokens for a `serde_json::Value` without allocating a serialized `String`.
#[inline]
pub fn estimate_json_value_tokens(value: &serde_json::Value) -> usize {
    let mut counter = TokenCountWriter {
        ascii_count: 0,
        non_ascii_count: 0,
    };
    if serde_json::to_writer(&mut counter, value).is_err() {
        return estimate_text_tokens(&value.to_string());
    }
    if counter.ascii_count == 0 && counter.non_ascii_count == 0 {
        return 0;
    }
    let est = (counter.ascii_count as f64 / 4.0) + (counter.non_ascii_count as f64 / 1.5);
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
            + estimate_json_value_tokens(&tc.arguments);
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
                + estimate_json_value_tokens(&t.input_schema)
        })
        .sum()
}

pub fn resolve_token_usage(req: &ChatRequest, resp: &ChatResponse) -> (i64, i64) {
    resolve_token_usage_slices(&req.messages, &req.tools, resp)
}

/// Zero-clone token usage resolver operating directly on borrowed message and tool slices.
pub fn resolve_token_usage_slices(
    messages: &[Message],
    tools: &[ToolSpec],
    resp: &ChatResponse,
) -> (i64, i64) {
    let in_tokens = if resp.usage.prompt_tokens > 0 {
        resp.usage.prompt_tokens as i64
    } else {
        (estimate_messages_tokens(messages) + estimate_tools_tokens(tools)) as i64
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
                    + estimate_json_value_tokens(&tc.arguments)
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

fn summarize_offloaded_structure(text: &str, total_lines: usize) -> String {
    match serde_json::from_str::<serde_json::Value>(text.trim()) {
        Ok(serde_json::Value::Object(map)) => {
            let total_keys = map.len();
            let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
            keys.sort_unstable();
            let shown: Vec<&str> = keys.iter().take(12).copied().collect();
            let more = total_keys.saturating_sub(shown.len());
            if more > 0 {
                format!(
                    "{total_lines} lines, JSON object with {total_keys} keys: [{} (+{more} more)]",
                    shown.join(", ")
                )
            } else {
                format!(
                    "{total_lines} lines, JSON object with {total_keys} keys: [{}]",
                    shown.join(", ")
                )
            }
        }
        Ok(serde_json::Value::Array(arr)) => {
            format!("{total_lines} lines, JSON array of {} items", arr.len())
        }
        Ok(_) => format!("{total_lines} lines, JSON value"),
        Err(_) => format!("{total_lines} lines"),
    }
}

pub fn offload_large_payload_with_token_limit(
    scratch_dir: &Path,
    job_id: &str,
    file_stem: &str,
    text: &str,
    max_bytes: usize,
    max_tokens: usize,
) -> std::io::Result<(String, Option<String>)> {
    let est_tokens = estimate_text_tokens(text);
    if text.len() <= max_bytes && est_tokens <= max_tokens {
        return Ok((text.to_string(), None));
    }

    let dir = scratch_dir.join(job_id);
    fs::create_dir_all(&dir)?;
    let stem = sanitize_file_stem(file_stem);
    let rel_name = format!("{stem}.txt");
    let out_path = dir.join(&rel_name);
    fs::write(&out_path, text)?;

    let total_bytes = text.len();
    let total_lines = text.lines().count().max(1);
    let structure = summarize_offloaded_structure(text, total_lines);
    let (head, tail) = head_and_tail_chars(text, 600, 300);

    let mut preview = format!(
        "[Payload offloaded ({total_bytes} bytes, ~{est_tokens} tokens, {structure}) to `{}` (`{rel_name}`) — call `read_temp_slice` (or `scratch__read_chunk`) with {{\"path\": \"{rel_name}\", \"offset\": 0, \"max_bytes\": 4096}} OR {{\"path\": \"{rel_name}\", \"start_line\": 1, \"max_lines\": 100}} to read more]\n--- HEAD (first 600 chars) ---\n{head}",
        out_path.display()
    );
    if !tail.is_empty() {
        preview.push_str(&format!("\n--- TAIL (last 300 chars) ---\n{tail}"));
    }

    Ok((preview, Some(out_path.to_string_lossy().to_string())))
}

pub fn offload_large_payload(
    scratch_dir: &Path,
    job_id: &str,
    file_stem: &str,
    text: &str,
    max_bytes: usize,
) -> std::io::Result<(String, bool)> {
    let (preview, offloaded_path) = offload_large_payload_with_token_limit(
        scratch_dir,
        job_id,
        file_stem,
        text,
        max_bytes,
        usize::MAX,
    )?;
    Ok((preview, offloaded_path.is_some()))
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
        self.prepare_messages_inner(messages, tools, None, true)
    }

    /// Compacts messages and, if `tools` still dominate `hard_budget` in Stage 3,
    /// invokes `shrink_tools_for_budget` to keep referenced + essential tools only.
    pub fn prepare_messages_with_tools(
        &self,
        messages: &mut Vec<Message>,
        tools: &mut Vec<ToolSpec>,
    ) -> CompactionReport {
        self.prepare_messages_inner(messages, &[], Some(tools), true)
    }

    /// Compacts messages for tool-less LLM calls (Planner, Evaluator, Skill-Improver):
    /// trims oversized messages in-place instead of offloading to `scratch__read_chunk`,
    /// which tool-less agents cannot invoke.
    pub fn prepare_toolless_messages(&self, messages: &mut Vec<Message>) -> CompactionReport {
        self.prepare_messages_inner(messages, &[], None, false)
    }

    fn prepare_messages_inner(
        &self,
        messages: &mut Vec<Message>,
        tools_ref: &[ToolSpec],
        mut tools_mut: Option<&mut Vec<ToolSpec>>,
        allow_scratch_offload: bool,
    ) -> CompactionReport {
        let current_tools_tokens = |tm: &Option<&mut Vec<ToolSpec>>| -> usize {
            match tm {
                Some(t) => estimate_tools_tokens(t.as_slice()),
                None => estimate_tools_tokens(tools_ref),
            }
        };
        let trigger_ratio = effective_compact_trigger_ratio(self.config.compact_trigger_ratio);
        let trigger_budget = (self.config.context_window_tokens as f64 * trigger_ratio) as usize;
        // Hysteresis target: once compaction triggers (e.g. 68%), compact down to <= 51-55%
        // so subsequent turns don't stay pinned at the trigger threshold.
        let target_ratio = (trigger_ratio - 0.17).clamp(0.35, 0.55);
        let target_budget = (self.config.context_window_tokens as f64 * target_ratio) as usize;
        let hard_budget = (self.config.context_window_tokens as f64 * 0.90) as usize;
        let before_tokens =
            estimate_messages_tokens(messages) + current_tools_tokens(&tools_mut);
        let state_summary_block =
            crate::handoff::ExternalizedStateArtifact::load_from_scratch(
                self.scratch_dir,
                self.job_id,
            )
            .filter(|s| !s.is_empty())
            .map(|s| format!("\n{}", s.to_prompt_summary()))
            .unwrap_or_default();

        let mut report = CompactionReport {
            compacted: false,
            stage_reached: 0,
            before_tokens,
            after_tokens: before_tokens,
            ..Default::default()
        };

        let scope_clean = sanitize_file_stem(self.scope_label);
        let stale_pruned = self.prune_stale_ephemeral_tool_outputs(
            messages,
            &scope_clean,
            allow_scratch_offload,
        );
        let after_stale = estimate_messages_tokens(messages) + current_tools_tokens(&tools_mut);
        if stale_pruned > 0 {
            report.pruned_tool_messages += stale_pruned;
            let saved = before_tokens.saturating_sub(after_stale);
            let meaningful_savings =
                saved >= 500 || (before_tokens > 0 && saved.saturating_mul(100) / before_tokens >= 10);
            if meaningful_savings {
                report.compacted = true;
                report.stage_reached = report.stage_reached.max(1);
            }
        }

        if after_stale <= trigger_budget {
            report.after_tokens = after_stale;
            return report;
        }

        let keep_recent = self.config.compact_keep_recent_messages;

        // Stage 1: prune old Tool messages and stale User images outside trailing keep_recent
        let protect_from = messages.len().saturating_sub(keep_recent);
        for (idx, msg) in messages.iter_mut().take(protect_from).enumerate() {
            if msg.role == MessageRole::User {
                if !msg.images.is_empty() {
                    let count = msg.images.len();
                    msg.images.clear();
                    let note = format!("[{count} attached image(s) cleared during context compaction]");
                    if !msg.content.contains("attached image(s) cleared during context compaction") {
                        if msg.content.is_empty() {
                            msg.content = note;
                        } else {
                            msg.content.push('\n');
                            msg.content.push_str(&note);
                        }
                    }
                    report.compacted = true;
                    report.stage_reached = report.stage_reached.max(1);
                }
                continue;
            }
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

        let after_stage1 = estimate_messages_tokens(messages) + current_tools_tokens(&tools_mut);
        if after_stage1 <= target_budget {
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

        let mut keep_tiers = vec![keep_recent];
        let half_keep = (keep_recent / 2).max(2);
        if half_keep < keep_recent {
            keep_tiers.push(half_keep);
        }
        if !keep_tiers.contains(&2) && 2 < keep_recent {
            keep_tiers.push(2);
        }

        for tier_keep in keep_tiers {
            let current_tokens =
                estimate_messages_tokens(messages) + current_tools_tokens(&tools_mut);
            if current_tokens <= target_budget {
                break;
            }

            let mut tail_start = messages.len().saturating_sub(tier_keep).max(keep_head);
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
                && (messages[keep_head]
                    .content
                    .trim_start()
                    .starts_with("<compacted_context>")
                    || messages[keep_head]
                        .content
                        .trim_start()
                        .starts_with("<context_handoff>"));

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
                         {digest_lines}{state_summary_block}\n\
                         </compacted_context>"
                    )
                } else {
                    format!(
                        "<compacted_context>\n\
                         Compacted {archived_count} earlier message(s):\n\
                         {digest_lines}{state_summary_block}\n\
                         </compacted_context>"
                    )
                };
                let digest_msg = Message::user(digest_body);

                messages.splice(keep_head..tail_start, std::iter::once(digest_msg));
                report.archived_messages += archived_count;
                report.compacted = true;
                report.stage_reached = report.stage_reached.max(2);
            }
        }

        let after_stage2 = estimate_messages_tokens(messages) + current_tools_tokens(&tools_mut);
        if after_stage2 <= hard_budget {
            let sys_limit = hard_budget / 2;
            if after_stage2 > trigger_budget
                && let Some(sys) = messages.iter_mut().find(|m| m.role == MessageRole::System)
                && estimate_message_tokens(sys) > sys_limit
                && trim_system_prompt_sections(sys, sys_limit, &[1200, 400, 120, 0], None)
            {
                report.trimmed_system_prompt = true;
                report.compacted = true;
                report.stage_reached = report.stage_reached.max(3);
                report.after_tokens =
                    estimate_messages_tokens(messages) + current_tools_tokens(&tools_mut);
                return report;
            }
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
                let trimmed_msg = messages[idx].content.trim_start();
                if trimmed_msg.starts_with("<context_handoff>") {
                    continue;
                }
                if trimmed_msg.starts_with("<compacted_context>") {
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
                current_tokens =
                    estimate_messages_tokens(messages) + current_tools_tokens(&tools_mut);
            }
        }

        let sys_limit = hard_budget / 2;
        if let Some(sys) = messages.iter_mut().find(|m| m.role == MessageRole::System)
            && estimate_message_tokens(sys) > sys_limit
            && trim_system_prompt_sections(sys, sys_limit, &[1200, 400, 120, 0], None)
        {
            report.trimmed_system_prompt = true;
            report.compacted = true;
            report.stage_reached = report.stage_reached.max(3);
        }

        current_tokens = estimate_messages_tokens(messages) + current_tools_tokens(&tools_mut);
        if current_tokens > hard_budget
            && let Some(ref mut tools) = tools_mut
        {
            let tool_tokens = estimate_tools_tokens(tools.as_slice());
            if tools.len() > 8 && tool_tokens > hard_budget / 3 {
                let target_cap = (tools.len() / 2).clamp(8, 16);
                let prev_len = tools.len();
                shrink_tools_for_budget(messages, tools, target_cap);
                if tools.len() < prev_len {
                    report.compacted = true;
                    report.stage_reached = report.stage_reached.max(3);
                }
            }
        }

        report.after_tokens = estimate_messages_tokens(messages) + current_tools_tokens(&tools_mut);
        report
    }

    /// Proactively micro-compacts superseded verbose JSON edit envelopes (e.g. `batch`,
    /// `type_text`, `select_text` caret/selection payloads) and prunes old ephemeral tool payloads
    /// (`list_commands`, `inspect_document`, `batch`, etc.) outside the trailing window so context
    /// does not grow quadratically even before `trigger_budget` is reached.
    fn prune_stale_ephemeral_tool_outputs(
        &self,
        messages: &mut [Message],
        scope_clean: &str,
        allow_scratch_offload: bool,
    ) -> usize {
        let micro_keep = self
            .config
            .compact_keep_recent_messages
            .min(MICRO_COMPACT_KEEP_RECENT);
        let micro_protect_from = messages.len().saturating_sub(micro_keep);
        let mut pruned = 0usize;

        for msg in messages.iter_mut().take(micro_protect_from) {
            if msg.role != MessageRole::Tool {
                continue;
            }
            let Some(tool_name) = msg.tool_name.as_deref() else {
                continue;
            };
            if let Some(compacted) = micro_compact_tool_envelope(tool_name, &msg.content) {
                msg.content = compacted;
                pruned += 1;
            }
        }

        let keep = self
            .config
            .compact_keep_recent_messages
            .min(STALE_EPHEMERAL_KEEP_RECENT);
        let protect_from = messages.len().saturating_sub(keep);

        for (idx, msg) in messages.iter_mut().take(protect_from).enumerate() {
            if msg.role != MessageRole::Tool {
                continue;
            }
            let Some(tool_name) = msg.tool_name.as_deref() else {
                continue;
            };
            if !is_stale_ephemeral_tool(tool_name) {
                continue;
            }

            let mut changed = false;
            if !msg.images.is_empty() {
                msg.images.clear();
                changed = true;
            }

            if !msg.content.starts_with("[Pruned")
                && msg.content.len() > STALE_EPHEMERAL_PRUNE_BYTES
            {
                let original_len = msg.content.len();
                if msg.content.starts_with("[Payload offloaded") {
                    let first_line = msg.content.lines().next().unwrap_or("");
                    let hint = first_line
                        .split(" — ")
                        .next()
                        .unwrap_or(first_line)
                        .chars()
                        .take(160)
                        .collect::<String>();
                    msg.content = format!(
                        "[Pruned stale {tool_name} preview: {hint} — use `scratch__read_chunk` if needed.]"
                    );
                } else if allow_scratch_offload && original_len > STAGE1_TOOL_PRUNE_BYTES {
                    let short_head: String = msg.content.chars().take(160).collect();
                    let uuid8 = &Uuid::new_v4().to_string()[..8];
                    msg.content = match write_scratch_text(
                        self.scratch_dir,
                        self.job_id,
                        &format!("pruned_{scope_clean}_{idx}_{uuid8}.txt"),
                        &msg.content,
                    ) {
                        Ok(rel_name) => format!(
                            "[Pruned tool result ({original_len} bytes) archived to `{rel_name}` — call `scratch__read_chunk` with {{\"path\": \"{rel_name}\", \"offset\": 0, \"max_bytes\": 4096}} or {{\"path\": \"{rel_name}\", \"start_line\": 1, \"max_lines\": 100}}. Preview: {short_head}...]"
                        ),
                        Err(_) => format!(
                            "[Pruned stale {tool_name} result ({original_len} bytes). Preview: {short_head}...]"
                        ),
                    };
                } else {
                    let one_line: String = msg
                        .content
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(160)
                        .collect();
                    msg.content = format!(
                        "[Pruned stale {tool_name} result ({original_len} bytes). Preview: {one_line}...]"
                    );
                }
                changed = true;
            }

            if changed {
                pruned += 1;
            }
        }

        pruned
    }

    /// Reactive emergency compaction triggered when the LLM provider rejects a request
    /// with a context-length / prompt-too-long error (e.g. model window smaller than configured).
    pub fn emergency_compact(
        &self,
        messages: &mut Vec<Message>,
        tools: &mut Vec<ToolSpec>,
        allow_scratch_offload: bool,
        attempt: u8,
    ) -> CompactionReport {
        let before_tokens = estimate_messages_tokens(messages) + estimate_tools_tokens(tools);
        let target = if attempt <= 1 {
            (before_tokens * 55 / 100).max(2_048)
        } else {
            (before_tokens * 35 / 100).max(1_024)
        };

        let mut report = CompactionReport {
            compacted: true,
            stage_reached: 4,
            before_tokens,
            after_tokens: before_tokens,
            ..Default::default()
        };

        let scope_clean = sanitize_file_stem(self.scope_label);
        let keep_recent = if attempt <= 1 { 2 } else { 1 };
        let tool_prune_bytes = if attempt <= 1 {
            STAGE1_TOOL_PRUNE_BYTES
        } else {
            400
        };

        // 1. Clear images and prune old Tool messages outside trailing keep_recent.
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
            if msg.content.len() > tool_prune_bytes
                && !msg.content.starts_with("[Pruned tool result")
            {
                let original_len = msg.content.len();
                let short_head: String = msg.content.chars().take(120).collect();
                let uuid8 = &Uuid::new_v4().to_string()[..8];
                let pointer = if allow_scratch_offload {
                    match write_scratch_text(
                        self.scratch_dir,
                        self.job_id,
                        &format!("emergency_pruned_{scope_clean}_{idx}_{uuid8}.txt"),
                        &msg.content,
                    ) {
                        Ok(rel_name) => format!(
                            "[Pruned tool result ({original_len} bytes) archived to `{rel_name}` — call `scratch__read_chunk` with {{\"path\": \"{rel_name}\", \"offset\": 0, \"max_bytes\": 4096}}. Preview: {short_head}...]"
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
            }
        }

        // 2. Archive/compact middle messages while keeping Assistant(tool_calls)+Tool pairs intact.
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
            && (messages[keep_head]
                .content
                .trim_start()
                .starts_with("<compacted_context>")
                || messages[keep_head]
                    .content
                    .trim_start()
                    .starts_with("<context_handoff>"));

        let state_summary_block =
            crate::handoff::ExternalizedStateArtifact::load_from_scratch(
                self.scratch_dir,
                self.job_id,
            )
            .filter(|s| !s.is_empty())
            .map(|s| format!("\n{}", s.to_prompt_summary()))
            .unwrap_or_default();

        if middle_len > 0 && !single_existing_digest {
            let evicted = &messages[keep_head..tail_start];
            let archived_count = evicted.len();
            let digest_lines = summarize_evicted_messages(evicted, 450);
            let digest_body = if allow_scratch_offload {
                let archive_text = format_archived_messages(evicted);
                let archive_bytes = archive_text.len();
                let uuid8 = &Uuid::new_v4().to_string()[..8];
                let archive_rel = format!("emergency_compacted_{scope_clean}_{uuid8}.txt");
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
                     Use `scratch__read_chunk` if needed.\n\
                     {digest_lines}{state_summary_block}\n\
                     </compacted_context>"
                )
            } else {
                format!(
                    "<compacted_context>\n\
                     Compacted {archived_count} earlier message(s):\n\
                     {digest_lines}{state_summary_block}\n\
                     </compacted_context>"
                )
            };
            messages.splice(keep_head..tail_start, std::iter::once(Message::user(digest_body)));
            report.archived_messages = archived_count;
        }

        // 3. Aggressively trim system prompt XML sections (active_skills/playbooks/instructions first).
        let sys_limit = (target / 2).max(512);
        let caps: &[usize] = if attempt <= 1 { &[600, 200, 0] } else { &[0] };
        const EMERGENCY_TAGS: &[&str] = &[
            "active_skills",
            "app_playbooks",
            "cached_mcp_capabilities",
            "server_instructions",
            "knowledge",
            "active_tools",
            "user_rules",
        ];
        if let Some(sys) = messages.iter_mut().find(|m| m.role == MessageRole::System)
            && estimate_message_tokens(sys) > sys_limit
        {
            if trim_system_prompt_sections(sys, sys_limit, caps, Some(EMERGENCY_TAGS)) {
                report.trimmed_system_prompt = true;
            }
            if estimate_message_tokens(sys) > sys_limit {
                sys.content = truncate_for_prompt(&sys.content, sys_limit.saturating_mul(3));
                report.trimmed_system_prompt = true;
            }
        }

        // 4. Trim oversized non-system messages if still above target.
        let mut current_tokens = estimate_messages_tokens(messages) + estimate_tools_tokens(tools);
        if current_tokens > target {
            const EMERGENCY_MSG_TRIM_BYTES: usize = 800;
            for idx in 0..messages.len() {
                if current_tokens <= target {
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
                if messages[idx].content.len() > EMERGENCY_MSG_TRIM_BYTES {
                    if messages[idx]
                        .content
                        .trim_start()
                        .starts_with("<compacted_context>")
                    {
                        if trim_compacted_digest_in_place(&mut messages[idx].content, 240) {
                            modified = true;
                        }
                    } else if allow_scratch_offload {
                        let uuid8 = &Uuid::new_v4().to_string()[..8];
                        let stem = format!("emergency_trimmed_{scope_clean}_{idx}_{uuid8}");
                        match offload_large_payload(
                            self.scratch_dir,
                            self.job_id,
                            &stem,
                            &messages[idx].content,
                            EMERGENCY_MSG_TRIM_BYTES,
                        ) {
                            Ok((trimmed, true)) => {
                                messages[idx].content = trimmed;
                                modified = true;
                            }
                            Ok((_, false)) => {}
                            Err(_) => {
                                let (head, tail) =
                                    head_and_tail_chars(&messages[idx].content, 300, 150);
                                messages[idx].content = format!(
                                    "[Message trimmed for emergency context budget]\n{head}\n...\n{tail}"
                                );
                                modified = true;
                            }
                        }
                    } else {
                        let (head, tail) = head_and_tail_chars(&messages[idx].content, 300, 150);
                        messages[idx].content = format!(
                            "[Message trimmed for emergency context budget]\n{head}\n...\n{tail}"
                        );
                        modified = true;
                    }
                }
                if modified {
                    report.trimmed_messages += 1;
                    current_tokens =
                        estimate_messages_tokens(messages) + estimate_tools_tokens(tools);
                }
            }
        }

        // 5. Shrink tool schema list if still over target, keeping referenced + essential tools.
        let tool_cap = if attempt <= 1 { 16 } else { 8 };
        if current_tokens > target && tools.len() > tool_cap {
            shrink_tools_for_budget(messages, tools, tool_cap);
        }

        report.after_tokens = estimate_messages_tokens(messages) + estimate_tools_tokens(tools);
        report
    }
}

fn trim_system_prompt_sections(
    sys: &mut Message,
    sys_limit: usize,
    caps: &[usize],
    tags_override: Option<&[&str]>,
) -> bool {
    const DEFAULT_TAGS: &[&str] = &[
        "knowledge",
        "active_skills",
        "app_playbooks",
        "cached_mcp_capabilities",
        "server_instructions",
        "active_tools",
        "user_rules",
    ];
    let tags = tags_override.unwrap_or(DEFAULT_TAGS);
    let mut sys_trimmed = false;
    for &cap in caps {
        if estimate_message_tokens(sys) <= sys_limit {
            break;
        }
        for tag in tags {
            if estimate_message_tokens(sys) <= sys_limit {
                break;
            }
            if trim_xml_section_tail(&mut sys.content, tag, cap) {
                sys_trimmed = true;
            }
        }
    }
    sys_trimmed
}

fn shrink_tools_for_budget(messages: &[Message], tools: &mut Vec<ToolSpec>, max_tools: usize) {
    if tools.len() <= max_tools {
        return;
    }
    let mut referenced = std::collections::HashSet::new();
    for m in messages {
        if let Some(ref name) = m.tool_name {
            referenced.insert(name.as_str());
        }
        for tc in &m.tool_calls {
            referenced.insert(tc.name.as_str());
        }
    }
    let mut ranked: Vec<(bool, usize, usize, ToolSpec)> = tools
        .drain(..)
        .enumerate()
        .map(|(idx, t)| {
            let is_ref = referenced.contains(t.name.as_str());
            let (srv, raw) = t
                .name
                .split_once("__")
                .unwrap_or(("_other", t.name.as_str()));
            let rank = crate::toolset::essential_rank(srv, raw);
            (!is_ref, rank, idx, t)
        })
        .collect();
    ranked.sort_by_key(|(not_ref, rank, idx, _)| (*not_ref, *rank, *idx));
    ranked.truncate(max_tools);
    *tools = ranked.into_iter().map(|(_, _, _, t)| t).collect();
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

fn micro_compact_tool_envelope(tool_name: &str, raw_text: &str) -> Option<String> {
    if raw_text.len() < 180 {
        return None;
    }
    let (_, raw_tool) = tool_name.split_once("__")?;
    let is_edit_or_batch = matches!(
        raw_tool,
        "type_text"
            | "select_text"
            | "insert_table"
            | "batch"
            | "execute"
            | "execute_command"
            | "run_command"
            | "write_range"
            | "set_cell"
            | "add_text_box"
            | "add_shape"
            | "tool_call"
            | "command_run"
            | "craft_call_tool"
    );
    if !is_edit_or_batch {
        return None;
    }

    let mut val: serde_json::Value = serde_json::from_str(raw_text.trim()).ok()?;
    let obj = val.as_object_mut()?;
    let mut stripped_any = false;

    for noisy in [
        "caret",
        "cursor",
        "selection",
        "sel",
        "viewport",
        "scroll",
        "rect",
        "bounds",
        "styles",
        "runs",
        "availableStyles",
        "fonts",
    ] {
        if obj.remove(noisy).is_some() {
            stripped_any = true;
        }
    }

    if let Some(serde_json::Value::Array(results)) = obj.get("results")
        && results.len() > 2
    {
        let total = results.len();
        let errors: Vec<serde_json::Value> = results
            .iter()
            .filter(|r| {
                r.get("ok").and_then(|v| v.as_bool()) == Some(false)
                    || r.get("error").is_some_and(|e| !e.is_null())
            })
            .cloned()
            .collect();
        if errors.is_empty() {
            obj.insert(
                "results".to_string(),
                serde_json::json!({ "count": total, "allOk": true }),
            );
            stripped_any = true;
        } else {
            obj.insert(
                "results".to_string(),
                serde_json::json!({ "count": total, "errors": errors }),
            );
            stripped_any = true;
        }
    }

    if !stripped_any {
        return None;
    }
    let compact = serde_json::to_string(&val).ok()?;
    if compact.len() + 40 <= raw_text.len() {
        Some(compact)
    } else {
        None
    }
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

    #[test]
    fn proactive_system_trim_between_trigger_and_hard_budget_and_emergency_compact() {
        let tmp = TempDir::new().unwrap();
        // window=2000, trigger=1440, hard=1800, sys_limit=900
        let cfg = test_config(2000, 0.72, 4);
        let mgr = ContextManager::new(&cfg, tmp.path(), "j_emerg", "job");

        // Total tokens ~1590 (between trigger 1440 and hard 1800), with system > 900 tokens.
        let sys_text = format!(
            "Core prompt.\n<active_skills>\n{}\n</active_skills>",
            "Skill instruction line for testing.\n".repeat(175)
        );
        let mut msgs = vec![Message::system(sys_text), Message::user("Write a short poem")];
        let before = estimate_messages_tokens(&msgs);
        assert!(before > 1440 && before < 1800, "unexpected before={before}");

        let rep = mgr.prepare_messages(&mut msgs, &[]);
        assert!(rep.compacted);
        assert!(rep.trimmed_system_prompt);
        assert!(rep.after_tokens < before);

        // Now test emergency_compact on a large prompt + 40 tools
        let big_sys = format!(
            "Core prompt.\n<active_skills>\n{}\n</active_skills>\n<app_playbooks>\n{}\n</app_playbooks>\n<active_tools>\n{}\n</active_tools>",
            "Skill line.\n".repeat(600),
            "Playbook line.\n".repeat(400),
            "- `word__t`: param\n".repeat(400),
        );
        let mut big_msgs = vec![
            Message::system(big_sys),
            Message::user("Original request"),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c1".into()),
                    name: "word__new_document".into(),
                    arguments: json!({}),
                }],
            ),
            Message::tool_result("word__new_document", Some("c1".into()), "X".repeat(4000)),
            Message::user("Continue"),
        ];
        let mut tools: Vec<ToolSpec> = (0..40)
            .map(|i| ToolSpec {
                name: if i == 0 {
                    "word__new_document".into()
                } else {
                    format!("word__extra_{i}")
                },
                description: "Verbose tool description ".repeat(10),
                input_schema: json!({"type":"object","properties":{"a":{"type":"string"}}}),
            })
            .collect();

        let r1 = mgr.emergency_compact(&mut big_msgs, &mut tools, true, 1);
        assert!(r1.compacted);
        assert_eq!(r1.stage_reached, 4);
        assert!(r1.after_tokens < r1.before_tokens);
        assert!(tools.len() <= 16);
        assert!(tools.iter().any(|t| t.name == "word__new_document"));

        let r2 = mgr.emergency_compact(&mut big_msgs, &mut tools, true, 2);
        assert!(r2.after_tokens <= r1.after_tokens);
        assert!(tools.len() <= 8);
    }

    #[test]
    fn compact_list_commands_strips_metadata_and_fits_inline() {
        let verbose_array = json!([
            {
                "id": "format.bold",
                "label": "Bold",
                "location": "Home › Font",
                "mutates": true,
                "params": "{\"value\"?: bool}",
                "shortcut": "Mod+B"
            },
            {
                "id": "para.alignCenter",
                "label": "Align Center",
                "location": "Home › Paragraph",
                "mutates": true,
                "params": "{}",
                "shortcut": "Mod+E"
            }
        ])
        .to_string();
        let pretty = serde_json::to_string_pretty(
            &serde_json::from_str::<serde_json::Value>(&verbose_array).unwrap(),
        )
        .unwrap();

        let compact = compact_list_commands_output("word__list_commands", &pretty).unwrap();
        assert!(compact.contains("2 commands:"));
        assert!(compact.contains("format.bold: {\"value\"?: bool}"));
        assert!(compact.contains("para.alignCenter: {}"));
        assert!(!compact.contains("Home › Font"));
        assert!(!compact.contains("Mod+B"));
        assert!(!compact.contains("\"mutates\""));
        assert!(compact.len() < pretty.len() / 2);

        // Object wrapper format {"commands": [...]} also supported
        let wrapped = json!({ "commands": ["para.style", "format.bold"] }).to_string();
        let compact_wrapped = compact_list_commands_output("grid__list_commands", &wrapped).unwrap();
        assert!(compact_wrapped.contains("2 commands:"));
        assert!(compact_wrapped.contains("para.style"));

        // *_command_list variants (photo__command_list, film__command_list, pdf__command_list)
        let photo_compact = compact_list_commands_output("photo__command_list", &pretty).unwrap();
        assert!(photo_compact.contains("2 commands:"));
        assert!(photo_compact.contains("format.bold: {\"value\"?: bool}"));
        assert!(!photo_compact.contains("Home › Font"));

        let film_compact = compact_list_commands_output("film__command_list", &pretty).unwrap();
        assert!(film_compact.contains("2 commands:"));

        let pdf_wrapped = json!({
            "commands": [
                {"id": "file.open", "label": "Open…", "menu": "File", "enabled": true, "params": {"type": "object", "required": ["path"]}, "shortcut": "Ctrl+O"}
            ]
        })
        .to_string();
        let pdf_compact = compact_list_commands_output("pdf__command_list", &pdf_wrapped).unwrap();
        assert!(pdf_compact.contains("1 commands:"));
        assert!(pdf_compact.contains("file.open:"));
        assert!(!pdf_compact.contains("Ctrl+O"));

        // Non-list_commands tool is left untouched
        assert!(compact_list_commands_output("word__inspect_document", &pretty).is_none());
    }

    #[test]
    fn compact_list_commands_scoped_bounds_large_json_functions_tool_search_bridge_and_plain_text() {
        // 1. Small <= 24 command response passes through compactly without truncation footer
        let small_json = json!({
            "commands": [
                { "id": "format.bold", "params": "{}" },
                { "id": "format.italic", "params": "{}" }
            ]
        })
        .to_string();
        let small = compact_list_commands_scoped(
            "word__list_commands",
            &json!({}),
            &small_json,
            "make text bold",
            None,
        )
        .unwrap();
        assert!(small.starts_with("2 commands:"));
        assert!(small.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES);

        // 2. Large unfiltered photo__command_list (160 items) -> <= 24 commands, <= 2400 bytes, subdomain summary + hint
        let large_photo: Vec<serde_json::Value> = (0..160)
            .map(|i| {
                let (cat, id) = if i % 4 == 0 {
                    ("Filter > Blur", format!("filter.blur_{i}"))
                } else if i % 4 == 1 {
                    ("Layers > Masks", format!("layer.mask_{i}"))
                } else if i % 4 == 2 {
                    ("Adjustments > Color", format!("color.adjust_{i}"))
                } else {
                    ("File > Export", format!("file.export_{i}"))
                };
                json!({
                    "id": id,
                    "label": format!("Photo Command {i}"),
                    "category": cat,
                    "params": "{\"radius\": number, \"strength\": number}"
                })
            })
            .collect();
        let large_photo_json = serde_json::to_string_pretty(&large_photo).unwrap();
        let subtools = mcp_router::bundled_craft_subtools_for_servers(&["photo"]).unwrap();
        let scoped_unfiltered = compact_list_commands_scoped(
            "photo__command_list",
            &json!({}),
            &large_photo_json,
            "làm mờ nền ảnh",
            Some(&subtools),
        )
        .unwrap();
        assert!(
            scoped_unfiltered.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES,
            "unfiltered scoped output exceeded 2400 bytes: {}",
            scoped_unfiltered.len()
        );
        let item_lines: Vec<&str> = scoped_unfiltered
            .lines()
            .skip(1)
            .take_while(|l| !l.starts_with("Showing "))
            .collect();
        assert!(
            !item_lines.is_empty() && item_lines.len() <= SCOPED_LIST_COMMANDS_DEFAULT_CAP,
            "expected 1..=24 item lines, got {}",
            item_lines.len()
        );
        assert!(scoped_unfiltered.contains("Sub-domains:"));
        assert!(scoped_unfiltered.contains("search_available_tools"));
        assert!(scoped_unfiltered.contains("filter.blur"));

        // 3. Explicit query/category allows up to 32 items while still strictly <= 2400 bytes
        let scoped_filtered = compact_list_commands_scoped(
            "photo__command_list",
            &json!({ "query": "mask", "category": "Layers" }),
            &large_photo_json,
            "edit photo",
            Some(&subtools),
        )
        .unwrap();
        assert!(scoped_filtered.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES);
        let filtered_lines: Vec<&str> = scoped_filtered
            .lines()
            .skip(1)
            .take_while(|l| !l.starts_with("Showing "))
            .collect();
        assert!(
            !filtered_lines.is_empty() && filtered_lines.len() <= SCOPED_LIST_COMMANDS_FILTERED_CAP
        );
        assert!(scoped_filtered.contains("layer.mask_"));

        // 4. grid__list_functions ("functions" array) & craft__craft_call_tool wrapper
        let grid_fns = json!({
            "functions": (0..80)
                .map(|i| json!({
                    "name": if i == 55 { "VLOOKUP" } else { "FN_ITEM" },
                    "category": if i == 55 { "Lookup & Reference" } else { "Math & Trig" },
                    "signature": "(value, table, col_index)",
                    "description": format!("Spreadsheet function {i}")
                }))
                .collect::<Vec<_>>()
        })
        .to_string();
        let grid_compacted = compact_list_commands_scoped(
            "craft__craft_call_tool",
            &json!({ "app": "grid", "tool": "list_functions", "args": { "query": "VLOOKUP" } }),
            &grid_fns,
            "lookup price table",
            None,
        )
        .unwrap();
        assert!(grid_compacted.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES);
        assert!(grid_compacted.contains("VLOOKUP"));
        assert!(grid_compacted.contains("Sub-domains:"));

        // 5. pdf__tool_search ("tools" array)
        let pdf_tools = json!({
            "tools": (0..60)
                .map(|i| json!({
                    "name": if i == 42 { "annot.redact" } else { "page.op" },
                    "category": "Security",
                    "description": format!("PDF compact tool {i}")
                }))
                .collect::<Vec<_>>()
        })
        .to_string();
        let pdf_compacted = compact_list_commands_scoped(
            "pdf__tool_search",
            &json!({ "query": "redact" }),
            &pdf_tools,
            "redact confidential pdf",
            None,
        )
        .unwrap();
        assert!(pdf_compacted.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES);
        assert!(pdf_compacted.contains("annot.redact"));

        // 6. Non-JSON plain-text fallback is bounded <= 24 lines and <= 2400 bytes
        let plain_text = (0..120)
            .map(|i| format!("cmd_{i} - some plain text command description"))
            .collect::<Vec<_>>()
            .join("\n");
        let plain_bounded = compact_list_commands_scoped(
            "cad__list_commands",
            &json!({}),
            &plain_text,
            "draw wall",
            None,
        )
        .unwrap();
        assert!(plain_bounded.len() <= SCOPED_LIST_COMMANDS_MAX_BYTES);
        assert!(plain_bounded.lines().count() <= SCOPED_LIST_COMMANDS_DEFAULT_CAP + 2);
        assert!(plain_bounded.contains("search_available_tools"));
    }

    #[test]
    fn stale_ephemeral_outputs_are_pruned_before_trigger_budget() {
        let tmp = TempDir::new().unwrap();
        // Large window so trigger_budget is NOT exceeded, yet stale ephemeral payloads still prune.
        let cfg = test_config(32_768, 0.72, 8);
        let mgr = ContextManager::new(&cfg, tmp.path(), "j_stale", "job");

        let mut messages = vec![
            Message::system("System prompt"),
            Message::user("Create a formatted poem"),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c1".into()),
                    name: "word__list_commands".into(),
                    arguments: json!({"query": "font"}),
                }],
            ),
            Message::tool_result("word__list_commands", Some("c1".into()), "cmd_line\n".repeat(100)),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c2".into()),
                    name: "word__inspect_document".into(),
                    arguments: json!({}),
                }],
            ),
            Message::tool_result(
                "word__inspect_document",
                Some("c2".into()),
                "{\"blocks\":[]}\n".repeat(100),
            ),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c3".into()),
                    name: "word__batch".into(),
                    arguments: json!({}),
                }],
            ),
            Message::tool_result("word__batch", Some("c3".into()), "{\"ok\":true}\n".repeat(80)),
            // Recent 4 messages (protected from stale pruning):
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c4".into()),
                    name: "word__inspect_document".into(),
                    arguments: json!({}),
                }],
            ),
            Message::tool_result("word__inspect_document", Some("c4".into()), "recent_inspect_payload".repeat(30)),
            Message::assistant("Saving now", vec![]),
            Message::user("Check"),
        ];

        let report = mgr.prepare_messages(&mut messages, &[]);
        assert!(report.compacted);
        assert_eq!(report.pruned_tool_messages, 3);
        assert!(report.after_tokens < report.before_tokens);
        assert!(messages[3].content.starts_with("[Pruned"));
        assert!(messages[5].content.starts_with("[Pruned"));
        assert!(messages[7].content.starts_with("[Pruned"));
        // Recent inspect_document inside trailing 4 messages remains intact
        assert!(messages[9].content.starts_with("recent_inspect_payload"));
    }

    #[test]
    fn micro_compaction_strips_superseded_caret_selection_envelopes() {
        let tmp = TempDir::new().unwrap();
        let cfg = test_config(32_768, 0.72, 8);
        let mgr = ContextManager::new(&cfg, tmp.path(), "j_micro", "job");

        let verbose_type = json!({
            "ok": true,
            "doc": 2,
            "caret": { "block": 4, "offset": 29, "x": 120.5, "y": 340.2 },
            "selection": { "anchor": { "block": 4, "off": 29 }, "focus": { "block": 4, "off": 29 } },
            "viewport": { "scrollY": 0, "width": 800, "height": 600 },
            "styles": ["Normal", "Heading 1", "Title", "Subtitle"]
        })
        .to_string();
        let verbose_batch = json!({
            "ok": true,
            "doc": 2,
            "results": [
                { "ok": true, "command": "format.font", "detail": "applied" },
                { "ok": true, "command": "format.size", "detail": "applied" },
                { "ok": true, "command": "para.alignCenter", "detail": "applied" },
                { "ok": true, "command": "text.newParagraph", "detail": "applied" }
            ],
            "caret": { "block": 5, "offset": 0 }
        })
        .to_string();

        let mut messages = vec![
            Message::system("System"),
            Message::user("Write poem"),
            Message::tool_result("word__type_text", Some("t1".into()), verbose_type.clone()),
            Message::tool_result("word__batch", Some("t2".into()), verbose_batch.clone()),
            // Trailing 2 messages remain untouched
            Message::assistant("Saving", vec![]),
            Message::tool_result("word__type_text", Some("t3".into()), verbose_type.clone()),
        ];

        let report = mgr.prepare_messages(&mut messages, &[]);
        assert!(report.compacted);
        assert!(messages[2].content.len() < verbose_type.len() / 2);
        assert!(messages[2].content.contains("\"doc\":2"));
        assert!(!messages[2].content.contains("viewport"));
        assert!(!messages[2].content.contains("caret"));
        assert!(messages[3].content.contains("\"allOk\":true"));
        assert!(messages[3].content.len() < verbose_batch.len() / 2);
        // Most recent trailing message untouched
        assert_eq!(messages[5].content, verbose_type);
    }

    #[test]
    fn offload_large_payload_with_token_limit_spills_on_tokens_and_summarizes_json() {
        let tmp = TempDir::new().unwrap();

        let (inline_text, inline_path) = offload_large_payload_with_token_limit(
            tmp.path(),
            "j_tok",
            "step_1",
            "small ok",
            1000,
            100,
        )
        .unwrap();
        assert_eq!(inline_text, "small ok");
        assert!(inline_path.is_none());

        // Non-ASCII Vietnamese text is dense in tokens relative to byte count:
        // keep under max_bytes=4096 while exceeding max_tokens=20.
        let dense_vn = "Xin chào Việt Nam hôm nay trời đẹp. ".repeat(10);
        assert!(dense_vn.len() < 4096);
        assert!(estimate_text_tokens(&dense_vn) > 20);
        let (vn_summary, vn_path) = offload_large_payload_with_token_limit(
            tmp.path(),
            "j_tok",
            "step_2",
            &dense_vn,
            4096,
            20,
        )
        .unwrap();
        let saved_vn_path = vn_path.expect("expected token limit offload");
        assert!(Path::new(&saved_vn_path).exists());
        assert!(vn_summary.contains("read_temp_slice"));
        assert!(vn_summary.contains("scratch__read_chunk"));
        assert!(vn_summary.contains("lines"));

        // JSON object summary includes top-level keys
        let json_obj = serde_json::json!({
            "alpha": "x".repeat(400),
            "beta": 42,
            "gamma": [1, 2, 3]
        })
        .to_string();
        let (obj_summary, obj_path) = offload_large_payload_with_token_limit(
            tmp.path(),
            "j_tok",
            "step_3",
            &json_obj,
            100,
            50,
        )
        .unwrap();
        assert!(obj_path.is_some());
        assert!(obj_summary.contains("JSON object with 3 keys: [alpha, beta, gamma]"));

        // JSON array summary includes item count
        let json_arr = serde_json::json!(vec!["item"; 40]).to_string();
        let (arr_summary, arr_path) = offload_large_payload_with_token_limit(
            tmp.path(),
            "j_tok",
            "step_4",
            &json_arr,
            100,
            50,
        )
        .unwrap();
        assert!(arr_path.is_some());
        assert!(arr_summary.contains("JSON array of 40 items"));
    }

    #[test]
    fn stage2_adaptively_shrinks_keep_recent_when_messages_still_exceed_trigger_budget() {
        let tmp = TempDir::new().unwrap();
        // trigger_budget ~= 1200 * 0.72 = 864 tokens, keep_recent = 8
        let cfg = test_config(1200, 0.72, 8);
        let mgr = ContextManager::new(&cfg, tmp.path(), "j_adapt", "job");

        let mut messages = vec![
            Message::system("System"),
            Message::user("Solve task"),
        ];
        // 6 oversized assistant/user turns (total 8 messages <= keep_recent + keep_head = 10)
        for i in 0..6 {
            messages.push(Message::assistant(
                format!("Turn {i} detailed reasoning: {}", "word ".repeat(140)),
                vec![],
            ));
        }

        let report = mgr.prepare_messages(&mut messages, &[]);
        assert!(report.compacted);
        assert_eq!(report.stage_reached, 2);
        assert!(report.archived_messages > 0);
        assert!(report.after_tokens < report.before_tokens);
    }

    #[test]
    fn estimate_json_value_tokens_matches_serialized_text_tokens() {
        let samples = [
            serde_json::json!({}),
            serde_json::json!([]),
            serde_json::json!(null),
            serde_json::json!(true),
            serde_json::json!(12345.678),
            serde_json::json!("Xin chào Việt Nam — Báo cáo tài chính quý 4 🚀"),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Đường dẫn tệp đầu ra (.docx)" },
                    "items": [1, 2, "ba", { "nested": "giá trị" }]
                },
                "required": ["path"]
            }),
        ];
        for val in &samples {
            assert_eq!(
                estimate_json_value_tokens(val),
                estimate_text_tokens(&val.to_string()),
                "mismatch for {val}"
            );
        }
    }

    #[test]
    fn static_prompt_prefix_hash_is_invariant_across_dynamic_tail_sections() {
        let static_base = "You are Enterprise AI Agent.\n\n## Core Meta-Tools\n- `search_available_tools`\n- `activate_app_domain`\n- `commit_execution_plan`\n<active_tools>\n- `word__save_document`\n</active_tools>\n<active_skills>\nSkill body\n</active_skills>\n<user_rules>\nRule A\n</user_rules>";
        let hash_base = static_prompt_prefix_hash(static_base);

        let with_kb = format!("{static_base}\n<knowledge>\n[Citation: doc1]\nFact 1\n</knowledge>\n");
        let with_state = format!(
            "{with_kb}\n<externalized_state>\nSaved Files:\n- report.docx (1024 bytes, paragraphs=5, tables=1)\n</externalized_state>\n"
        );
        let with_identity = format!(
            "{with_state}\n\n[Runtime Model Identity] You are executing on provider \"ollama-fallback\" using model \"gpt-oss:120b\"."
        );
        let with_turn_ctx = format!(
            "{static_base}\n[Turn Context]\n<relevant_subtools>\npara.style\n</relevant_subtools>"
        );
        let with_handoff = format!(
            "{static_base}\n<context_handoff>\nHandoff #2\n</context_handoff>"
        );

        assert_eq!(extract_static_prompt_prefix(&with_kb), static_base);
        assert_eq!(static_prompt_prefix_hash(&with_kb), hash_base);
        assert_eq!(static_prompt_prefix_hash(&with_state), hash_base);
        assert_eq!(static_prompt_prefix_hash(&with_identity), hash_base);
        assert_eq!(static_prompt_prefix_hash(&with_turn_ctx), hash_base);
        assert_eq!(static_prompt_prefix_hash(&with_handoff), hash_base);

        let msgs = vec![Message::system(with_identity), Message::user("hi")];
        assert_eq!(messages_static_prefix_hash(&msgs), Some(hash_base.clone()));

        let with_session_handoff = format!(
            "{static_base}\n<session_handoff>\nSession Turn: 2\n</session_handoff>"
        );
        let with_round_digest = format!(
            "{static_base}\n<round_digest>\nLatest Round 1: 80/100\n</round_digest>"
        );
        let with_board_context = format!(
            "{static_base}\n<board_context>\nLayer: wave\n</board_context>"
        );
        assert_eq!(static_prompt_prefix_hash(&with_session_handoff), hash_base);
        assert_eq!(static_prompt_prefix_hash(&with_round_digest), hash_base);
        assert_eq!(static_prompt_prefix_hash(&with_board_context), hash_base);
    }

    #[test]
    fn compact_round_digest_deduplicates_older_findings_and_bounds_length() {
        assert_eq!(compact_round_digest(&[], 500), "");
        assert_eq!(compact_round_digest(&[(0, 50, false, vec!["err".into()])], 0), "");

        let rounds = vec![
            (
                0,
                45,
                false,
                vec![
                    "Missing summary table".to_string(),
                    "Broken markdown header".to_string(),
                ],
            ),
            (
                1,
                62,
                false,
                vec![
                    "missing summary table".to_string(),
                    "Old minor typo".to_string(),
                ],
            ),
            (
                2,
                84,
                false,
                vec![
                    "Missing summary table".to_string(),
                    "Need updated chart caption".to_string(),
                ],
            ),
        ];

        let digest = compact_round_digest(&rounds, 1200);
        assert!(digest.starts_with("<round_digest>\n"));
        assert!(digest.ends_with("\n</round_digest>"));
        assert!(digest.contains("Latest Round 2: 84/100 (rejected)"));
        assert!(digest.contains("Need updated chart caption"));
        assert!(digest.contains("Broken markdown header"));
        assert!(digest.contains("Old minor typo"));
        // "Missing summary table" appears in latest round and should not be duplicated in earlier unique findings.
        assert_eq!(
            digest
                .to_ascii_lowercase()
                .matches("missing summary table")
                .count(),
            1
        );

        let tight = compact_round_digest(&rounds, 160);
        assert!(tight.chars().count() <= 160);
        assert!(tight.starts_with("<round_digest>\n"));
        assert!(tight.ends_with("\n</round_digest>"));
        assert!(tight.contains("Latest Round 2: 84/100"));
    }

    #[test]
    fn early_compaction_caps_default_ratio_and_embeds_state_artifact() {
        assert!((agent_types::HarnessConfig::default().compact_trigger_ratio - 0.68).abs() < 1e-6);
        assert!((effective_compact_trigger_ratio(0.68) - 0.68).abs() < 1e-6);
        assert!((effective_compact_trigger_ratio(0.72) - 0.68).abs() < 1e-6);
        assert!((effective_compact_trigger_ratio(0.80) - 0.68).abs() < 1e-6);
        assert!((effective_compact_trigger_ratio(0.70) - 0.68).abs() < 1e-6);
        // Explicit lower ratios are preserved verbatim
        assert!((effective_compact_trigger_ratio(0.65) - 0.65).abs() < 1e-6);
        assert!((effective_compact_trigger_ratio(0.55) - 0.55).abs() < 1e-6);

        // Pre-compaction warning band for default 0.72 -> effective 0.68 -> 0.58 (58% in 55-62%)
        let warn = pre_compaction_warning_tokens(10_000, 0.72);
        assert!((5_500..=6_200).contains(&warn), "warn={warn}");

        let tmp = TempDir::new().unwrap();
        let state = crate::handoff::ExternalizedStateArtifact {
            saved_files: vec![crate::handoff::SavedFileState {
                path: "D:\\ws\\summary.docx".into(),
                size_bytes: 4096,
                metrics: Some(crate::handoff::SavedFileMetrics {
                    paragraphs: Some(12),
                    tables: Some(2),
                    ..Default::default()
                }),
            }],
            unsaved_dirty_handles: vec!["grid doc: 1".into()],
            checklist: crate::handoff::StateChecklist {
                completed: vec!["summary.docx saved".into()],
                pending: vec!["forecast.xlsx".into()],
            },
        };
        state.save_to_scratch(tmp.path(), "j_early").unwrap();

        // Construct messages sitting at ~70% of window=1000 (above 68% cap, below legacy 72%).
        let cfg = test_config(1000, 0.72, 2);
        let mgr = ContextManager::new(&cfg, tmp.path(), "j_early", "job");
        let filler = "a".repeat(656); // ~164 tokens per message
        let mut msgs = vec![
            Message::system("System prompt"),
            Message::user("Goal"),
            Message::assistant(filler.clone(), vec![]),
            Message::user(filler.clone()),
            Message::assistant(filler.clone(), vec![]),
            Message::user(filler.clone()),
            Message::assistant("Recent ok", vec![]),
            Message::user("Next"),
        ];
        let before = estimate_messages_tokens(&msgs);
        assert!(
            (681..=720).contains(&before),
            "expected before in 681..=720 (between 68% early cap and 72% default), got {before}"
        );
        let report = mgr.prepare_messages(&mut msgs, &[]);
        assert!(report.compacted);
        assert_eq!(report.stage_reached, 2);
        let digest = msgs
            .iter()
            .find(|m| m.content.contains("<compacted_context>"))
            .expect("compacted_context message");
        assert!(digest.content.contains("<externalized_state>"));
        assert!(digest.content.contains("summary.docx"));
        assert!(digest.content.contains("paragraphs=12"));
        assert!(digest.content.contains("tables=2"));
        assert!(digest.content.contains("forecast.xlsx"));
        assert!(digest.content.contains("grid doc: 1"));
    }

    #[test]
    fn stage1_clears_stale_user_images_and_stage3_shrinks_dominant_tools() {
        let tmp = TempDir::new().unwrap();
        // window=1500, trigger=0.68 -> 1020, hard_budget=1350
        let cfg = test_config(1500, 0.68, 2);
        let mgr = ContextManager::new(&cfg, tmp.path(), "j_user_img", "job");

        let mut messages = vec![
            Message::system("Sys"),
            Message::user_with_images(
                "Initial request with 2 huge images",
                vec!["b64_img_1".into(), "b64_img_2".into()],
            ),
            Message::assistant("Noted", vec![]),
            Message::user("Followup"),
        ];
        let report = mgr.prepare_messages(&mut messages, &[]);
        assert!(report.compacted);
        assert!(messages[1].images.is_empty());
        assert!(messages[1].content.contains("2 attached image(s) cleared"));

        // Stage 3 tool shrinking when tools dominate hard_budget
        let mut tool_msgs = vec![
            Message::system("Sys"),
            Message::user("Use word__new_document"),
            Message::assistant(
                "",
                vec![ToolCall {
                    id: Some("c1".into()),
                    name: "word__new_document".into(),
                    arguments: json!({}),
                }],
            ),
            Message::tool_result("word__new_document", Some("c1".into()), "ok"),
        ];
        let mut tools: Vec<ToolSpec> = (0..30)
            .map(|i| ToolSpec {
                name: if i == 0 {
                    "word__new_document".into()
                } else {
                    format!("word__extra_{i}")
                },
                description: "Verbose tool schema description ".repeat(6),
                input_schema: json!({"type": "object", "properties": {"a": {"type": "string"}}}),
            })
            .collect();
        let before_tools = tools.len();
        let rep = mgr.prepare_messages_with_tools(&mut tool_msgs, &mut tools);
        assert!(rep.compacted);
        assert_eq!(rep.stage_reached, 3);
        assert!(tools.len() < before_tools);
        assert!(tools.iter().any(|t| t.name == "word__new_document"));
    }
}
