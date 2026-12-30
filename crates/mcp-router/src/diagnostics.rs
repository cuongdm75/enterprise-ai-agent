//! Routing diagnostics for inspecting HybridRetriever scores, matched terms,
//! vague tool descriptions, and cross-domain keyword collisions.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::domain::AppDomain;
use crate::embedder::{fold_vietnamese_ascii, tokenize_folded};
use crate::error::Result;
use crate::retriever::{
    HybridRetriever, RetrieveOptions, RoutingConfidence, assess_routing_confidence,
};
use crate::subtool_index::{SubtoolIndex, SubtoolKind, SubtoolSearchOptions};

const VAGUE_DESCRIPTION_MIN_CHARS: usize = 24;
const NEAR_TIE_SCORE_DIFF: f32 = 0.03;

/// Diagnostic row for a single retrieved tool in [`RoutingDiagnosticReport`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingDiagnosticRow {
    /// 1-based rank in the returned top-K list.
    pub rank: usize,
    /// Namespaced tool identifier (`<server_id>__<raw_name>`).
    pub full_name: String,
    /// Owning MCP server ID.
    pub server_id: String,
    /// Unprefixed MCP tool name.
    pub raw_name: String,
    /// Classified application domain, if any.
    pub domain: Option<AppDomain>,
    /// Semantic cosine similarity score component.
    pub semantic_score: f32,
    /// Normalized BM25 lexical + exact match component.
    pub keyword_score: f32,
    /// Domain/core bonus added on top of `0.7 * semantic_score + 0.3 * keyword_score`.
    pub domain_bonus: f32,
    /// Final combined ranking score.
    pub total_score: f32,
    /// Whether the tool is marked core in its domain.
    pub is_core: bool,
    /// Whether the tool is marked destructive.
    pub is_destructive: bool,
    /// Cleaned/patched tool description.
    pub description: String,
    /// Query tokens matched against the entry's tags, raw name, or full name.
    pub matched_terms: Vec<String>,
    /// Per-tool diagnostic warnings (e.g. vague description or cross-domain collision).
    pub warnings: Vec<String>,
}

/// Per-app installation & indexing diagnostic row for Phase 5 `diagnose-routing`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppStatusDiagnostic {
    /// Application / server identifier (e.g. `"word"`, `"grid"`, `"craft-anything"`).
    pub app_name: String,
    /// Two-tier hierarchical domain scope (e.g. `"office.spreadsheet"`, `"re.craft_anything"`).
    pub domain_scope: String,
    /// Current lifecycle status (`"active"`, `"missing"`, `"dormant"`).
    pub status: String,
    /// Batch transport strategy (`"stdin"`, `"temp_file"`, `"serve"`, `"multi_cmd"`, `"none"`).
    pub batch_transport: String,
    /// Number of indexed CLI commands for this app.
    pub cli_commands: usize,
    /// Number of indexed MCP tools for this app.
    pub mcp_tools: usize,
}

/// Aggregated routing telemetry metrics for a single hierarchical domain scope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DomainRoutingTelemetryRow {
    /// Two-tier hierarchical domain scope (e.g. `"office.spreadsheet"`).
    pub domain_scope: String,
    /// Total calls routed via CLI direct/batch execution.
    pub cli_calls: u64,
    /// Total calls routed via stateful MCP execution.
    pub mcp_calls: u64,
    /// Total calls that fell back across tiers or backends.
    pub fallback_calls: u64,
    /// Fraction of calls served by CLI in `[0.0, 1.0]`.
    pub cli_ratio: f64,
    /// Average routing + execution latency in milliseconds.
    pub avg_latency_ms: f64,
    /// Estimated prompt tokens saved by CLI / schema compression / fast-path routing.
    pub est_tokens_saved: u64,
}

/// Complete Phase 5 hybrid CLI/MCP routing diagnostic & telemetry report.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HybridRoutingReport {
    /// Per-app status, batch transport, and indexed CLI/MCP tool counts.
    pub apps: Vec<AppStatusDiagnostic>,
    /// Per-domain routing telemetry breakdown.
    pub domains: Vec<DomainRoutingTelemetryRow>,
    /// Total CLI calls across all domains.
    pub total_cli_calls: u64,
    /// Total MCP calls across all domains.
    pub total_mcp_calls: u64,
    /// Total fallback calls across all domains.
    pub total_fallback_calls: u64,
    /// Overall CLI ratio (`total_cli_calls / (total_cli_calls + total_mcp_calls)`), `0.0` when 0 calls.
    pub overall_cli_ratio: f64,
    /// Total estimated tokens saved across all domains.
    pub total_est_tokens_saved: u64,
}

impl HybridRoutingReport {
    /// Constructs a [`HybridRoutingReport`] from `apps` and `domains`, automatically
    /// aggregating `total_cli_calls`, `total_mcp_calls`, `total_fallback_calls`,
    /// `overall_cli_ratio`, and `total_est_tokens_saved`.
    pub fn from_rows(
        apps: Vec<AppStatusDiagnostic>,
        domains: Vec<DomainRoutingTelemetryRow>,
    ) -> Self {
        let mut total_cli_calls = 0u64;
        let mut total_mcp_calls = 0u64;
        let mut total_fallback_calls = 0u64;
        let mut total_est_tokens_saved = 0u64;

        for row in &domains {
            total_cli_calls = total_cli_calls.saturating_add(row.cli_calls);
            total_mcp_calls = total_mcp_calls.saturating_add(row.mcp_calls);
            total_fallback_calls = total_fallback_calls.saturating_add(row.fallback_calls);
            total_est_tokens_saved = total_est_tokens_saved.saturating_add(row.est_tokens_saved);
        }

        let total_exec = total_cli_calls.saturating_add(total_mcp_calls);
        let overall_cli_ratio = if total_exec == 0 {
            0.0
        } else {
            total_cli_calls as f64 / total_exec as f64
        };

        Self {
            apps,
            domains,
            total_cli_calls,
            total_mcp_calls,
            total_fallback_calls,
            overall_cli_ratio,
            total_est_tokens_saved,
        }
    }
}

