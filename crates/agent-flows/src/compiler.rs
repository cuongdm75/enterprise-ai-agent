use std::collections::{BTreeMap, BTreeSet, HashMap};

use agent_types::{
    FlowDefinition, FlowGraph, FlowNode, FlowNodeKind, FlowStepSpec, PermissionTier,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum FlowError {
    #[error("flow id and name must not be empty")]
    EmptyMetadata,
    #[error("flow must contain at least one node")]
    EmptyGraph,
    #[error("duplicate node id `{0}`")]
    DuplicateNodeId(String),
    #[error("edge `{edge_id}` references missing node `{node_id}`")]
    MissingEdgeNode { edge_id: String, node_id: String },
    #[error("self-loop detected on node `{0}`")]
    SelfLoop(String),
    #[error("cycle detected in flow DAG (cannot compile cyclic graph)")]
    CycleDetected,
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("yaml error: {0}")]
    Yaml(#[from] serde_yaml::Error),
}

pub type Result<T> = std::result::Result<T, FlowError>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TriggerSpec {
    Manual {
        node_id: String,
    },
    FileWatcher {
        node_id: String,
        folder: String,
        extensions: Vec<String>,
    },
    Mail {
        node_id: String,
        sender_filter: Option<String>,
        subject_filter: Option<String>,
    },
    Cron {
        node_id: String,
        interval_secs: u64,
    },
}

/// Validates a visual DAG and returns node IDs in deterministic topological order.
pub fn validate_graph(graph: &FlowGraph) -> Result<Vec<String>> {
    if graph.id.trim().is_empty() || graph.name.trim().is_empty() {
        return Err(FlowError::EmptyMetadata);
    }
    if graph.nodes.is_empty() {
        return Err(FlowError::EmptyGraph);
    }

    let mut node_map: HashMap<&str, &FlowNode> = HashMap::new();
    for n in &graph.nodes {
        if node_map.insert(n.id.as_str(), n).is_some() {
            return Err(FlowError::DuplicateNodeId(n.id.clone()));
        }
    }

    let mut in_degree: HashMap<&str, usize> =
        graph.nodes.iter().map(|n| (n.id.as_str(), 0)).collect();
    let mut adj: HashMap<&str, Vec<&str>> = graph
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), Vec::new()))
        .collect();

    for edge in &graph.edges {
        if !node_map.contains_key(edge.source.as_str()) {
            return Err(FlowError::MissingEdgeNode {
                edge_id: edge.id.clone(),
                node_id: edge.source.clone(),
            });
        }
        if !node_map.contains_key(edge.target.as_str()) {
            return Err(FlowError::MissingEdgeNode {
                edge_id: edge.id.clone(),
                node_id: edge.target.clone(),
            });
        }
        if edge.source == edge.target {
            return Err(FlowError::SelfLoop(edge.source.clone()));
        }
        adj.get_mut(edge.source.as_str())
            .expect("node exists")
            .push(edge.target.as_str());
        *in_degree
            .get_mut(edge.target.as_str())
            .expect("node exists") += 1;
    }

    let mut ready: Vec<&FlowNode> = graph
        .nodes
        .iter()
        .filter(|n| in_degree.get(n.id.as_str()).copied().unwrap_or(0) == 0)
        .collect();
    let sort_ready = |list: &mut Vec<&FlowNode>| {
        list.sort_by(|a, b| {
            a.x.partial_cmp(&b.x)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal))
                .then_with(|| a.id.cmp(&b.id))
        });
    };
    sort_ready(&mut ready);

    let mut order = Vec::with_capacity(graph.nodes.len());
    while !ready.is_empty() {
        let cur = ready.remove(0);
        order.push(cur.id.clone());
        if let Some(neighbors) = adj.get(cur.id.as_str()) {
            for &nxt in neighbors {
                let deg = in_degree.get_mut(nxt).expect("node exists");
                *deg -= 1;
                if *deg == 0 {
                    ready.push(node_map[nxt]);
                }
            }
            sort_ready(&mut ready);
        }
    }

    if order.len() != graph.nodes.len() {
        return Err(FlowError::CycleDetected);
    }
    Ok(order)
}

