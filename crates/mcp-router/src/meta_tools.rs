//! Pinned discovery meta-tools (`search_available_tools` and `activate_app_domain`)
//! that let the LLM dynamically unlock relevant domain tools on demand.

use std::collections::HashSet;
use std::sync::OnceLock;

use agent_types::ToolSpec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::domain::AppDomain;
use crate::error::{Result, RouterError};
use crate::retriever::HybridRetriever;
use crate::sticky::StickyToolTracker;
use crate::subdomain::SubdomainSummary;
use crate::subtool_index::{SubtoolIndex, SubtoolKind, SubtoolSearchOptions};

/// Pinned meta-tool name for hybrid semantic + lexical tool discovery.
pub const META_TOOL_SEARCH: &str = "search_available_tools";

/// Pinned meta-tool name for unlocking an entire application domain's core tools.
pub const META_TOOL_ACTIVATE: &str = "activate_app_domain";

/// Pinned escape-hatch meta-tool name for explicitly unlocking Tier-3 raw Craft MCP tools
/// (`word__*`, `grid__*`, `deck__*`, `pdf__*`) when atomic builders are insufficient.
pub const META_TOOL_UNLOCK_RAW: &str = "unlock_raw_craft_tools";

/// Maximum serialized JSON byte budget for any [`MetaToolOutput`] returned to the LLM.
pub const MAX_META_TOOL_OUTPUT_BYTES: usize = 4_000;

/// Arguments for the `search_available_tools` discovery meta-tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SearchAvailableToolsArgs {
    /// Natural-language description of the capability or task you need (English or Vietnamese).
    pub query: String,
    /// Optional application domain or server ID to narrow the search (e.g. excel/grid, word, powerpoint/deck, autocad/cad, pdf, photo).
    #[serde(default, deserialize_with = "deserialize_opt_domain_alias")]
    pub domain: Option<AppDomain>,
    /// Optional functional sub-domain filter within the domain (e.g. layers_masks, formulas_lookup_text_logic, page_layout).
    #[serde(default)]
    pub subdomain: Option<String>,
    /// Maximum number of matching tools to return and unlock (default 8, max 15).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Whether to also search Tier-2 internal subtools/commands/functions (default true when indexed).
    #[serde(default)]
    pub include_subtools: Option<bool>,
}

/// Arguments for the `activate_app_domain` domain-unlocking meta-tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ActivateAppDomainArgs {
    /// Application domain or server ID whose core tools should be unlocked into the active turn toolset.
    #[serde(deserialize_with = "deserialize_domain_alias")]
    pub domain: AppDomain,
    /// Optional task description to prioritize the most relevant tools within the domain.
    #[serde(default)]
    pub task_hint: Option<String>,
    /// Optional functional sub-domain filter within the domain to focus returned Tier-2 commands.
    #[serde(default)]
    pub subdomain: Option<String>,
    /// Whether to return available sub-domains and top Tier-2 subtool matches (default true).
    #[serde(default)]
    pub include_subtools: Option<bool>,
}

/// Arguments for the `unlock_raw_craft_tools` Tier-3 escape-hatch meta-tool.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct UnlockRawCraftToolsArgs {
    /// Application domain or server ID whose raw Craft MCP tools should be unlocked (e.g. word, excel/grid, powerpoint/deck, pdf).
    #[serde(deserialize_with = "deserialize_domain_alias")]
    pub domain: AppDomain,
    /// Brief justification explaining why high-level atomic `doc__*` tools cannot fulfill this step.
    pub reason: String,
    /// Optional task description to prioritize the most relevant raw tools and Tier-2 subcommands.
    #[serde(default)]
    pub task_hint: Option<String>,
}

fn deserialize_domain_alias<'de, D>(deserializer: D) -> std::result::Result<AppDomain, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    AppDomain::parse_alias(&raw).ok_or_else(|| {
        serde::de::Error::custom(format!(
            "unknown application domain `{raw}` (expected one of: word, excel/grid, powerpoint/deck, autocad/cad, pdf, fig, photo, vector, film, effect, solid, mail, note, research)"
        ))
    })
}

fn deserialize_opt_domain_alias<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<AppDomain>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    match opt {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            AppDomain::parse_alias(trimmed).map(Some).ok_or_else(|| {
                serde::de::Error::custom(format!(
                    "unknown application domain `{raw}` (expected one of: word, excel/grid, powerpoint/deck, autocad/cad, pdf, fig, photo, vector, film, effect, solid, mail, note, research)"
                ))
            })
        }
    }
}

fn accepted_domain_enum_values() -> Vec<Value> {
    let mut vals = Vec::new();
    let mut seen = HashSet::new();
    for &dom in AppDomain::all() {
        for candidate in [dom.canonical_name(), dom.canonical_server_id()] {
            if seen.insert(candidate) {
                vals.push(Value::String(candidate.to_string()));
            }
        }
    }
    vals
}

fn patch_domain_schema_with_aliases(schema: &mut Value, nullable: bool) {
    let domain_enum = accepted_domain_enum_values();
    if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut)
        && let Some(dom_prop) = props.get_mut("domain")
    {
        let desc = dom_prop
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("Application domain or server ID")
            .to_string();
        if nullable {
            *dom_prop = json!({
                "description": desc,
                "anyOf": [
                    { "type": "string", "enum": domain_enum },
                    { "type": "null" }
                ]
            });
        } else {
            *dom_prop = json!({
                "description": desc,
                "type": "string",
                "enum": domain_enum
            });
        }
    }
    if let Some(obj) = schema.as_object_mut() {
        obj.remove("definitions");
        obj.remove("$defs");
    }
}