/// Complete routing diagnostic output for a single query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutingDiagnosticReport {
    /// Input query string.
    pub query: String,
    /// Domains inferred automatically from `query`.
    pub inferred_domains: Vec<AppDomain>,
    /// Explicit domain filter passed to [`diagnose_routing`], if any.
    pub filter_domain: Option<AppDomain>,
    /// Total tools in the underlying [`crate::registry::ToolRegistry`].
    pub index_total_tools: usize,
    /// Identifier of the embedder stored in the registry.
    pub embedder_id: String,
    /// Query execution latency in microseconds.
    pub latency_us: u128,
    /// Requested top-K limit.
    pub top_k: usize,
    /// Ranked diagnostic rows.
    pub rows: Vec<RoutingDiagnosticRow>,
    /// Cross-domain near-tie or keyword collision warnings across `rows`.
    pub overlap_warnings: Vec<String>,
    /// True when no domain was inferred and top retrieval hits are weak or cross-domain tied.
    #[serde(default)]
    pub low_confidence: bool,
    /// Optional Phase 5 hybrid CLI/MCP app status & routing telemetry report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hybrid_report: Option<HybridRoutingReport>,
}

impl RoutingDiagnosticReport {
    /// Attaches a [`HybridRoutingReport`] to this diagnostic report.
    pub fn with_hybrid_report(mut self, report: HybridRoutingReport) -> Self {
        self.hybrid_report = Some(report);
        self
    }
}

/// Runs [`HybridRetriever::search_with_options`] and produces a [`RoutingDiagnosticReport`]
/// with score breakdowns, matched terms, vague-description warnings, and cross-domain
/// collision detection.
pub fn diagnose_routing(
    retriever: &HybridRetriever,
    query: &str,
    domain: Option<AppDomain>,
    top_k: usize,
) -> Result<RoutingDiagnosticReport> {
    let trimmed_query = query.trim();
    let inferred_domains = if !trimmed_query.is_empty() {
        AppDomain::infer_from_query(trimmed_query)
    } else {
        Vec::new()
    };

    let options = RetrieveOptions {
        top_k,
        domain,
        strict_domain_filter: domain.is_some(),
        include_destructive: true,
    };

    let start = Instant::now();
    let hits = retriever.search_with_options(query, &options)?;
    let latency_us = start.elapsed().as_micros();

    let query_tokens = unique_query_tokens(trimmed_query);
    let registry = retriever.registry();

    let low_confidence = domain.is_none()
        && assess_routing_confidence(&inferred_domains, &hits) == RoutingConfidence::Low;

    let mut rows = Vec::with_capacity(hits.len());
    for (idx, hit) in hits.into_iter().enumerate() {
        let domain_bonus =
            (hit.score - (0.7 * hit.cosine_score + 0.3 * hit.bm25_score)).max(0.0);

        let matched_terms = registry
            .entries
            .get(hit.index)
            .map(|entry| extract_matched_terms(&query_tokens, entry))
            .unwrap_or_default();

        let mut warnings = Vec::new();
        let trimmed_desc = hit.description.trim();
        if trimmed_desc.starts_with("Execute `") {
            warnings.push("vague description: generic placeholder".to_string());
        } else if trimmed_desc.chars().count() < VAGUE_DESCRIPTION_MIN_CHARS {
            warnings.push(format!(
                "vague description: too short ({} chars < {VAGUE_DESCRIPTION_MIN_CHARS})",
                trimmed_desc.chars().count()
            ));
        }

        rows.push(RoutingDiagnosticRow {
            rank: idx + 1,
            full_name: hit.full_name,
            server_id: hit.server_id,
            raw_name: hit.raw_name,
            domain: hit.domain,
            semantic_score: hit.cosine_score,
            keyword_score: hit.bm25_score,
            domain_bonus,
            total_score: hit.score,
            is_core: hit.is_core,
            is_destructive: hit.is_destructive,
            description: hit.description,
            matched_terms,
            warnings,
        });
    }

    let overlap_warnings = detect_cross_domain_collisions(&mut rows);

    Ok(RoutingDiagnosticReport {
        query: query.to_string(),
        inferred_domains,
        filter_domain: domain,
        index_total_tools: registry.len(),
        embedder_id: registry.embedder_id.clone(),
        latency_us,
        top_k,
        rows,
        overlap_warnings,
        low_confidence,
        hybrid_report: None,
    })
}