pub fn extract_triggers(graph: &FlowGraph) -> Vec<TriggerSpec> {
    let mut out = Vec::new();
    for n in &graph.nodes {
        if n.kind != FlowNodeKind::Trigger {
            continue;
        }
        let mode = n
            .config
            .get("trigger_type")
            .and_then(|v| v.as_str())
            .unwrap_or("manual");
        match mode {
            "file_watcher" => {
                let folder = n
                    .config
                    .get("folder")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let extensions: Vec<String> = n
                    .config
                    .get("extensions")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_ascii_lowercase()))
                            .collect()
                    })
                    .unwrap_or_else(|| vec!["pdf".into(), "txt".into(), "csv".into()]);
                if !folder.is_empty() {
                    out.push(TriggerSpec::FileWatcher {
                        node_id: n.id.clone(),
                        folder,
                        extensions,
                    });
                }
            }
            "mail" => {
                out.push(TriggerSpec::Mail {
                    node_id: n.id.clone(),
                    sender_filter: n
                        .config
                        .get("sender_filter")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    subject_filter: n
                        .config
                        .get("subject_filter")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                });
            }
            "cron" => {
                let interval_secs = n
                    .config
                    .get("interval_secs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(3600)
                    .max(10);
                out.push(TriggerSpec::Cron {
                    node_id: n.id.clone(),
                    interval_secs,
                });
            }
            _ => out.push(TriggerSpec::Manual {
                node_id: n.id.clone(),
            }),
        }
    }
    out
}