/// Metadata for a single tool unlocked by a meta-tool invocation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnlockedToolSummary {
    /// Namespaced tool name (`<server_id>__<raw_name>`).
    pub full_name: String,
    /// Owning MCP server identifier.
    pub server_id: String,
    /// Classified domain, if any.
    pub domain: Option<AppDomain>,
    /// Short human-readable description.
    pub description: String,
    /// Retrieval relevance score.
    pub score: f32,
    /// Whether the tool has destructive semantics.
    pub is_destructive: bool,
}

/// Summary of a matched Tier-2 internal subtool/command/function returned by `search_available_tools`
/// or `activate_app_domain`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtoolMatchSummary {
    pub server_id: String,
    pub domain: Option<AppDomain>,
    #[serde(default)]
    pub subdomain: String,
    pub subtool_id: String,
    pub parent_tool: String,
    pub batch_tool: Option<String>,
    pub kind: SubtoolKind,
    pub title: String,
    pub description: String,
    pub params_compact: String,
    pub invocation_hint: String,
    pub score: f32,
    pub is_destructive: bool,
}

/// Result returned from executing a pinned meta-tool, strictly bounded to
/// [`MAX_META_TOOL_OUTPUT_BYTES`] (`<= 4,000` bytes).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetaToolOutput {
    /// Namespaced tool names unlocked into the sticky tracker for subsequent turns.
    pub unlocked_tools: Vec<String>,
    /// Detailed summaries of the matched/unlocked tools.
    pub matches: Vec<UnlockedToolSummary>,
    /// Matched Tier-2 internal subtools/commands/functions whose parent tools were unlocked.
    #[serde(default)]
    pub subtool_matches: Vec<SubtoolMatchSummary>,
    /// Functional sub-domain summaries for the queried/activated domain.
    #[serde(default)]
    pub available_subdomains: Vec<SubdomainSummary>,
    /// Human/LLM-readable summary message.
    pub message: String,
}

/// Returns `true` if `name` is one of the pinned router discovery meta-tools.
pub fn is_meta_tool(name: &str) -> bool {
    name == META_TOOL_SEARCH || name == META_TOOL_ACTIVATE || name == META_TOOL_UNLOCK_RAW
}

/// Returns the [`ToolSpec`] definitions for the two pinned meta-tools, generated
/// from [`SearchAvailableToolsArgs`] and [`ActivateAppDomainArgs`] via `schemars::schema_for!`.
///
/// The generated schemas are cached in a process-wide [`OnceLock`] so per-turn
/// tool selection never re-runs `schemars::schema_for!` or JSON conversion.
pub fn meta_tool_specs() -> Vec<ToolSpec> {
    static CACHED: OnceLock<Vec<ToolSpec>> = OnceLock::new();
    CACHED
        .get_or_init(|| {
            let mut search_schema =
                serde_json::to_value(schemars::schema_for!(SearchAvailableToolsArgs))
                    .unwrap_or_else(|_| {
                        json!({
                            "type": "object",
                            "properties": {
                                "query": { "type": "string" }
                            },
                            "required": ["query"]
                        })
                    });
            patch_domain_schema_with_aliases(&mut search_schema, true);

            let mut activate_schema =
                serde_json::to_value(schemars::schema_for!(ActivateAppDomainArgs)).unwrap_or_else(
                    |_| {
                        json!({
                            "type": "object",
                            "properties": {
                                "domain": { "type": "string" }
                            },
                            "required": ["domain"]
                        })
                    },
                );
            patch_domain_schema_with_aliases(&mut activate_schema, false);

            let mut unlock_raw_schema =
                serde_json::to_value(schemars::schema_for!(UnlockRawCraftToolsArgs)).unwrap_or_else(
                    |_| {
                        json!({
                            "type": "object",
                            "properties": {
                                "domain": { "type": "string" },
                                "reason": { "type": "string" }
                            },
                            "required": ["domain", "reason"]
                        })
                    },
                );
            patch_domain_schema_with_aliases(&mut unlock_raw_schema, false);

            vec![
                ToolSpec {
                    name: META_TOOL_SEARCH.to_string(),
                    description: "Search across configured Craft & Business MCP servers to discover and unlock specialized tools needed for the current task. Use this whenever a needed tool is not yet in your active tool list.".to_string(),
                    input_schema: search_schema,
                },
                ToolSpec {
                    name: META_TOOL_ACTIVATE.to_string(),
                    description: "Activate and unlock core tools for a specific application domain or server ID (word, excel/grid, powerpoint/deck, autocad/cad, pdf, fig, photo, vector, film, effect, solid, mail, note, research) into your active toolset for upcoming turns.".to_string(),
                    input_schema: activate_schema,
                },
                ToolSpec {
                    name: META_TOOL_UNLOCK_RAW.to_string(),
                    description: "Escape hatch: explicitly unlock Tier-3 raw Craft MCP tools (word__*, grid__*, deck__*, pdf__*) only when atomic high-level doc__* tools cannot perform a required low-level edit, redline, native chart, or interactive operation.".to_string(),
                    input_schema: unlock_raw_schema,
                },
            ]
        })
        .clone()
}

pub(crate) fn meta_tool_specs_minified() -> Vec<ToolSpec> {
    static CACHED: OnceLock<Vec<ToolSpec>> = OnceLock::new();
    CACHED
        .get_or_init(|| crate::minify::minify_tool_specs(&meta_tool_specs()))
        .clone()
}

