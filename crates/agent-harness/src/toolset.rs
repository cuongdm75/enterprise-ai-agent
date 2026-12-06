use std::collections::{HashMap, HashSet, VecDeque};

use agent_types::ToolSpec;

#[derive(Debug, Clone)]
pub struct ToolsetSelection {
    pub tools: Vec<ToolSpec>,
    pub available: usize,
    pub dropped: Vec<String>,
}

fn server_of(tool_name: &str) -> &str {
    tool_name
        .split_once("__")
        .map(|(s, _)| s)
        .unwrap_or("_other")
}

fn raw_tool_of(tool_name: &str) -> &str {
    tool_name
        .split_once("__")
        .map(|(_, t)| t)
        .unwrap_or(tool_name)
}

pub fn essential_rank(server: &str, raw_tool: &str) -> usize {
    let list: &[&str] = match server {
        "word" => &[
            "new_document",
            "open_document",
            "save_document",
            "type_text",
            "insert_table",
            "inspect_document",
            "get_text",
            "list_commands",
            "execute",
            "batch",
            "render_page",
            "list_documents",
        ],
        "grid" => &[
            "new_workbook",
            "open_workbook",
            "save_workbook",
            "write_range",
            "set_cell",
            "read_range",
            "inspect_workbook",
            "evaluate_formula",
            "list_commands",
            "execute_command",
            "list_functions",
        ],
        "deck" => &[
            "new_presentation",
            "open_presentation",
            "save_presentation",
            "export",
            "add_slide",
            "add_text_box",
            "add_shape",
            "inspect_slide",
            "inspect_document",
            "render_slide",
            "list_commands",
            "run_command",
            "batch",
        ],
        "pdf" => &[
            "doc_open",
            "doc_save",
            "doc_close",
            "doc_info",
            "doc_inspect",
            "text_extract",
            "text_find",
            "tool_search",
            "tool_call",
            "command_list",
            "command_run",
            "page_render",
            "render_preview",
            "doc_combine",
            "doc_split",
            "edit_undo",
        ],
        "cad" => &[
            "new_drawing",
            "open",
            "save",
            "command_line",
            "execute",
            "list_commands",
            "inspect_drawing",
            "query_entities",
            "render",
            "find_text",
            "script",
        ],
        "fig" => &[
            "open_file",
            "save_file",
            "export",
            "create_node",
            "set_properties",
            "inspect_document",
            "get_node",
            "screenshot",
            "list_commands",
            "run_command",
            "batch",
        ],
        "craft" => &[
            "craft_list_apps",
            "craft_find_tools",
            "craft_describe_tool",
            "craft_call_tool",
        ],
        "mail" => &["read_inbox", "get_message", "save_draft", "send"],
        "note" => &["write_note", "read_note", "list_notes"],
        "solid" => &[
            "read_model",
            "list_parts",
            "mass_properties",
            "check_interference",
            "export_bom",
            "section_view",
        ],
        "photo" => &[
            "get_image_info",
            "check_brand_colors",
            "resize_image",
            "crop_image",
            "export_asset",
            "batch_export",
        ],
        "vector" => &[
            "read_svg",
            "check_brand_palette",
            "create_banner",
            "create_icon_set",
            "recolor",
            "export_png_spec",
        ],
        "film" => &[
            "probe_media",
            "list_clips",
            "check_subtitles",
            "generate_storyboard",
            "add_subtitles",
            "export_video",
        ],
        "board" => &["create_task"],
        "scratch" => &["read_chunk"],
        _ => &[],
    };

    if let Some(pos) = list.iter().position(|&e| e == raw_tool) {
        return pos;
    }

    // Generic priority for business/unknown servers or unranked tools
    let lower = raw_tool.to_ascii_lowercase();
    if lower.starts_with("list_")
        || lower.starts_with("search_")
        || lower.starts_with("get_")
        || lower.starts_with("inspect_")
        || lower.starts_with("read_")
    {
        100
    } else if lower.contains("save")
        || lower.contains("export")
        || lower.contains("create")
        || lower.contains("execute")
        || lower.contains("run")
    {
        200
    } else {
        1000
    }
}