/// Formats a [`RoutingDiagnosticReport`] into a clean aligned table with summary
/// and overlap warnings footer.
pub fn format_diagnostic_table(report: &RoutingDiagnosticReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Query: {:?}", report.query);

    let inferred_str = if report.inferred_domains.is_empty() {
        "none".to_string()
    } else {
        report
            .inferred_domains
            .iter()
            .map(|d| d.canonical_name())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let filter_str = report
        .filter_domain
        .map_or("none", AppDomain::canonical_name);
    let _ = writeln!(
        out,
        "Filter domain: {filter_str} | Inferred domains: {inferred_str} | Low confidence: {} | Embedder: {} | Index tools: {} | Top-K: {} | Latency: {} us",
        report.low_confidence, report.embedder_id, report.index_total_tools, report.top_k, report.latency_us
    );

    let rank_header = "#";
    let tool_header = "Tool";
    let domain_header = "Domain";
    let sem_header = "semantic_score";
    let kw_header = "keyword_score";
    let total_header = "total_score";
    let flags_header = "Flags/Warnings";

    let mut rank_w = rank_header.len();
    let mut tool_w = tool_header.len();
    let mut domain_w = domain_header.len();
    let sem_w = sem_header.len();
    let kw_w = kw_header.len();
    let total_w = total_header.len();

    let formatted_rows: Vec<(String, String, String, String, String, String, String)> = report
        .rows
        .iter()
        .map(|row| {
            let rank_s = row.rank.to_string();
            let domain_s = row
                .domain
                .map_or_else(|| "-".to_string(), |d| d.canonical_name().to_string());
            let sem_s = format!("{:.4}", row.semantic_score);
            let kw_s = format!("{:.4}", row.keyword_score);
            let total_s = format!("{:.4}", row.total_score);
            let flags_s = format_row_flags(row);

            rank_w = rank_w.max(rank_s.len());
            tool_w = tool_w.max(row.full_name.len());
            domain_w = domain_w.max(domain_s.len());

            (
                rank_s,
                row.full_name.clone(),
                domain_s,
                sem_s,
                kw_s,
                total_s,
                flags_s,
            )
        })
        .collect();

    let _ = writeln!(
        out,
        "{:<rank_w$} | {:<tool_w$} | {:<domain_w$} | {:>sem_w$} | {:>kw_w$} | {:>total_w$} | {}",
        rank_header,
        tool_header,
        domain_header,
        sem_header,
        kw_header,
        total_header,
        flags_header
    );
    let _ = writeln!(
        out,
        "{}-+-{}-+-{}-+-{}-+-{}-+-{}-+-{}",
        "-".repeat(rank_w),
        "-".repeat(tool_w),
        "-".repeat(domain_w),
        "-".repeat(sem_w),
        "-".repeat(kw_w),
        "-".repeat(total_w),
        "-".repeat(flags_header.len())
    );

    if formatted_rows.is_empty() {
        let _ = writeln!(out, "(no matching tools)");
    } else {
        for (rank_s, tool_s, domain_s, sem_s, kw_s, total_s, flags_s) in &formatted_rows {
            let _ = writeln!(
                out,
                "{:<rank_w$} | {:<tool_w$} | {:<domain_w$} | {:>sem_w$} | {:>kw_w$} | {:>total_w$} | {}",
                rank_s, tool_s, domain_s, sem_s, kw_s, total_s, flags_s
            );
        }
    }

    let _ = writeln!(
        out,
        "Summary: returned {} of {} indexed tools in {} us.",
        report.rows.len(),
        report.index_total_tools,
        report.latency_us
    );

    if !report.overlap_warnings.is_empty() {
        let _ = writeln!(out, "Overlap Warnings ({}):", report.overlap_warnings.len());
        for w in &report.overlap_warnings {
            let _ = writeln!(out, "  - {w}");
        }
    }

    if let Some(ref hybrid) = report.hybrid_report {
        let _ = writeln!(out);
        out.push_str(&format_hybrid_routing_report(hybrid));
    }

    out
}

/// Formats a [`HybridRoutingReport`] into a clean human-readable multi-section table
/// covering installed app status, per-domain CLI/MCP routing telemetry, and aggregate totals.
pub fn format_hybrid_routing_report(report: &HybridRoutingReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Hybrid Routing Diagnostics");
    let _ = writeln!(out, "==========================");

    // Section 1: Installed Apps Status
    let _ = writeln!(out, "Installed Apps ({}):", report.apps.len());
    let app_h = "App";
    let scope_h = "Domain Scope";
    let status_h = "Status";
    let transport_h = "Batch Transport";
    let cli_h = "CLI Cmds";
    let mcp_h = "MCP Tools";

    let mut app_w = app_h.len();
    let mut scope_w = scope_h.len();
    let mut status_w = status_h.len();
    let mut transport_w = transport_h.len();
    let mut cli_w = cli_h.len();
    let mut mcp_w = mcp_h.len();

    let app_rows: Vec<(String, String, String, String, String, String)> = report
        .apps
        .iter()
        .map(|a| {
            let cli_s = a.cli_commands.to_string();
            let mcp_s = a.mcp_tools.to_string();
            app_w = app_w.max(a.app_name.len());
            scope_w = scope_w.max(a.domain_scope.len());
            status_w = status_w.max(a.status.len());
            transport_w = transport_w.max(a.batch_transport.len());
            cli_w = cli_w.max(cli_s.len());
            mcp_w = mcp_w.max(mcp_s.len());
            (
                a.app_name.clone(),
                a.domain_scope.clone(),
                a.status.clone(),
                a.batch_transport.clone(),
                cli_s,
                mcp_s,
            )
        })
        .collect();

    let _ = writeln!(
        out,
        "{:<app_w$} | {:<scope_w$} | {:<status_w$} | {:<transport_w$} | {:>cli_w$} | {:>mcp_w$}",
        app_h, scope_h, status_h, transport_h, cli_h, mcp_h
    );
    let _ = writeln!(
        out,
        "{}-+-{}-+-{}-+-{}-+-{}-+-{}",
        "-".repeat(app_w),
        "-".repeat(scope_w),
        "-".repeat(status_w),
        "-".repeat(transport_w),
        "-".repeat(cli_w),
        "-".repeat(mcp_w)
    );
    if app_rows.is_empty() {
        let _ = writeln!(out, "(no indexed apps)");
    } else {
        for (app_s, sc_s, st_s, tr_s, c_s, m_s) in &app_rows {
            let _ = writeln!(
                out,
                "{:<app_w$} | {:<scope_w$} | {:<status_w$} | {:<transport_w$} | {:>cli_w$} | {:>mcp_w$}",
                app_s, sc_s, st_s, tr_s, c_s, m_s
            );
        }
    }

    // Section 2: Per-Domain Routing Telemetry
    let _ = writeln!(out);
    let _ = writeln!(out, "Domain Routing Telemetry ({}):", report.domains.len());
    let d_scope_h = "Domain Scope";
    let d_cli_h = "CLI";
    let d_mcp_h = "MCP";
    let d_fb_h = "Fallback";
    let d_ratio_h = "CLI Ratio";
    let d_lat_h = "Avg Latency";
    let d_tok_h = "Est Tokens Saved";

    let mut d_scope_w = d_scope_h.len();
    let mut d_cli_w = d_cli_h.len();
    let mut d_mcp_w = d_mcp_h.len();
    let mut d_fb_w = d_fb_h.len();
    let mut d_ratio_w = d_ratio_h.len();
    let mut d_lat_w = d_lat_h.len();
    let mut d_tok_w = d_tok_h.len();

    let dom_rows: Vec<(String, String, String, String, String, String, String)> = report
        .domains
        .iter()
        .map(|d| {
            let cli_s = d.cli_calls.to_string();
            let mcp_s = d.mcp_calls.to_string();
            let fb_s = d.fallback_calls.to_string();
            let ratio_s = format!("{:.1}%", d.cli_ratio * 100.0);
            let lat_s = format!("{:.1} ms", d.avg_latency_ms);
            let tok_s = d.est_tokens_saved.to_string();

            d_scope_w = d_scope_w.max(d.domain_scope.len());
            d_cli_w = d_cli_w.max(cli_s.len());
            d_mcp_w = d_mcp_w.max(mcp_s.len());
            d_fb_w = d_fb_w.max(fb_s.len());
            d_ratio_w = d_ratio_w.max(ratio_s.len());
            d_lat_w = d_lat_w.max(lat_s.len());
            d_tok_w = d_tok_w.max(tok_s.len());

            (
                d.domain_scope.clone(),
                cli_s,
                mcp_s,
                fb_s,
                ratio_s,
                lat_s,
                tok_s,
            )
        })
        .collect();

    let _ = writeln!(
        out,
        "{:<d_scope_w$} | {:>d_cli_w$} | {:>d_mcp_w$} | {:>d_fb_w$} | {:>d_ratio_w$} | {:>d_lat_w$} | {:>d_tok_w$}",
        d_scope_h, d_cli_h, d_mcp_h, d_fb_h, d_ratio_h, d_lat_h, d_tok_h
    );
    let _ = writeln!(
        out,
        "{}-+-{}-+-{}-+-{}-+-{}-+-{}-+-{}",
        "-".repeat(d_scope_w),
        "-".repeat(d_cli_w),
        "-".repeat(d_mcp_w),
        "-".repeat(d_fb_w),
        "-".repeat(d_ratio_w),
        "-".repeat(d_lat_w),
        "-".repeat(d_tok_w)
    );
    if dom_rows.is_empty() {
        let _ = writeln!(out, "(no routing telemetry recorded)");
    } else {
        for (sc_s, c_s, m_s, f_s, r_s, l_s, t_s) in &dom_rows {
            let _ = writeln!(
                out,
                "{:<d_scope_w$} | {:>d_cli_w$} | {:>d_mcp_w$} | {:>d_fb_w$} | {:>d_ratio_w$} | {:>d_lat_w$} | {:>d_tok_w$}",
                sc_s, c_s, m_s, f_s, r_s, l_s, t_s
            );
        }
    }

    let _ = writeln!(
        out,
        "Totals: CLI={} | MCP={} | Fallback={} | Overall CLI Ratio={:.1}% | Est Tokens Saved={}",
        report.total_cli_calls,
        report.total_mcp_calls,
        report.total_fallback_calls,
        report.overall_cli_ratio * 100.0,
        report.total_est_tokens_saved
    );

    out
}

/// Diagnostic row for a single matched Tier-2 subtool in [`SubtoolDiagnosticReport`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtoolDiagnosticRow {
    pub rank: usize,
    pub server_id: String,
    pub domain: Option<AppDomain>,
    #[serde(default)]
    pub subdomain: String,
    pub subtool_id: String,
    pub parent_tool: String,
    pub batch_tool: Option<String>,
    pub kind: SubtoolKind,
    pub title: String,
    pub params_compact: String,
    pub score: f32,
    pub is_destructive: bool,
}