pub(crate) fn meta_tool_specs_aggressive() -> Vec<ToolSpec> {
    static CACHED: OnceLock<Vec<ToolSpec>> = OnceLock::new();
    CACHED
        .get_or_init(|| crate::minify::compress_tool_specs_aggressive(&meta_tool_specs()))
        .clone()
}

/// Executes a pinned meta-tool (`search_available_tools` or `activate_app_domain`),
/// unlocking the matched tools inside `tracker` and returning their names and metadata.
pub fn execute_meta_tool(
    name: &str,
    arguments: &Value,
    retriever: &HybridRetriever,
    tracker: &mut StickyToolTracker,
) -> Result<MetaToolOutput> {
    execute_meta_tool_with_subtools(name, arguments, retriever, None, tracker)
}

/// Executes a pinned meta-tool with an optional Tier-2 [`SubtoolIndex`].
///
/// When `search_available_tools` or `activate_app_domain` runs and `include_subtools`
/// is not `false`, matching internal subtools are returned in `subtool_matches` and
/// their `parent_tool` + `batch_tool` are automatically unlocked in `tracker`.
pub fn execute_meta_tool_with_subtools(
    name: &str,
    arguments: &Value,
    retriever: &HybridRetriever,
    subtools: Option<&SubtoolIndex>,
    tracker: &mut StickyToolTracker,
) -> Result<MetaToolOutput> {
    execute_meta_tool_with_subtools_for_servers(name, arguments, retriever, subtools, None, tracker)
}