/// Selects up to `cap` tools from `all`:
/// 1. Exact tool names in `preferred` are placed first (in order).
/// 2. `preferred` also accepts server prefixes (`"word"`, `"word__"`, or `"word__*"`), prioritizing those servers.
/// 3. Within each server, essential lifecycle/meta/save/search tools come first.
/// 4. Remaining slots are allocated fairly round-robin across active servers so no server is starved.
pub fn select_toolset(all: Vec<ToolSpec>, preferred: &[String], cap: usize) -> ToolsetSelection {
    let available = all.len();
    let mut by_name: HashMap<String, ToolSpec> = HashMap::with_capacity(all.len());
    let mut order = Vec::with_capacity(all.len());
    for spec in all {
        if !by_name.contains_key(&spec.name) {
            order.push(spec.name.clone());
            by_name.insert(spec.name.clone(), spec);
        }
    }

    let mut ordered = Vec::with_capacity(by_name.len());
    let mut seen = HashSet::with_capacity(by_name.len());
    let mut preferred_servers: Vec<String> = Vec::new();
    let mut preferred_server_set: HashSet<String> = HashSet::new();

    for entry in preferred {
        if entry.contains("__") {
            let trimmed = entry.trim_end_matches('*').trim_end_matches("__");
            if entry.ends_with("__") || entry.ends_with("__*") {
                if !trimmed.is_empty() && preferred_server_set.insert(trimmed.to_string()) {
                    preferred_servers.push(trimmed.to_string());
                }
            } else if seen.insert(entry.clone())
                && let Some(spec) = by_name.remove(entry)
            {
                let srv = server_of(&spec.name).to_string();
                if preferred_server_set.insert(srv.clone()) {
                    preferred_servers.push(srv);
                }
                ordered.push(spec);
            }
        } else if !entry.is_empty() && preferred_server_set.insert(entry.clone()) {
            preferred_servers.push(entry.clone());
        }
    }

    // Group remaining tools by server prefix while preserving first-seen server order.
    let mut server_order: Vec<String> = Vec::new();
    let mut server_seen: HashSet<String> = HashSet::new();
    for srv in &preferred_servers {
        if server_seen.insert(srv.clone()) {
            server_order.push(srv.clone());
        }
    }
    for name in &order {
        if by_name.contains_key(name) {
            let srv = server_of(name).to_string();
            if server_seen.insert(srv.clone()) {
                server_order.push(srv);
            }
        }
    }

    let mut buckets: HashMap<String, Vec<(usize, usize, ToolSpec)>> = HashMap::new();
    for (orig_idx, name) in order.into_iter().enumerate() {
        if let Some(spec) = by_name.remove(&name) {
            let srv = server_of(&spec.name).to_string();
            let rank = essential_rank(&srv, raw_tool_of(&spec.name));
            buckets.entry(srv).or_default().push((rank, orig_idx, spec));
        }
    }

    let mut queues: Vec<VecDeque<ToolSpec>> = Vec::with_capacity(server_order.len());
    for srv in server_order {
        if let Some(mut items) = buckets.remove(&srv) {
            items.sort_by_key(|(rank, orig_idx, _)| (*rank, *orig_idx));
            let q: VecDeque<ToolSpec> = items.into_iter().map(|(_, _, s)| s).collect();
            if !q.is_empty() {
                queues.push(q);
            }
        }
    }

    // Fair round-robin allocation across all server queues.
    loop {
        let mut progressed = false;
        for q in &mut queues {
            if let Some(spec) = q.pop_front() {
                ordered.push(spec);
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }

    if ordered.len() <= cap {
        return ToolsetSelection {
            tools: ordered,
            available,
            dropped: Vec::new(),
        };
    }

    let dropped = ordered[cap..].iter().map(|t| t.name.clone()).collect();
    ordered.truncate(cap);
    ToolsetSelection {
        tools: ordered,
        available,
        dropped,
    }
}

/// Prunes verbose metadata (`$schema`, `title`, `examples`, `default`, `additionalProperties`)
/// and caps long descriptions inside `ToolSpec` schemas to reduce per-turn input tokens
/// while preserving `type`, `properties`, `required`, `enum`, and `items`.
pub fn prune_tool_schemas(tools: Vec<ToolSpec>) -> Vec<ToolSpec> {
    tools
        .into_iter()
        .map(|mut t| {
            t.description = truncate_desc(&t.description, 160);
            prune_schema_value(&mut t.input_schema);
            t
        })
        .collect()
}

fn truncate_desc(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let head: String = trimmed.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{head}...")
    }
}

fn prune_schema_value(val: &mut serde_json::Value) {
    match val {
        serde_json::Value::Object(map) => {
            for noisy in ["$schema", "title", "examples", "default", "additionalProperties"] {
                map.remove(noisy);
            }
            if let Some(serde_json::Value::String(desc)) = map.get_mut("description") {
                *desc = truncate_desc(desc, 100);
            }
            for child in map.values_mut() {
                prune_schema_value(child);
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                prune_schema_value(item);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec(name: &str) -> ToolSpec {
        ToolSpec {
            name: name.to_string(),
            description: format!("Tool {name}"),
            input_schema: json!({ "type": "object" }),
        }
    }

    #[test]
    fn prioritizes_preferred_and_records_dropped() {
        let all = (1..=45).map(|i| spec(&format!("app__t{i}"))).collect();
        let preferred = vec![
            "app__t42".to_string(),
            "app__t45".to_string(),
            "app__t42".to_string(), // duplicate ignored
            "app__missing".to_string(),
        ];

        let sel = select_toolset(all, &preferred, 40);
        assert_eq!(sel.available, 45);
        assert_eq!(sel.tools.len(), 40);
        assert_eq!(sel.tools[0].name, "app__t42");
        assert_eq!(sel.tools[1].name, "app__t45");
        assert_eq!(sel.tools[2].name, "app__t1");
        assert_eq!(sel.dropped.len(), 5);
        assert!(sel.dropped.contains(&"app__t44".to_string()));
        assert!(!sel.dropped.contains(&"app__t42".to_string()));
    }

    #[test]
    fn fair_allocation_prevents_server_starvation_and_prioritizes_essential_tools() {
        let mut all = Vec::new();
        // 30 pdf tools (with doc_open/doc_save/tool_search/tool_call near the end)
        for i in 1..=26 {
            all.push(spec(&format!("pdf__extra_{i}")));
        }
        all.push(spec("pdf__doc_open"));
        all.push(spec("pdf__doc_save"));
        all.push(spec("pdf__tool_search"));
        all.push(spec("pdf__tool_call"));
        // 22 grid tools
        for i in 1..=18 {
            all.push(spec(&format!("grid__extra_{i}")));
        }
        all.push(spec("grid__new_workbook"));
        all.push(spec("grid__write_range"));
        all.push(spec("grid__save_workbook"));
        all.push(spec("grid__execute_command"));
        // 18 word tools
        for i in 1..=13 {
            all.push(spec(&format!("word__extra_{i}")));
        }
        all.push(spec("word__new_document"));
        all.push(spec("word__type_text"));
        all.push(spec("word__save_document"));
        all.push(spec("word__list_commands"));
        all.push(spec("word__execute"));

        let sel = select_toolset(all, &["word".into(), "grid".into(), "pdf".into()], 30);
        assert_eq!(sel.tools.len(), 30);
        assert_eq!(sel.dropped.len(), 40);

        let count_srv = |srv: &str| {
            sel.tools
                .iter()
                .filter(|t| t.name.starts_with(&format!("{srv}__")))
                .count()
        };
        assert_eq!(count_srv("word"), 10);
        assert_eq!(count_srv("grid"), 10);
        assert_eq!(count_srv("pdf"), 10);

        for essential in [
            "word__new_document",
            "word__save_document",
            "word__list_commands",
            "word__execute",
            "grid__new_workbook",
            "grid__write_range",
            "grid__save_workbook",
            "pdf__doc_open",
            "pdf__doc_save",
            "pdf__tool_search",
            "pdf__tool_call",
        ] {
            assert!(
                sel.tools.iter().any(|t| t.name == essential),
                "expected essential tool `{essential}` to be retained"
            );
        }
    }

    #[test]
    fn wildcard_prefix_preserves_fairness_and_prune_tool_schemas_shrinks_payload() {
        let mut all = Vec::new();
        for i in 1..=15 {
            all.push(spec(&format!("word__extra_{i}")));
        }
        all.push(spec("word__new_document"));
        all.push(spec("word__save_document"));
        for i in 1..=15 {
            all.push(spec(&format!("grid__extra_{i}")));
        }
        all.push(spec("grid__new_workbook"));
        all.push(spec("grid__save_workbook"));

        // Wildcard patterns should prioritize server queues fairly without starving grid essentials
        let sel = select_toolset(all, &["word__*".into(), "grid__*".into()], 10);
        assert_eq!(sel.tools.len(), 10);
        assert!(sel.tools.iter().any(|t| t.name == "word__new_document"));
        assert!(sel.tools.iter().any(|t| t.name == "grid__new_workbook"));

        let verbose = vec![ToolSpec {
            name: "word__type_text".into(),
            description: "A".repeat(250),
            input_schema: json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "title": "TypeTextArgs",
                "type": "object",
                "additionalProperties": false,
                "required": ["text"],
                "properties": {
                    "text": {
                        "type": "string",
                        "description": "B".repeat(200),
                        "examples": ["Hello world"],
                        "default": ""
                    }
                }
            }),
        }];
        let before_len = verbose[0].input_schema.to_string().len() + verbose[0].description.len();
        let pruned = prune_tool_schemas(verbose);
        let after_len = pruned[0].input_schema.to_string().len() + pruned[0].description.len();
        assert!(after_len < before_len);
        assert!(pruned[0].input_schema.get("$schema").is_none());
        assert_eq!(pruned[0].input_schema["required"], json!(["text"]));
        assert_eq!(pruned[0].input_schema["properties"]["text"]["type"], "string");
    }
}