pub fn compile_graph(graph: &FlowGraph) -> Result<FlowDefinition> {
    let order = validate_graph(graph)?;
    let node_by_id: HashMap<&str, &FlowNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();

    let mut servers: BTreeSet<String> = BTreeSet::new();
    let mut tool_tiers: BTreeMap<String, PermissionTier> = graph.tool_tiers.clone();
    let mut steps: Vec<FlowStepSpec> = Vec::new();
    let mut tainted_input = graph.tainted_input;

    for node_id in &order {
        let node = node_by_id[node_id.as_str()];
        let cfg = &node.config;
        let outgoing_conditions: Vec<String> = graph
            .edges
            .iter()
            .filter(|e| e.source == node.id)
            .filter_map(|e| {
                e.condition
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|c| format!("if `{c}` -> `{}`", e.target))
            })
            .collect();

        let branch_suffix = if outgoing_conditions.is_empty() {
            String::new()
        } else {
            format!(" [Branches: {}]", outgoing_conditions.join("; "))
        };

        match node.kind {
            FlowNodeKind::Trigger => {
                let trig = cfg
                    .get("trigger_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("manual");
                if trig == "mail" {
                    tainted_input = true;
                    servers.insert("mail".to_string());
                }
                if let Some(desc) = cfg.get("description").and_then(|v| v.as_str())
                    && !desc.trim().is_empty()
                {
                    steps.push(FlowStepSpec {
                        id: node.id.clone(),
                        description: format!("[Trigger: {trig}] {desc}{branch_suffix}"),
                        server: if trig == "mail" { "mail" } else { "trigger" }.to_string(),
                        expected_output: None,
                    });
                }
            }
            FlowNodeKind::Knowledge => {
                let query = cfg
                    .get("query")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&node.label);
                let tag = cfg.get("tag").and_then(|v| v.as_str()).unwrap_or("ALL");
                steps.push(FlowStepSpec {
                    id: node.id.clone(),
                    description: format!(
                        "Consult Source of Knowledge (tag={tag}) for: {query}{branch_suffix}"
                    ),
                    server: "knowledge".to_string(),
                    expected_output: None,
                });
            }
            FlowNodeKind::CraftAction => {
                let server = cfg
                    .get("server")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("word")
                    .to_string();
                let tool = cfg.get("tool").and_then(|v| v.as_str()).unwrap_or("");
                let desc = cfg
                    .get("description")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&node.label);
                let expected_output = cfg
                    .get("expected_output")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);

                servers.insert(server.clone());
                if !tool.is_empty()
                    && let Some(tier_str) = cfg.get("tier").and_then(|v| v.as_str())
                    && let Some(tier) = parse_tier(tier_str)
                {
                    tool_tiers.insert(tool.to_string(), tier);
                }

                let tool_hint = if tool.is_empty() {
                    String::new()
                } else {
                    format!(" (prefer tool `{tool}`)")
                };
                steps.push(FlowStepSpec {
                    id: node.id.clone(),
                    description: format!("{desc}{tool_hint}{branch_suffix}"),
                    server,
                    expected_output,
                });
            }
            FlowNodeKind::BusinessMcpAction => {
                let server = cfg
                    .get("server")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("jira")
                    .to_string();
                let tool = cfg.get("tool").and_then(|v| v.as_str()).unwrap_or("");
                let desc = cfg
                    .get("description")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&node.label);
                let expected_output = cfg
                    .get("expected_output")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);

                servers.insert(server.clone());
                if !tool.is_empty() {
                    if let Some(tier_str) = cfg.get("tier").and_then(|v| v.as_str())
                        && let Some(tier) = parse_tier(tier_str)
                    {
                        tool_tiers.insert(tool.to_string(), tier);
                    } else if !tool_tiers.contains_key(tool) {
                        let lower = tool.to_ascii_lowercase();
                        let is_read = [
                            "read", "get", "list", "search", "query", "find", "fetch", "check",
                            "describe", "inspect", "view", "lookup", "count", "status",
                        ]
                        .iter()
                        .any(|kw| lower.contains(kw));
                        if !is_read {
                            tool_tiers.insert(tool.to_string(), PermissionTier::ExternalSideEffect);
                        }
                    }
                }

                let tool_hint = if tool.is_empty() {
                    String::new()
                } else {
                    format!(" (use Business MCP tool `{tool}`)")
                };
                steps.push(FlowStepSpec {
                    id: node.id.clone(),
                    description: format!("{desc}{tool_hint}{branch_suffix}"),
                    server,
                    expected_output,
                });
            }
            FlowNodeKind::LogicAi => {
                let mode = cfg
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("summarize");
                let desc = cfg
                    .get("description")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&node.label);
                steps.push(FlowStepSpec {
                    id: node.id.clone(),
                    description: format!("[Logic/AI: {mode}] {desc}{branch_suffix}"),
                    server: "logic".to_string(),
                    expected_output: None,
                });
            }
            FlowNodeKind::HumanGate => {
                let gate_mode = cfg
                    .get("gate_mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("approval");
                let server = cfg
                    .get("server")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("board")
                    .to_string();
                let desc = cfg
                    .get("description")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&node.label);

                if gate_mode == "board_task" || server == "board" {
                    servers.insert("board".to_string());
                } else {
                    servers.insert(server.clone());
                }
                if let Some(tool) = cfg.get("tool").and_then(|v| v.as_str())
                    && !tool.is_empty()
                {
                    tool_tiers.insert(tool.to_string(), PermissionTier::ExternalSideEffect);
                }
                steps.push(FlowStepSpec {
                    id: node.id.clone(),
                    description: format!("[Human Gate: {gate_mode}] {desc}{branch_suffix}"),
                    server,
                    expected_output: None,
                });
            }
        }
    }

    if servers.contains("mail") {
        tainted_input = true;
    }

    Ok(FlowDefinition {
        id: graph.id.clone(),
        name: graph.name.clone(),
        description: graph.description.clone(),
        tainted_input,
        servers: servers.into_iter().collect(),
        tool_tiers,
        steps,
    })
}

fn parse_tier(s: &str) -> Option<PermissionTier> {
    match s {
        "ReadOnly" | "read_only" => Some(PermissionTier::ReadOnly),
        "DraftWrite" | "draft_write" => Some(PermissionTier::DraftWrite),
        "ExternalSideEffect" | "external_side_effect" => Some(PermissionTier::ExternalSideEffect),
        "Disabled" | "disabled" => Some(PermissionTier::Disabled),
        _ => None,
    }
}