/// Complete Tier-2 subtool diagnostic output for a single query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtoolDiagnosticReport {
    pub query: String,
    pub inferred_domains: Vec<AppDomain>,
    pub filter_domain: Option<AppDomain>,
    pub index_total_subtools: usize,
    pub latency_us: u128,
    pub top_k: usize,
    pub rows: Vec<SubtoolDiagnosticRow>,
}

/// Runs [`SubtoolIndex::search`] and returns a [`SubtoolDiagnosticReport`] with microsecond timing.
pub fn diagnose_subtools(
    index: &SubtoolIndex,
    query: &str,
    domain: Option<AppDomain>,
    top_k: usize,
) -> SubtoolDiagnosticReport {
    let trimmed_query = query.trim();
    let inferred_domains = if !trimmed_query.is_empty() {
        AppDomain::infer_from_query(trimmed_query)
    } else {
        Vec::new()
    };

    let options = SubtoolSearchOptions {
        top_k,
        domain,
        domains: Vec::new(),
        subdomain: None,
        servers: Vec::new(),
        strict_domain_filter: domain.is_some(),
        include_destructive: true,
    };

    let start = Instant::now();
    let hits = index.search(query, &options);
    let latency_us = start.elapsed().as_micros();

    let rows = hits
        .into_iter()
        .enumerate()
        .map(|(idx, hit)| SubtoolDiagnosticRow {
            rank: idx + 1,
            server_id: hit.server_id,
            domain: hit.domain,
            subdomain: hit.subdomain,
            subtool_id: hit.subtool_id,
            parent_tool: hit.parent_tool,
            batch_tool: hit.batch_tool,
            kind: hit.kind,
            title: hit.title,
            params_compact: hit.params_compact,
            score: hit.score,
            is_destructive: hit.is_destructive,
        })
        .collect();

    SubtoolDiagnosticReport {
        query: query.to_string(),
        inferred_domains,
        filter_domain: domain,
        index_total_subtools: index.len(),
        latency_us,
        top_k,
        rows,
    }
}