/// Executes a pinned meta-tool with an optional Tier-2 [`SubtoolIndex`] and an optional
/// server allowlist (`allowed_servers`). When `allowed_servers` is `Some(servers)`,
/// only tools and subtools owned by those configured servers can be matched or unlocked.
pub fn execute_meta_tool_with_subtools_for_servers(
    name: &str,
    arguments: &Value,
    retriever: &HybridRetriever,
    subtools: Option<&SubtoolIndex>,
    allowed_servers: Option<&[String]>,
    tracker: &mut StickyToolTracker,
) -> Result<MetaToolOutput> {
    match name {
        META_TOOL_SEARCH => {
            let args: SearchAvailableToolsArgs =
                serde_json::from_value(arguments.clone()).map_err(|e| {
                    RouterError::InvalidMetaToolArgs {
                        tool: META_TOOL_SEARCH.to_string(),
                        detail: e.to_string(),
                    }
                })?;

            let limit = args.limit.unwrap_or(8).clamp(1, 15);
            let domains: Vec<AppDomain> = args.domain.into_iter().collect();
            let hits = retriever.search_for_servers(&args.query, &domains, allowed_servers, limit)?;
            let mut unlocked_tools = Vec::with_capacity(hits.len());
            let mut unlocked_seen = HashSet::with_capacity(hits.len() * 2);
            for h in &hits {
                if unlocked_seen.insert(h.full_name.clone()) {
                    unlocked_tools.push(h.full_name.clone());
                }
            }

            let matches: Vec<UnlockedToolSummary> = hits
                .into_iter()
                .map(|h| UnlockedToolSummary {
                    full_name: h.full_name,
                    server_id: h.server_id,
                    domain: h.domain,
                    description: h.description,
                    score: h.score,
                    is_destructive: h.is_destructive,
                })
                .collect();

            let mut subtool_matches = Vec::new();
            let mut available_subdomains = Vec::new();
            let subtools_allowed = allowed_servers.is_none_or(|srvs| !srvs.is_empty());
            let has_domain_and_subdomain = args.domain.is_some()
                && args
                    .subdomain
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty());
            let subtool_cap = if has_domain_and_subdomain {
                limit.min(12)
            } else {
                limit.min(8)
            };

            if subtools_allowed
                && let Some(sub_index) = subtools
                && args.include_subtools.unwrap_or(true)
            {
                let sub_hits = sub_index.search(
                    &args.query,
                    &SubtoolSearchOptions {
                        top_k: subtool_cap,
                        domain: args.domain,
                        domains: Vec::new(),
                        subdomain: args.subdomain.clone(),
                        servers: allowed_servers.map(|s| s.to_vec()).unwrap_or_default(),
                        strict_domain_filter: args.domain.is_some(),
                        include_destructive: true,
                    },
                );
                for hit in sub_hits {
                    if !hit.parent_tool.is_empty()
                        && unlocked_seen.insert(hit.parent_tool.clone())
                    {
                        unlocked_tools.push(hit.parent_tool.clone());
                    }
                    if let Some(ref batch) = hit.batch_tool
                        && !batch.is_empty()
                        && unlocked_seen.insert(batch.clone())
                    {
                        unlocked_tools.push(batch.clone());
                    }
                    subtool_matches.push(SubtoolMatchSummary {
                        server_id: hit.server_id,
                        domain: hit.domain,
                        subdomain: hit.subdomain,
                        subtool_id: hit.subtool_id,
                        parent_tool: hit.parent_tool,
                        batch_tool: hit.batch_tool,
                        kind: hit.kind,
                        title: hit.title,
                        description: hit.description,
                        params_compact: hit.params_compact,
                        invocation_hint: hit.invocation_hint,
                        score: hit.score,
                        is_destructive: hit.is_destructive,
                    });
                }

                if args.domain.is_some() && subtool_matches.len() < 3 {
                    available_subdomains =
                        sub_index.list_subdomains(args.domain, allowed_servers.unwrap_or(&[]));
                    available_subdomains.truncate(12);
                }
            }

            // Unlock in priority order (top Tier-1 hits retain highest `seq`, before extra subtool parent/batch tools).
            tracker.unlock_many(unlocked_tools.iter().cloned());

            let message = if unlocked_tools.is_empty() && subtool_matches.is_empty() {
                format!(
                    "No tools matched query `{}`{}{}. Try broader keywords or another domain/subdomain.",
                    args.query,
                    args.domain
                        .map(|d| format!(" in domain `{d}`"))
                        .unwrap_or_default(),
                    args.subdomain
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| format!(" (subdomain `{s}`)"))
                        .unwrap_or_default()
                )
            } else if subtool_matches.is_empty() {
                format!(
                    "Unlocked {} tool(s) for query `{}`: {}",
                    unlocked_tools.len(),
                    args.query,
                    unlocked_tools.join(", ")
                )
            } else {
                let sub_ids: Vec<&str> = subtool_matches
                    .iter()
                    .take(5)
                    .map(|s| s.subtool_id.as_str())
                    .collect();
                format!(
                    "Unlocked {} tool(s) ({}) and matched {} subtool(s) ({}) for query `{}`.",
                    unlocked_tools.len(),
                    unlocked_tools.join(", "),
                    subtool_matches.len(),
                    sub_ids.join(", "),
                    args.query
                )
            };

            let mut out = MetaToolOutput {
                unlocked_tools,
                matches,
                subtool_matches,
                available_subdomains,
                message,
            };
            enforce_meta_tool_output_budget(&mut out, MAX_META_TOOL_OUTPUT_BYTES);
            Ok(out)
        }
        META_TOOL_ACTIVATE => {
            let args: ActivateAppDomainArgs =
                serde_json::from_value(arguments.clone()).map_err(|e| {
                    RouterError::InvalidMetaToolArgs {
                        tool: META_TOOL_ACTIVATE.to_string(),
                        detail: e.to_string(),
                    }
                })?;

            let query = args.task_hint.as_deref().unwrap_or("");
            let hits = retriever.search_for_servers(query, &[args.domain], allowed_servers, 10)?;
            let mut unlocked_tools: Vec<String> = Vec::with_capacity(hits.len());
            let mut tracker_unlock_order: Vec<String> = Vec::with_capacity(hits.len() + 4);
            let mut unlocked_seen: HashSet<String> = HashSet::with_capacity(hits.len() * 2);
            for h in &hits {
                if unlocked_seen.insert(h.full_name.clone()) {
                    unlocked_tools.push(h.full_name.clone());
                    tracker_unlock_order.push(h.full_name.clone());
                }
            }

            let matches: Vec<UnlockedToolSummary> = hits
                .into_iter()
                .map(|h| UnlockedToolSummary {
                    full_name: h.full_name,
                    server_id: h.server_id,
                    domain: h.domain,
                    description: h.description,
                    score: h.score,
                    is_destructive: h.is_destructive,
                })
                .collect();

            let mut subtool_matches = Vec::new();
            let mut available_subdomains = Vec::new();
            let subtools_allowed = allowed_servers.is_none_or(|srvs| !srvs.is_empty());

            if subtools_allowed
                && let Some(sub_index) = subtools
                && args.include_subtools.unwrap_or(true)
            {
                available_subdomains =
                    sub_index.list_subdomains(Some(args.domain), allowed_servers.unwrap_or(&[]));
                available_subdomains.truncate(12);

                let sub_hits = sub_index.search(
                    query,
                    &SubtoolSearchOptions {
                        top_k: 6,
                        domain: Some(args.domain),
                        domains: Vec::new(),
                        subdomain: args.subdomain.clone(),
                        servers: allowed_servers.map(|s| s.to_vec()).unwrap_or_default(),
                        strict_domain_filter: true,
                        include_destructive: true,
                    },
                );
                for hit in sub_hits {
                    if !hit.parent_tool.is_empty()
                        && unlocked_seen.insert(hit.parent_tool.clone())
                    {
                        tracker_unlock_order.push(hit.parent_tool.clone());
                        if unlocked_tools.len() < 10 {
                            unlocked_tools.push(hit.parent_tool.clone());
                        }
                    }
                    if let Some(ref batch) = hit.batch_tool
                        && !batch.is_empty()
                        && unlocked_seen.insert(batch.clone())
                    {
                        tracker_unlock_order.push(batch.clone());
                        if unlocked_tools.len() < 10 {
                            unlocked_tools.push(batch.clone());
                        }
                    }
                    subtool_matches.push(SubtoolMatchSummary {
                        server_id: hit.server_id,
                        domain: hit.domain,
                        subdomain: hit.subdomain,
                        subtool_id: hit.subtool_id,
                        parent_tool: hit.parent_tool,
                        batch_tool: hit.batch_tool,
                        kind: hit.kind,
                        title: hit.title,
                        description: hit.description,
                        params_compact: hit.params_compact,
                        invocation_hint: hit.invocation_hint,
                        score: hit.score,
                        is_destructive: hit.is_destructive,
                    });
                }
            }

            // Unlock in priority order (top Tier-1 hits retain highest `seq` over extra subtool parent/batch tools).
            tracker.unlock_many(tracker_unlock_order);

            let message = if unlocked_tools.is_empty() && subtool_matches.is_empty() {
                format!("No indexed tools found for domain `{}`.", args.domain)
            } else if subtool_matches.is_empty() {
                format!(
                    "Activated domain `{}` ({} tool(s) unlocked): {}",
                    args.domain,
                    unlocked_tools.len(),
                    unlocked_tools.join(", ")
                )
            } else {
                let sub_ids: Vec<&str> = subtool_matches
                    .iter()
                    .take(4)
                    .map(|s| s.subtool_id.as_str())
                    .collect();
                format!(
                    "Activated domain `{}` ({} tool(s) unlocked: {}; {} sub-domain(s); top subtools: {}). Use `search_available_tools` with `domain`/`subdomain` to narrow commands.",
                    args.domain,
                    unlocked_tools.len(),
                    unlocked_tools.join(", "),
                    available_subdomains.len(),
                    sub_ids.join(", ")
                )
            };

            let mut out = MetaToolOutput {
                unlocked_tools,
                matches,
                subtool_matches,
                available_subdomains,
                message,
            };
            enforce_meta_tool_output_budget(&mut out, MAX_META_TOOL_OUTPUT_BYTES);
            Ok(out)
        }
        META_TOOL_UNLOCK_RAW => {
            let args: UnlockRawCraftToolsArgs =
                serde_json::from_value(arguments.clone()).map_err(|e| {
                    RouterError::InvalidMetaToolArgs {
                        tool: META_TOOL_UNLOCK_RAW.to_string(),
                        detail: e.to_string(),
                    }
                })?;

            let server_id = args.domain.canonical_server_id();
            tracker.unlock_escape_hatch(server_id);

            let query = args
                .task_hint
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(args.reason.as_str());
            let hits = retriever.search_for_servers(query, &[args.domain], allowed_servers, 6)?;
            let mut unlocked_tools: Vec<String> = Vec::with_capacity(hits.len());
            let mut tracker_unlock_order: Vec<String> = Vec::with_capacity(hits.len() + 4);
            let mut unlocked_seen: HashSet<String> = HashSet::with_capacity(hits.len() * 2);
            for h in &hits {
                if unlocked_seen.insert(h.full_name.clone()) {
                    unlocked_tools.push(h.full_name.clone());
                    tracker_unlock_order.push(h.full_name.clone());
                }
            }

            let matches: Vec<UnlockedToolSummary> = hits
                .into_iter()
                .map(|h| UnlockedToolSummary {
                    full_name: h.full_name,
                    server_id: h.server_id,
                    domain: h.domain,
                    description: h.description,
                    score: h.score,
                    is_destructive: h.is_destructive,
                })
                .collect();

            let mut subtool_matches = Vec::new();
            let mut available_subdomains = Vec::new();
            let subtools_allowed = allowed_servers.is_none_or(|srvs| !srvs.is_empty());

            if subtools_allowed
                && let Some(sub_index) = subtools
            {
                available_subdomains =
                    sub_index.list_subdomains(Some(args.domain), allowed_servers.unwrap_or(&[]));
                available_subdomains.truncate(12);

                let sub_hits = sub_index.search(
                    query,
                    &SubtoolSearchOptions {
                        top_k: 6,
                        domain: Some(args.domain),
                        domains: Vec::new(),
                        subdomain: None,
                        servers: allowed_servers.map(|s| s.to_vec()).unwrap_or_default(),
                        strict_domain_filter: true,
                        include_destructive: true,
                    },
                );
                for hit in sub_hits {
                    if !hit.parent_tool.is_empty()
                        && unlocked_seen.insert(hit.parent_tool.clone())
                    {
                        tracker_unlock_order.push(hit.parent_tool.clone());
                        if unlocked_tools.len() < 8 {
                            unlocked_tools.push(hit.parent_tool.clone());
                        }
                    }
                    if let Some(ref batch) = hit.batch_tool
                        && !batch.is_empty()
                        && unlocked_seen.insert(batch.clone())
                    {
                        tracker_unlock_order.push(batch.clone());
                        if unlocked_tools.len() < 8 {
                            unlocked_tools.push(batch.clone());
                        }
                    }
                    subtool_matches.push(SubtoolMatchSummary {
                        server_id: hit.server_id,
                        domain: hit.domain,
                        subdomain: hit.subdomain,
                        subtool_id: hit.subtool_id,
                        parent_tool: hit.parent_tool,
                        batch_tool: hit.batch_tool,
                        kind: hit.kind,
                        title: hit.title,
                        description: hit.description,
                        params_compact: hit.params_compact,
                        invocation_hint: hit.invocation_hint,
                        score: hit.score,
                        is_destructive: hit.is_destructive,
                    });
                }
            }

            tracker.unlock_many(tracker_unlock_order);

            let message = if unlocked_tools.is_empty() {
                format!(
                    "Unlocked Tier-3 escape hatch for domain `{}` (`{server_id}`), but no raw tools matched active servers.",
                    args.domain
                )
            } else {
                format!(
                    "Unlocked Tier-3 raw Craft tools for `{}` (reason: {}): {}",
                    args.domain,
                    args.reason.trim(),
                    unlocked_tools.join(", ")
                )
            };

            let mut out = MetaToolOutput {
                unlocked_tools,
                matches,
                subtool_matches,
                available_subdomains,
                message,
            };
            enforce_meta_tool_output_budget(&mut out, MAX_META_TOOL_OUTPUT_BYTES);
            Ok(out)
        }
        other => Err(RouterError::UnknownMetaTool(other.to_string())),
    }
}

/// Deterministically bounds a serialized [`MetaToolOutput`] JSON payload to `<= max_bytes`
/// via progressive trimming while preserving `unlocked_tools` names and `available_subdomains`.
pub fn enforce_meta_tool_output_budget(output: &mut MetaToolOutput, max_bytes: usize) {
    let fits = |out: &MetaToolOutput| -> bool {
        serde_json::to_vec(out).is_ok_and(|bytes| bytes.len() <= max_bytes)
    };

    if fits(output) {
        return;
    }

    // Step 1: Compact descriptions/hints on both `subtool_matches` and Tier-1 `matches`
    // before dropping any items so both Tier-1 and Tier-2 results survive when possible.
    for sub in &mut output.subtool_matches {
        sub.description = clip_chars(&sub.description, 80);
        sub.invocation_hint = clip_chars(&sub.invocation_hint, 80);
        sub.params_compact = clip_chars(&sub.params_compact, 60);
    }
    for m in &mut output.matches {
        m.description = clip_chars(&m.description, 100);
    }
    if fits(output) {
        return;
    }

    // Step 2: Trim trailing `subtool_matches` down to top 3, then trim trailing `matches`
    // down to top 5 (preserving all `unlocked_tools` names and `available_subdomains`).
    while output.subtool_matches.len() > 3 && !fits(output) {
        output.subtool_matches.pop();
    }
    if fits(output) {
        return;
    }

    while output.matches.len() > 5 && !fits(output) {
        output.matches.pop();
    }
    if fits(output) {
        return;
    }

    // Step 3: Drop any remaining trailing `subtool_matches` and `matches`.
    while !output.subtool_matches.is_empty() && !fits(output) {
        output.subtool_matches.pop();
    }
    if fits(output) {
        return;
    }

    while output.matches.len() > 1 && !fits(output) {
        output.matches.pop();
    }
    if !fits(output) && !output.matches.is_empty() {
        output.matches[0].description = clip_chars(&output.matches[0].description, 60);
    }
    if !fits(output) && !output.matches.is_empty() {
        output.matches.pop();
    }
    if fits(output) {
        return;
    }

    // Step 4: Trim message length progressively, and finally trim subdomain sample_ids if needed.
    for cap in [240usize, 140, 80, 32, 0] {
        output.message = if cap == 0 {
            String::new()
        } else {
            clip_chars(&output.message, cap)
        };
        if fits(output) {
            return;
        }
    }

    for sd in &mut output.available_subdomains {
        sd.sample_ids.truncate(1);
    }
    if fits(output) {
        return;
    }
    for sd in &mut output.available_subdomains {
        sd.sample_ids.clear();
    }
    while !output.available_subdomains.is_empty() && !fits(output) {
        output.available_subdomains.pop();
    }
}