/// Formats a [`SubtoolDiagnosticReport`] into a clean aligned table with latency summary.
pub fn format_subtool_diagnostic_table(report: &SubtoolDiagnosticReport) -> String {
    let mut out = String::new();
    let filter_str = report
        .filter_domain
        .map_or("none", AppDomain::canonical_name);
    let _ = writeln!(
        out,
        "Subtools Query: {:?} | Filter domain: {filter_str} | Indexed subtools: {} | Top-K: {} | Latency: {} us",
        report.query, report.index_total_subtools, report.top_k, report.latency_us
    );

    let rank_h = "#";
    let server_h = "Server";
    let subdomain_h = "Subdomain";
    let id_h = "Subtool ID";
    let kind_h = "Kind";
    let parent_h = "Parent Tool";
    let score_h = "Score";

    let mut rank_w = rank_h.len();
    let mut server_w = server_h.len();
    let mut subdomain_w = subdomain_h.len();
    let mut id_w = id_h.len();
    let mut kind_w = kind_h.len();
    let mut parent_w = parent_h.len();
    let score_w = score_h.len().max(7);

    let formatted: Vec<(String, String, String, String, String, String, String)> = report
        .rows
        .iter()
        .map(|r| {
            let rank_s = r.rank.to_string();
            let sub_s = if r.subdomain.is_empty() {
                "-".to_string()
            } else {
                r.subdomain.clone()
            };
            let kind_s = r.kind.as_str().to_string();
            let score_s = format!("{:.4}", r.score);
            rank_w = rank_w.max(rank_s.len());
            server_w = server_w.max(r.server_id.len());
            subdomain_w = subdomain_w.max(sub_s.len());
            id_w = id_w.max(r.subtool_id.len());
            kind_w = kind_w.max(kind_s.len());
            parent_w = parent_w.max(r.parent_tool.len());
            (
                rank_s,
                r.server_id.clone(),
                sub_s,
                r.subtool_id.clone(),
                kind_s,
                r.parent_tool.clone(),
                score_s,
            )
        })
        .collect();

    let _ = writeln!(
        out,
        "{:<rank_w$} | {:<server_w$} | {:<subdomain_w$} | {:<id_w$} | {:<kind_w$} | {:<parent_w$} | {:>score_w$}",
        rank_h, server_h, subdomain_h, id_h, kind_h, parent_h, score_h
    );
    let _ = writeln!(
        out,
        "{}-+-{}-+-{}-+-{}-+-{}-+-{}-+-{}",
        "-".repeat(rank_w),
        "-".repeat(server_w),
        "-".repeat(subdomain_w),
        "-".repeat(id_w),
        "-".repeat(kind_w),
        "-".repeat(parent_w),
        "-".repeat(score_w)
    );

    if formatted.is_empty() {
        let _ = writeln!(out, "(no matching subtools)");
    } else {
        for (rank_s, server_s, sub_s, id_s, kind_s, parent_s, score_s) in &formatted {
            let _ = writeln!(
                out,
                "{:<rank_w$} | {:<server_w$} | {:<subdomain_w$} | {:<id_w$} | {:<kind_w$} | {:<parent_w$} | {:>score_w$}",
                rank_s, server_s, sub_s, id_s, kind_s, parent_s, score_s
            );
        }
    }

    let _ = writeln!(
        out,
        "Subtool Summary: returned {} of {} indexed subtools in {} us.",
        report.rows.len(),
        report.index_total_subtools,
        report.latency_us
    );
    out
}

fn format_row_flags(row: &RoutingDiagnosticRow) -> String {
    let mut parts = Vec::new();
    if row.is_core {
        parts.push("CORE".to_string());
    }
    if row.is_destructive {
        parts.push("DESTRUCTIVE".to_string());
    }
    if row.domain_bonus > 0.0005 {
        parts.push(format!("bonus:+{:.2}", row.domain_bonus));
    }
    if !row.matched_terms.is_empty() {
        parts.push(format!("matched:[{}]", row.matched_terms.join(",")));
    }
    for w in &row.warnings {
        parts.push(format!("WARN:{w}"));
    }
    if parts.is_empty() {
        "-".to_string()
    } else {
        parts.join(" ")
    }
}

fn unique_query_tokens(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tok in tokenize_folded(query) {
        if seen.insert(tok.clone()) {
            out.push(tok);
        }
    }
    out
}

fn extract_matched_terms(
    query_tokens: &[String],
    entry: &crate::registry::ToolIndexEntry,
) -> Vec<String> {
    if query_tokens.is_empty() {
        return Vec::new();
    }

    let mut entry_tokens = HashSet::new();
    for tok in tokenize_folded(&entry.full_name) {
        entry_tokens.insert(tok);
    }
    for tok in tokenize_folded(&entry.raw_name) {
        entry_tokens.insert(tok);
    }
    for tag in &entry.tags {
        let folded = fold_vietnamese_ascii(tag).to_ascii_lowercase();
        if !folded.is_empty() {
            entry_tokens.insert(folded);
        }
        for tok in tokenize_folded(tag) {
            entry_tokens.insert(tok);
        }
    }

    query_tokens
        .iter()
        .filter(|tok| entry_tokens.contains(*tok))
        .cloned()
        .collect()
}

fn detect_cross_domain_collisions(rows: &mut [RoutingDiagnosticRow]) -> Vec<String> {
    let mut overlap_warnings = Vec::new();
    let mut row_warnings: Vec<Vec<String>> = vec![Vec::new(); rows.len()];

    for i in 0..rows.len() {
        for j in (i + 1)..rows.len() {
            let different_domain = match (rows[i].domain, rows[j].domain) {
                (Some(d1), Some(d2)) => d1 != d2,
                (None, None) => rows[i].server_id != rows[j].server_id,
                _ => true,
            };
            if !different_domain {
                continue;
            }

            let score_diff = (rows[i].total_score - rows[j].total_score).abs();
            let shared_terms: Vec<&str> = rows[i]
                .matched_terms
                .iter()
                .filter(|t| rows[j].matched_terms.iter().any(|u| u == *t))
                .map(String::as_str)
                .collect();

            let near_tie = score_diff < NEAR_TIE_SCORE_DIFF
                && rows[j].total_score > 0.0
                && (rows[i].rank <= 5 || rows[j].total_score >= 0.10 || !shared_terms.is_empty());
            let high_overlap = shared_terms.len() >= 2
                || (!shared_terms.is_empty()
                    && rows[i].keyword_score >= 0.15
                    && rows[j].keyword_score >= 0.15);

            if near_tie || high_overlap {
                let d1 = rows[i]
                    .domain
                    .map(AppDomain::canonical_name)
                    .unwrap_or(rows[i].server_id.as_str());
                let d2 = rows[j]
                    .domain
                    .map(AppDomain::canonical_name)
                    .unwrap_or(rows[j].server_id.as_str());
                let terms_str = if shared_terms.is_empty() {
                    "none".to_string()
                } else {
                    shared_terms.join(", ")
                };
                overlap_warnings.push(format!(
                    "#{} {} ({d1}, total={:.4}) vs #{} {} ({d2}, total={:.4}): diff={:.4}, shared_terms=[{terms_str}]",
                    rows[i].rank,
                    rows[i].full_name,
                    rows[i].total_score,
                    rows[j].rank,
                    rows[j].full_name,
                    rows[j].total_score,
                    score_diff,
                ));

                let warn_i = format!("cross-domain collision with {}", rows[j].full_name);
                if !row_warnings[i].contains(&warn_i) {
                    row_warnings[i].push(warn_i);
                }
                let warn_j = format!("cross-domain collision with {}", rows[i].full_name);
                if !row_warnings[j].contains(&warn_j) {
                    row_warnings[j].push(warn_j);
                }
            }
        }
    }

    for (row, extra) in rows.iter_mut().zip(row_warnings) {
        for w in extra {
            if !row.warnings.contains(&w) {
                row.warnings.push(w);
            }
        }
    }

    overlap_warnings
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agent_mcp::McpToolInfo;
    use serde_json::json;

    use super::*;
    use crate::catalog_fixtures::build_mock_catalog;
    use crate::embedder::default_embedder;
    use crate::registry::ToolRegistry;

    #[test]
    fn diagnose_routing_top_15_english_and_vietnamese_score_invariants() {
        let embedder = default_embedder();
        let registry = Arc::new(
            ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap(),
        );
        let retriever = HybridRetriever::new(registry, embedder);

        for query in [
            "write range values and sum formula in excel spreadsheet",
            "tính tổng vùng ô bảng tính excel write_range",
        ] {
            let report = diagnose_routing(&retriever, query, None, 15).unwrap();
            assert_eq!(report.top_k, 15);
            assert_eq!(report.rows.len(), 15);
            assert!(report.index_total_tools >= 120);
            assert_eq!(report.embedder_id, retriever.registry().embedder_id);

            for (i, row) in report.rows.iter().enumerate() {
                assert_eq!(row.rank, i + 1);
                assert!(row.semantic_score >= 0.0);
                assert!(row.keyword_score >= 0.0);
                assert!(row.domain_bonus >= 0.0);
                let expected = 0.7 * row.semantic_score + 0.3 * row.keyword_score + row.domain_bonus;
                assert!(
                    (row.total_score - expected).abs() < 1e-4,
                    "score invariant mismatch for {}: total={} expected={}",
                    row.full_name,
                    row.total_score,
                    expected
                );
                if i > 0 {
                    assert!(report.rows[i - 1].total_score >= row.total_score);
                }
            }

            let table = format_diagnostic_table(&report);
            assert!(table.contains("#"));
            assert!(table.contains("Tool"));
            assert!(table.contains("Domain"));
            assert!(table.contains("semantic_score"));
            assert!(table.contains("keyword_score"));
            assert!(table.contains("total_score"));
            assert!(table.contains("Flags/Warnings"));
            assert!(table.contains("Summary:"));
        }
    }

    #[test]
    fn diagnose_routing_flags_vague_descriptions_and_cross_domain_collisions() {
        let embedder = default_embedder();
        let tools = vec![
            (
                "word".to_string(),
                McpToolInfo {
                    name: "export_report".to_string(),
                    description: "".to_string(), // becomes "Execute `export_report` on `word` MCP server."
                    input_schema: json!({
                        "type": "object",
                        "properties": { "path": { "type": "string" } }
                    }),
                    annotations: None,
                },
            ),
            (
                "pdf".to_string(),
                McpToolInfo {
                    name: "export_report".to_string(),
                    description: "Short pdf export.".to_string(), // < 24 chars
                    input_schema: json!({
                        "type": "object",
                        "properties": { "path": { "type": "string" } }
                    }),
                    annotations: None,
                },
            ),
            (
                "grid".to_string(),
                McpToolInfo {
                    name: "write_range".to_string(),
                    description: "Write structured values into an Excel worksheet range cleanly."
                        .to_string(),
                    input_schema: json!({
                        "type": "object",
                        "properties": { "range": { "type": "string" } }
                    }),
                    annotations: None,
                },
            ),
        ];

        let registry = Arc::new(ToolRegistry::build_from_tools(tools, embedder.as_ref()).unwrap());
        let retriever = HybridRetriever::new(registry, embedder);

        let report = diagnose_routing(&retriever, "export_report path", None, 15).unwrap();
        assert_eq!(report.rows.len(), 3);

        let word_row = report
            .rows
            .iter()
            .find(|r| r.full_name == "word__export_report")
            .unwrap();
        assert!(
            word_row
                .warnings
                .iter()
                .any(|w| w.contains("vague description")),
            "expected vague description warning for word__export_report, got {:?}",
            word_row.warnings
        );
        assert!(word_row.matched_terms.contains(&"export".to_string()));
        assert!(word_row.matched_terms.contains(&"report".to_string()));

        let pdf_row = report
            .rows
            .iter()
            .find(|r| r.full_name == "pdf__export_report")
            .unwrap();
        assert!(
            pdf_row
                .warnings
                .iter()
                .any(|w| w.contains("vague description")),
            "expected vague description warning for pdf__export_report, got {:?}",
            pdf_row.warnings
        );

        let grid_row = report
            .rows
            .iter()
            .find(|r| r.full_name == "grid__write_range")
            .unwrap();
        assert!(
            !grid_row
                .warnings
                .iter()
                .any(|w| w.contains("vague description")),
            "did not expect vague warning on well-described grid__write_range: {:?}",
            grid_row.warnings
        );

        assert!(
            !report.overlap_warnings.is_empty(),
            "expected cross-domain collision warning between word__export_report and pdf__export_report"
        );
        let table = format_diagnostic_table(&report);
        assert!(table.contains("Overlap Warnings"));
        assert!(table.contains("vague description"));
    }

    #[test]
    fn diagnose_subtools_returns_ranked_rows_and_table() {
        let index = crate::subtool_index::bundled_craft_subtools().unwrap();
        let report = diagnose_subtools(&index, "làm mờ ảnh gaussian blur", Some(AppDomain::Photo), 5);
        assert_eq!(report.top_k, 5);
        assert!(!report.rows.is_empty());
        assert!(report.index_total_subtools >= 5000);
        assert!(report.rows.iter().all(|r| r.server_id == "photo"));
        assert!(report.rows.iter().all(|r| !r.subdomain.is_empty()));

        let table = format_subtool_diagnostic_table(&report);
        assert!(table.contains("Subdomain"));
        assert!(table.contains("Subtool ID"));
        assert!(table.contains("Subtool Summary:"));
    }

    #[test]
    fn diagnose_routing_and_subtools_office_and_eng_media_prompts_top1_clean() {
        let embedder = default_embedder();
        let registry = Arc::new(ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap());
        let retriever = HybridRetriever::new(registry, embedder);
        let sub_index = crate::subtool_index::bundled_craft_subtools().unwrap();

        let office_cases = [
            ("word", "Create a Word document report with a summary table and save as docx"),
            ("word", "Draft a formal business contract letter with headings and export to docx"),
            ("word", "Tạo một file Word báo cáo tài chính có bảng số liệu và lưu thành docx"),
            ("word", "Soạn công văn đề nghị cấp kinh phí quý 4 có bảng biểu và xuất ra file văn bản"),
            ("grid", "Create an Excel spreadsheet with formulas SUM and AVERAGE and a column chart"),
            ("grid", "Build a monthly budget table calculating totals and averages across columns"),
            ("grid", "Tạo bảng tính Excel tính tổng doanh thu bằng công thức SUM và vẽ biểu đồ"),
            ("grid", "Lập bảng kê chi phí tháng 12 tính tổng tiền và lọc các dòng giá trị cao"),
            ("deck", "Create a PowerPoint presentation slide deck with a title slide and bar chart"),
            ("deck", "Build a 5-slide investor pitch deck with shapes, tables, and visual summary"),
            ("deck", "Tạo bài thuyết trình PowerPoint slide báo cáo quý và xuất PDF"),
            ("deck", "Làm bộ slide giới thiệu sản phẩm mới có biểu đồ cột và bảng so sánh"),
            ("pdf", "Open a PDF file, extract text, add a watermark, and split pages"),
            ("pdf", "Merge two scanned reports, stamp confidential watermark, and extract page 3"),
            ("pdf", "Mở file PDF, trích xuất văn bản, đóng dấu watermark và tách trang"),
            ("pdf", "Nối 2 tài liệu PDF lại thành một file rồi đánh dấu bản mật và tách từng trang"),
            ("note", "Create a new notebook page in NoteCraft and search notes for meeting action items"),
            ("note", "Organize personal meeting notes into sections and search for TODO checkboxes"),
            ("note", "Tạo sổ tay ghi chú mới trong NoteCraft và tìm kiếm nội dung ghi chú"),
            ("note", "Ghi chú biên bản cuộc họp dự án vào sổ tay theo từng mục và tìm kiếm lại"),
            ("photo", "Chỉnh sửa ảnh trong PhotoCraft và xuất PNG"),
            ("photo", "Thay đổi kích thước ảnh thành 600x400"),
            ("cad", "Create a CAD drawing and save as DXF"),
            ("mail", "Đọc hộp thư trong MailCraft và liệt kê email mới"),
        ];

        for (expected_server, prompt) in office_cases {
            let report = diagnose_routing(&retriever, prompt, None, 10).unwrap();
            assert!(!report.rows.is_empty(), "empty tool rows for `{prompt}`");
            assert_eq!(
                report.rows[0].server_id, expected_server,
                "Top-1 tool mismatch for `{prompt}`: inferred={:?}, got {:?}",
                report.inferred_domains,
                report
                    .rows
                    .iter()
                    .take(3)
                    .map(|r| (&r.full_name, r.total_score))
                    .collect::<Vec<_>>()
            );

            let sub_report = diagnose_subtools(&sub_index, prompt, None, 5);
            assert!(
                !sub_report.rows.is_empty(),
                "empty subtool rows for `{prompt}`"
            );
            assert_eq!(
                sub_report.rows[0].server_id, expected_server,
                "Top-1 subtool crosstalk for `{prompt}`: inferred={:?}, got {:?}",
                sub_report.inferred_domains,
                sub_report
                    .rows
                    .iter()
                    .take(3)
                    .map(|r| (&r.server_id, &r.subtool_id, r.score))
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn hybrid_routing_report_aggregation_formatting_and_backward_compat() {
        let apps = vec![
            AppStatusDiagnostic {
                app_name: "grid".to_string(),
                domain_scope: "office.spreadsheet".to_string(),
                status: "active".to_string(),
                batch_transport: "temp_file".to_string(),
                cli_commands: 907,
                mcp_tools: 22,
            },
            AppStatusDiagnostic {
                app_name: "word".to_string(),
                domain_scope: "office.document".to_string(),
                status: "active".to_string(),
                batch_transport: "stdin".to_string(),
                cli_commands: 685,
                mcp_tools: 19,
            },
        ];
        let domains = vec![
            DomainRoutingTelemetryRow {
                domain_scope: "office.spreadsheet".to_string(),
                cli_calls: 15,
                mcp_calls: 5,
                fallback_calls: 1,
                cli_ratio: 0.75,
                avg_latency_ms: 42.5,
                est_tokens_saved: 18_500,
            },
            DomainRoutingTelemetryRow {
                domain_scope: "office.document".to_string(),
                cli_calls: 10,
                mcp_calls: 10,
                fallback_calls: 0,
                cli_ratio: 0.50,
                avg_latency_ms: 55.0,
                est_tokens_saved: 9_200,
            },
        ];

        let hybrid = HybridRoutingReport::from_rows(apps, domains);
        assert_eq!(hybrid.total_cli_calls, 25);
        assert_eq!(hybrid.total_mcp_calls, 15);
        assert_eq!(hybrid.total_fallback_calls, 1);
        assert!((hybrid.overall_cli_ratio - 0.625).abs() < 1e-6);
        assert_eq!(hybrid.total_est_tokens_saved, 27_700);

        let rendered = format_hybrid_routing_report(&hybrid);
        assert!(rendered.contains("Hybrid Routing Diagnostics"));
        assert!(rendered.contains("office.spreadsheet"));
        assert!(rendered.contains("temp_file"));
        assert!(rendered.contains("907"));
        assert!(rendered.contains("Overall CLI Ratio=62.5%"));
        assert!(rendered.contains("Est Tokens Saved=27700"));

        // Empty report has 0.0 ratio (no NaN) and clean placeholders.
        let empty = HybridRoutingReport::from_rows(Vec::new(), Vec::new());
        assert_eq!(empty.overall_cli_ratio, 0.0);
        let empty_rendered = format_hybrid_routing_report(&empty);
        assert!(empty_rendered.contains("(no indexed apps)"));
        assert!(empty_rendered.contains("(no routing telemetry recorded)"));

        // RoutingDiagnosticReport backward compatibility + optional hybrid attachment.
        let embedder = default_embedder();
        let registry = Arc::new(
            ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap(),
        );
        let retriever = HybridRetriever::new(registry, embedder);
        let base_report = diagnose_routing(&retriever, "write spreadsheet cells", None, 5).unwrap();
        assert!(base_report.hybrid_report.is_none());
        let base_json = serde_json::to_string(&base_report).unwrap();
        assert!(!base_json.contains("hybrid_report"));
        let reparsed_base: RoutingDiagnosticReport = serde_json::from_str(&base_json).unwrap();
        assert!(reparsed_base.hybrid_report.is_none());

        let combined = base_report.with_hybrid_report(hybrid);
        let combined_table = format_diagnostic_table(&combined);
        assert!(combined_table.contains("Hybrid Routing Diagnostics"));
        assert!(combined_table.contains("Overall CLI Ratio=62.5%"));
    }
}