fn clip_chars(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        return input.to_string();
    }
    if max_chars <= 3 {
        return input.chars().take(max_chars).collect();
    }
    let mut out: String = input.chars().take(max_chars - 3).collect();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_fixtures::build_mock_catalog;
    use crate::embedder::default_embedder;
    use crate::registry::ToolRegistry;
    use std::sync::Arc;

    #[test]
    fn meta_tool_specs_compile_under_jsonschema() {
        let specs = meta_tool_specs();
        assert_eq!(specs.len(), 3);
        assert_eq!(specs[0].name, META_TOOL_SEARCH);
        assert_eq!(specs[1].name, META_TOOL_ACTIVATE);
        assert_eq!(specs[2].name, META_TOOL_UNLOCK_RAW);

        for spec in &specs {
            let compiled = jsonschema::validator_for(&spec.input_schema);
            assert!(
                compiled.is_ok(),
                "schema for {} failed to compile: {:?}",
                spec.name,
                compiled.err()
            );
        }
    }

    #[test]
    fn unlock_raw_craft_tools_opens_escape_hatch_and_unlocks_domain_tools() {
        let embedder = default_embedder();
        let registry = Arc::new(
            ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap(),
        );
        let retriever = HybridRetriever::new(Arc::clone(&registry), embedder);
        let mut tracker = StickyToolTracker::new(5);

        assert!(!tracker.is_escape_hatch_unlocked("word"));

        let out = execute_meta_tool(
            META_TOOL_UNLOCK_RAW,
            &json!({
                "domain": "word",
                "reason": "Need tracked changes redlining",
                "task_hint": "track changes comment redline"
            }),
            &retriever,
            &mut tracker,
        )
        .unwrap();

        assert!(tracker.is_escape_hatch_unlocked("word"));
        assert!(!out.unlocked_tools.is_empty());
        assert!(out.unlocked_tools.iter().all(|t| t.starts_with("word__")));
        assert!(out.message.contains("Tier-3"));
    }

    #[test]
    fn execute_meta_tools_unlocks_into_tracker() {
        let embedder = default_embedder();
        let registry = Arc::new(
            ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap(),
        );
        let retriever = HybridRetriever::new(registry, embedder);
        let mut tracker = StickyToolTracker::new(5);

        let search_out = execute_meta_tool(
            META_TOOL_SEARCH,
            &json!({ "query": "draw polyline", "domain": "autocad", "limit": 4 }),
            &retriever,
            &mut tracker,
        )
        .unwrap();

        assert!(!search_out.unlocked_tools.is_empty());
        assert!(search_out
            .unlocked_tools
            .iter()
            .any(|t| t == "cad__draw_polyline"));
        assert!(tracker.is_active("cad__draw_polyline"));

        let act_out = execute_meta_tool(
            META_TOOL_ACTIVATE,
            &json!({ "domain": "excel", "task_hint": "write formula" }),
            &retriever,
            &mut tracker,
        )
        .unwrap();
        assert!(!act_out.unlocked_tools.is_empty());
        assert!(act_out.unlocked_tools.iter().all(|t| t.starts_with("grid__")));
    }

    #[test]
    fn execute_meta_tool_with_subtools_auto_unlocks_parent_and_batch_tools() {
        use crate::subtool_index::bundled_craft_subtools_for_servers;

        let embedder = default_embedder();
        let registry = Arc::new(
            ToolRegistry::bundled_craft_registry_for_servers(&["photo"], embedder.as_ref())
                .unwrap(),
        );
        let retriever = HybridRetriever::new(registry, embedder);
        let subtools = bundled_craft_subtools_for_servers(&["photo"]).unwrap();
        let mut tracker = StickyToolTracker::new(5);

        let out = execute_meta_tool_with_subtools(
            META_TOOL_SEARCH,
            &json!({ "query": "làm mờ gaussian blur", "domain": "photo", "limit": 3 }),
            &retriever,
            Some(&subtools),
            &mut tracker,
        )
        .unwrap();

        assert!(!out.subtool_matches.is_empty());
        assert!(tracker.is_active("photo__command_run"));
        assert!(tracker.is_active("photo__command_batch"));
        assert!(out
            .unlocked_tools
            .iter()
            .any(|t| t == "photo__command_run"));
        assert!(out
            .unlocked_tools
            .iter()
            .any(|t| t == "photo__command_batch"));

        let mut tracker_no_sub = StickyToolTracker::new(5);
        let out_no_sub = execute_meta_tool_with_subtools(
            META_TOOL_SEARCH,
            &json!({
                "query": "làm mờ gaussian blur",
                "domain": "photo",
                "limit": 3,
                "include_subtools": false
            }),
            &retriever,
            Some(&subtools),
            &mut tracker_no_sub,
        )
        .unwrap();
        assert!(out_no_sub.subtool_matches.is_empty());
    }

    #[test]
    fn meta_tools_accept_server_id_aliases_and_respect_allowed_servers() {
        use crate::validator::{PreflightValidator, ValidationOutcome};

        let embedder = default_embedder();
        let registry = Arc::new(
            ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap(),
        );
        let retriever = HybridRetriever::new(registry, embedder);
        let mut tracker = StickyToolTracker::new(5);

        let specs = meta_tool_specs();
        let activate_spec = specs.iter().find(|s| s.name == META_TOOL_ACTIVATE).unwrap();
        let search_spec = specs.iter().find(|s| s.name == META_TOOL_SEARCH).unwrap();
        let validator = PreflightValidator::new();
        for alias in ["grid", "deck", "cad", "word", "photo", "pdf", "fig", "film", "mail", "note", "vector"] {
            assert!(
                matches!(
                    validator.validate(META_TOOL_ACTIVATE, &activate_spec.input_schema, &json!({ "domain": alias })),
                    Ok(ValidationOutcome::Valid)
                ),
                "PreflightValidator rejected activate_app_domain alias `{alias}`"
            );
            assert!(
                matches!(
                    validator.validate(META_TOOL_SEARCH, &search_spec.input_schema, &json!({ "query": "test", "domain": alias })),
                    Ok(ValidationOutcome::Valid)
                ),
                "PreflightValidator rejected search_available_tools alias `{alias}`"
            );
        }

        let grid_out = execute_meta_tool(
            META_TOOL_ACTIVATE,
            &json!({ "domain": "grid", "task_hint": "sum cells" }),
            &retriever,
            &mut tracker,
        )
        .unwrap();
        assert!(!grid_out.unlocked_tools.is_empty());
        assert!(grid_out.unlocked_tools.iter().all(|t| t.starts_with("grid__")));

        let cad_search = execute_meta_tool(
            META_TOOL_SEARCH,
            &json!({ "query": "polyline", "domain": "cad", "limit": 3 }),
            &retriever,
            &mut tracker,
        )
        .unwrap();
        assert!(cad_search.unlocked_tools.iter().any(|t| t == "cad__draw_polyline"));

        let mut restricted_tracker = StickyToolTracker::new(5);
        let allowed = vec!["pdf".to_string()];
        let blocked = execute_meta_tool_with_subtools_for_servers(
            META_TOOL_ACTIVATE,
            &json!({ "domain": "grid" }),
            &retriever,
            None,
            Some(&allowed),
            &mut restricted_tracker,
        )
        .unwrap();
        assert!(blocked.unlocked_tools.is_empty());
        assert!(restricted_tracker.active_tools().is_empty());
    }

    #[test]
    fn activate_app_domain_and_search_subdomain_respect_limits_and_4kb_budget() {
        use crate::subtool_index::bundled_craft_subtools;

        let embedder = default_embedder();
        let registry =
            Arc::new(ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap());
        let retriever = HybridRetriever::new(registry, embedder);
        let subtools = bundled_craft_subtools().unwrap();
        let mut tracker = StickyToolTracker::new(15);

        // activate_app_domain surfaces available_subdomains + <= 6 subtool_matches within <= 4,000 bytes
        let act_out = execute_meta_tool_with_subtools(
            META_TOOL_ACTIVATE,
            &json!({
                "domain": "photo",
                "task_hint": "gaussian blur",
                "subdomain": "filters_effects"
            }),
            &retriever,
            Some(&subtools),
            &mut tracker,
        )
        .unwrap();
        assert!(!act_out.available_subdomains.is_empty());
        assert!(!act_out.subtool_matches.is_empty());
        assert!(act_out.subtool_matches.len() <= 6);
        assert!(act_out
            .subtool_matches
            .iter()
            .all(|s| s.subdomain == "filters_effects"));
        let act_bytes = serde_json::to_vec(&act_out).unwrap().len();
        assert!(
            act_bytes <= MAX_META_TOOL_OUTPUT_BYTES,
            "activate_app_domain output exceeded 4000 bytes: {act_bytes}"
        );

        // search_available_tools clamps limit to 15 (and allows up to 12 subtools when domain+subdomain given)
        let search_out = execute_meta_tool_with_subtools(
            META_TOOL_SEARCH,
            &json!({
                "query": "lookup function",
                "domain": "excel",
                "subdomain": "formulas_lookup_text_logic",
                "limit": 99
            }),
            &retriever,
            Some(&subtools),
            &mut tracker,
        )
        .unwrap();
        assert!(search_out.matches.len() <= 15);
        assert!(search_out.subtool_matches.len() <= 12);
        assert!(search_out
            .subtool_matches
            .iter()
            .all(|s| s.subdomain == "formulas_lookup_text_logic"));
        let search_bytes = serde_json::to_vec(&search_out).unwrap().len();
        assert!(
            search_bytes <= MAX_META_TOOL_OUTPUT_BYTES,
            "search_available_tools output exceeded 4000 bytes: {search_bytes}"
        );

        // Sparse/empty matches in a valid domain surface `available_subdomains` hints.
        let sparse_out = execute_meta_tool_with_subtools(
            META_TOOL_SEARCH,
            &json!({
                "query": "qwertyuiopasdfghjkl",
                "domain": "word",
                "limit": 5
            }),
            &retriever,
            Some(&subtools),
            &mut tracker,
        )
        .unwrap();
        assert!(sparse_out.subtool_matches.is_empty());
        assert!(!sparse_out.available_subdomains.is_empty());

        // `activate_app_domain` respects `include_subtools: false`.
        let act_no_sub = execute_meta_tool_with_subtools(
            META_TOOL_ACTIVATE,
            &json!({
                "domain": "photo",
                "include_subtools": false
            }),
            &retriever,
            Some(&subtools),
            &mut tracker,
        )
        .unwrap();
        assert!(act_no_sub.subtool_matches.is_empty());
        assert!(act_no_sub.available_subdomains.is_empty());
    }

    #[test]
    fn top_ranked_tier1_hit_retains_highest_sticky_priority_when_subtools_unlock_parent() {
        use crate::sticky::select_turn_tools;
        use crate::subtool_index::bundled_craft_subtools;

        let embedder = default_embedder();
        let registry =
            Arc::new(ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap());
        let retriever = HybridRetriever::new(Arc::clone(&registry), embedder);
        let subtools = bundled_craft_subtools().unwrap();
        let mut tracker = StickyToolTracker::new(5);

        // Turn 1: unlock CAD tools first, then advance turn.
        let _ = execute_meta_tool_with_subtools(
            META_TOOL_SEARCH,
            &json!({ "query": "draw polyline", "domain": "autocad", "limit": 4 }),
            &retriever,
            Some(&subtools),
            &mut tracker,
        )
        .unwrap();
        tracker.advance_turn();

        // Turn 2: activate Excel domain with a formula/range task hint so both Tier-1 hits
        // (e.g. grid__write_range) and Tier-2 subtools (grid__evaluate_formula) are unlocked.
        let act_out = execute_meta_tool_with_subtools(
            META_TOOL_ACTIVATE,
            &json!({ "domain": "excel", "task_hint": "write range formula" }),
            &retriever,
            Some(&subtools),
            &mut tracker,
        )
        .unwrap();
        assert!(!act_out.unlocked_tools.is_empty());
        let top1_tier1 = act_out.matches[0].full_name.clone();

        // Top-1 Tier-1 hit must be ranked #1 in tracker.active_tools() (highest seq),
        // ahead of lower-ranked hits and extra parent_tool unlocks, so it survives a 12-tool cap.
        let active = tracker.active_tools();
        assert_eq!(active[0], top1_tier1);
        tracker.advance_turn();
        let turn_sel = select_turn_tools(&registry, &retriever, &tracker, "continue", None, 12)
            .unwrap();
        assert!(
            turn_sel.tools.iter().any(|t| t.name == top1_tier1),
            "expected #1 unlocked Tier-1 tool `{top1_tier1}` to survive 12-tool cap, got {:?}",
            turn_sel.tools.iter().map(|t| &t.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn progressive_truncation_enforces_4000_byte_budget_while_keeping_unlocked_tools() {
        let mut huge = MetaToolOutput {
            unlocked_tools: (0..12).map(|i| format!("photo__tool_{i}")).collect(),
            matches: (0..15)
                .map(|i| UnlockedToolSummary {
                    full_name: format!("photo__tool_{i}"),
                    server_id: "photo".to_string(),
                    domain: Some(AppDomain::Photo),
                    description: "A".repeat(400),
                    score: 1.0,
                    is_destructive: false,
                })
                .collect(),
            subtool_matches: (0..12)
                .map(|i| SubtoolMatchSummary {
                    server_id: "photo".to_string(),
                    domain: Some(AppDomain::Photo),
                    subdomain: "filters_effects".to_string(),
                    subtool_id: format!("filter.cmd_{i}"),
                    parent_tool: "photo__command_run".to_string(),
                    batch_tool: Some("photo__command_batch".to_string()),
                    kind: SubtoolKind::Command,
                    title: format!("Filter {i}"),
                    description: "B".repeat(300),
                    params_compact: "C".repeat(200),
                    invocation_hint: "D".repeat(250),
                    score: 1.0,
                    is_destructive: false,
                })
                .collect(),
            available_subdomains: vec![SubdomainSummary {
                subdomain: "filters_effects".to_string(),
                count: 155,
                sample_ids: vec!["filter.gaussianBlur".to_string()],
            }],
            message: "E".repeat(600),
        };

        enforce_meta_tool_output_budget(&mut huge, MAX_META_TOOL_OUTPUT_BYTES);
        let serialized_len = serde_json::to_vec(&huge).unwrap().len();
        assert!(serialized_len <= MAX_META_TOOL_OUTPUT_BYTES);
        assert_eq!(huge.unlocked_tools.len(), 12);
        assert!(!huge.available_subdomains.is_empty());
    }
}
