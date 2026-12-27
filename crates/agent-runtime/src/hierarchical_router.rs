//! Phase 5: 3-Tier Intent-Aware Hierarchical Router + Fallback Helper + SQLite Telemetry.
//!
//! - **Tier 1 (Deterministic Fast-Path, 0 LLM tokens)**: Extension & keyword rules for
//!   one-shot operations (`convert`, `merge`/`split` PDF, `render`, `bulk export`, `validate`)
//!   routed to `CliDirect`/`CliBatch` on `active` apps (with JIT probe fallback).
//! - **Tier 2 (Intent & Complexity Scoring)**: Classifies query complexity (`Inspect`,
//!   `MicroEdit`, `CreateOrBulk`, `MultiStepPipeline`) and applies the 11-app token-saving
//!   rules (MailCraft HITL MCP enforcement, NoteCraft MCP preference, FigCraft/PhotoCraft/
//!   CraftAnything heavy-schema CLI offloading, hybrid read+batch pipelines).
//! - **Tier 3 (Fallback & Telemetry)**: Produces safe fallback decisions (e.g. CLI -> MCP
//!   on failure) and records [`NewRoutingTelemetry`] rows in SQLite.

use std::path::Path;
use std::sync::Arc;

use agent_storage::{
    InstalledApp, InstalledAppStatus, NewRoutingTelemetry, RoutingTelemetryEntry, Storage,
};
use anyhow::{Context, Result};
use mcp_router::{ActionGroup, AppDomain, ExecutionMode, domain_scope_for_server};
use serde::{Deserialize, Serialize};

use crate::app_discovery::AppDiscoveryWatcher;
use crate::introspection::{BatchTransport, classify_batch_transport};

/// Routing tier that produced a [`RoutingDecision`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingTier {
    Tier1Deterministic,
    Tier2IntentComplexity,
    Tier3Fallback,
}

impl RoutingTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Tier1Deterministic => "tier1_deterministic",
            Self::Tier2IntentComplexity => "tier2_intent_complexity",
            Self::Tier3Fallback => "tier3_fallback",
        }
    }
}

/// Complexity classification computed during Tier-2 routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskComplexity {
    Inspect,
    MicroEdit,
    CreateOrBulk,
    MultiStepPipeline,
}

/// Output of [`HierarchicalRouter::route`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingDecision {
    pub tier: RoutingTier,
    pub domain_scope: String,
    pub app_name: Option<String>,
    pub cli_path: Option<String>,
    pub batch_transport: BatchTransport,
    pub action_group: ActionGroup,
    pub complexity: TaskComplexity,
    pub execution_mode: ExecutionMode,
    pub suggested_command: Option<String>,
    pub used_fallback: bool,
    pub est_tokens_saved: i64,
    pub rationale: String,
}

/// 3-tier hierarchical router integrating SQLite `installed_apps`, JIT [`AppDiscoveryWatcher`],
/// and `routing_telemetry`.
pub struct HierarchicalRouter {
    storage: Storage,
    discovery: Arc<AppDiscoveryWatcher>,
}

impl HierarchicalRouter {
    pub fn new(storage: Storage, discovery: Arc<AppDiscoveryWatcher>) -> Self {
        Self { storage, discovery }
    }

    /// Routes a user query (with optional input file paths) through Tier 1 -> Tier 2.
    pub async fn route(&self, query: &str, input_paths: &[&Path]) -> Result<RoutingDecision> {
        let lower = query.to_lowercase();
        let (domain_scope, inferred_app) = infer_domain_and_app(&lower, input_paths);
        let action_group = ActionGroup::infer_from_query(query).unwrap_or(ActionGroup::Inspect);

        // Resolve active app from SQLite, falling back to JIT discovery probe if missing.
        let active_app = self
            .resolve_active_app(&domain_scope, inferred_app.as_deref())
            .await?;

        // Tier 1: Deterministic Fast-Path (0 LLM tokens) for stateless one-shot CLI operations.
        if let Some(decision) =
            try_tier1_deterministic(&lower, &domain_scope, action_group, active_app.as_ref())
        {
            return Ok(decision);
        }

        // Tier 2: Intent & Complexity Scoring with 11-app token-saving rules.
        Ok(score_tier2_intent_complexity(
            &lower,
            &domain_scope,
            inferred_app.as_deref(),
            action_group,
            active_app.as_ref(),
        ))
    }

    /// Tier 3 Fallback helper: transitions a failed CLI decision to `McpStateful`
    /// (or vice versa if MCP failed on a CLI-capable app).
    pub fn fallback_decision(
        &self,
        original: &RoutingDecision,
        failure_reason: &str,
    ) -> RoutingDecision {
        let fallback_mode = match original.execution_mode {
            ExecutionMode::CliDirect | ExecutionMode::CliBatch | ExecutionMode::Hybrid => {
                ExecutionMode::McpStateful
            }
            ExecutionMode::McpStateful => {
                if original.cli_path.is_some() {
                    ExecutionMode::CliDirect
                } else {
                    ExecutionMode::McpStateful
                }
            }
        };

        RoutingDecision {
            tier: RoutingTier::Tier3Fallback,
            domain_scope: original.domain_scope.clone(),
            app_name: original.app_name.clone(),
            cli_path: original.cli_path.clone(),
            batch_transport: original.batch_transport,
            action_group: original.action_group,
            complexity: original.complexity,
            execution_mode: fallback_mode,
            suggested_command: None,
            used_fallback: true,
            est_tokens_saved: 0,
            rationale: format!(
                "Tier-3 fallback from {} to {} due to: {}",
                original.execution_mode.canonical_name(),
                fallback_mode.canonical_name(),
                failure_reason.trim()
            ),
        }
    }

    /// Persists a [`NewRoutingTelemetry`] row in SQLite for `diagnose-routing`.
    pub fn record_telemetry(
        &self,
        decision: &RoutingDecision,
        latency_ms: i64,
        success: bool,
        error_summary: Option<String>,
    ) -> Result<RoutingTelemetryEntry> {
        let entry = NewRoutingTelemetry {
            ts: None,
            domain_scope: decision.domain_scope.clone(),
            app_name: decision.app_name.clone(),
            routing_tier: decision.tier.as_str().to_string(),
            execution_mode: decision.execution_mode.canonical_name().to_string(),
            used_fallback: decision.used_fallback,
            latency_ms: latency_ms.max(0),
            est_tokens_saved: if success && !decision.used_fallback {
                decision.est_tokens_saved
            } else {
                0
            },
            success,
            error_summary,
        };
        self.storage
            .insert_routing_telemetry(&entry)
            .context("failed to insert routing_telemetry row")
    }

    async fn resolve_active_app(
        &self,
        domain_scope: &str,
        inferred_app: Option<&str>,
    ) -> Result<Option<InstalledApp>> {
        if let Some(app_name) = inferred_app
            && let Some(row) = self.storage.get_installed_app(app_name)?
            && row.status == InstalledAppStatus::Active
        {
            return Ok(Some(row));
        }

        let active = self
            .storage
            .list_installed_apps(Some(InstalledAppStatus::Active))?;
        if let Some(found) = active
            .into_iter()
            .find(|a| a.domain.eq_ignore_ascii_case(domain_scope))
        {
            return Ok(Some(found));
        }

        // JIT Fallback Probe before concluding the app is missing.
        self.discovery.probe_domain_if_missing(domain_scope).await
    }
}

/// Estimated raw MCP schema tokens saved when offloading a turn to CLI (from 11-app audit #11).
pub fn estimated_cli_tokens_saved(app_name: &str) -> i64 {
    match app_name.trim().to_ascii_lowercase().as_str() {
        "fig" => 12_100,           // 48.5 KB raw MCP schema
        "craft-anything" => 10_650, // 42.6 KB raw MCP schema
        "effect" => 7_500,         // 30.4 KB compact MCP schema (28 tools)
        "photo" => 6_625,          // 26.5 KB raw MCP schema
        "grid" => 5_550,           // 22.2 KB raw MCP schema
        "deck" => 4_250,           // 17.0 KB raw MCP schema
        "pdf" => 4_200,            // 16.8 KB compact / 71.7K full
        "word" => 2_950,           // 11.8 KB raw MCP schema
        "mail" => 2_875,           // 11.5 KB raw MCP schema
        "film" => 2_750,           // 11.0 KB raw MCP schema
        "cad" => 1_500,            // 6.0 KB raw MCP schema
        "note" => 1_100,           // 4.4 KB raw MCP schema
        _ => 2_000,
    }
}

fn try_tier1_deterministic(
    lower: &str,
    domain_scope: &str,
    action_group: ActionGroup,
    active_app: Option<&InstalledApp>,
) -> Option<RoutingDecision> {
    let app = active_app?;
    let cli_path = app.cli_path.as_ref()?;
    let app_name = app.app_name.as_str();
    let transport = BatchTransport::parse(&app.batch_transport);

    // MailCraft safety guard: never Tier-1 fast-path send/delete/account mutations.
    if app_name == "mail" && is_mail_hitl_mutation(lower) {
        return None;
    }

    // Tier-1 deterministic rules: convert, merge/split/extract PDF, render, bulk export, validate.
    let (suggested_cmd, mode, rationale) = if domain_scope == "office.pdf"
        && (contains_any(lower, &["merge", "combine", "gộp", "ghép"])
            || contains_any(lower, &["split", "tách"])
            || contains_any(lower, &["extract", "trích xuất"]))
    {
        let cmd = if contains_any(lower, &["split", "tách"]) {
            "split"
        } else if contains_any(lower, &["extract", "trích xuất"]) {
            "extract"
        } else {
            "combine"
        };
        (
            cmd.to_string(),
            ExecutionMode::CliDirect,
            format!("Tier-1 PDF deterministic fast-path -> `pdfcraft-cli {cmd}`"),
        )
    } else if contains_any(
        lower,
        &[
            "convert",
            "chuyển đổi",
            "export to pdf",
            "export pdf",
            "xuất pdf",
            "export-dxf",
            "to docx",
            "to xlsx",
            "to pptx",
            "to png",
            "to csv",
        ],
    ) {
        let cmd = if domain_scope == "office.pdf" && lower.contains("dxf") {
            "export-dxf"
        } else {
            "convert"
        };
        (
            cmd.to_string(),
            ExecutionMode::CliDirect,
            format!("Tier-1 conversion fast-path -> `{app_name} {cmd}`"),
        )
    } else if contains_any(lower, &["render", "kết xuất ảnh", "preview png", "render --all"])
        && matches!(
            app_name,
            "word" | "deck" | "pdf" | "fig" | "film" | "effect" | "photo"
        )
    {
        (
            "render".to_string(),
            ExecutionMode::CliDirect,
            format!("Tier-1 render fast-path -> `{app_name} render`"),
        )
    } else if contains_any(lower, &["bulk export", "batch export", "xuất hàng loạt", "batch"])
        && transport != BatchTransport::None
    {
        (
            "batch".to_string(),
            ExecutionMode::CliBatch,
            format!(
                "Tier-1 bulk/batch fast-path -> `{app_name}` via `{}` transport",
                transport.as_str()
            ),
        )
    } else if contains_any(lower, &["validate", "kiểm tra lỗi", "audit pdf", "check formula"])
        && matches!(app_name, "word" | "grid" | "pdf" | "note")
    {
        let cmd = match app_name {
            "word" => "validate",
            "pdf" => "audit",
            _ => "check",
        };
        (
            cmd.to_string(),
            ExecutionMode::CliDirect,
            format!("Tier-1 validation fast-path -> `{app_name} {cmd}`"),
        )
    } else {
        return None;
    };

    Some(RoutingDecision {
        tier: RoutingTier::Tier1Deterministic,
        domain_scope: domain_scope.to_string(),
        app_name: Some(app.app_name.clone()),
        cli_path: Some(cli_path.clone()),
        batch_transport: transport,
        action_group,
        complexity: if mode == ExecutionMode::CliBatch {
            TaskComplexity::CreateOrBulk
        } else {
            TaskComplexity::Inspect
        },
        execution_mode: mode,
        suggested_command: Some(suggested_cmd),
        used_fallback: false,
        est_tokens_saved: estimated_cli_tokens_saved(app_name),
        rationale,
    })
}

fn score_tier2_intent_complexity(
    lower: &str,
    domain_scope: &str,
    inferred_app: Option<&str>,
    action_group: ActionGroup,
    active_app: Option<&InstalledApp>,
) -> RoutingDecision {
    let app_name = active_app
        .map(|a| a.app_name.clone())
        .or_else(|| inferred_app.map(str::to_string));
    let cli_path = active_app.and_then(|a| a.cli_path.clone());
    let transport = active_app
        .map(|a| BatchTransport::parse(&a.batch_transport))
        .or_else(|| app_name.as_deref().map(classify_batch_transport))
        .unwrap_or(BatchTransport::None);

    let complexity = classify_complexity(lower, action_group);
    let app_str = app_name.as_deref().unwrap_or("");

    // Apply 11-app token-saving & safety rules from audit #11.
    let (execution_mode, rationale) = if app_str == "mail" && is_mail_hitl_mutation(lower) {
        (
            ExecutionMode::McpStateful,
            "MailCraft HITL safety rule: send/delete/account mutations require MCP stateful."
                .to_string(),
        )
    } else if app_str == "note"
        && matches!(
            complexity,
            TaskComplexity::MicroEdit | TaskComplexity::CreateOrBulk | TaskComplexity::MultiStepPipeline
        )
    {
        (
            ExecutionMode::McpStateful,
            "NoteCraft rule: prefer MCP stateful for page edits and multi-step note trees."
                .to_string(),
        )
    } else if is_interactive_gui_or_selection_query(lower) {
        (
            ExecutionMode::McpStateful,
            format!("Interactive GUI/selection/undo intent -> MCP stateful on `{app_str}`."),
        )
    } else if domain_scope == "research.web" {
        if matches!(
            complexity,
            TaskComplexity::CreateOrBulk | TaskComplexity::MultiStepPipeline
        ) || contains_any(
            lower,
            &[
                "deep research",
                "nghiên cứu sâu",
                "nghien cuu sau",
                "so sánh thị trường",
                "so sanh thi truong",
            ],
        ) {
            (
                ExecutionMode::Hybrid,
                "Web deep research pipeline -> `Hybrid` (SearchRouter + SafeWebFetcher + Ephemeral RAG + Synthesis).".to_string(),
            )
        } else {
            (
                ExecutionMode::CliDirect,
                "Web search / URL read -> native `research.web` direct execution.".to_string(),
            )
        }
    } else if cli_path.is_none() {
        (
            ExecutionMode::McpStateful,
            format!("No active CLI binary for `{domain_scope}`; defaulting to MCP stateful."),
        )
    } else {
        match complexity {
            TaskComplexity::Inspect => (
                ExecutionMode::CliDirect,
                format!("Read-only inspection -> stateless CLI direct on `{app_str}`."),
            ),
            TaskComplexity::MicroEdit => {
                if matches!(app_str, "fig" | "photo" | "effect" | "craft-anything") {
                    (
                        ExecutionMode::Hybrid,
                        format!(
                            "Heavy MCP schema app `{app_str}` micro-edit -> Hybrid (CLI inspect + targeted edit)."
                        ),
                    )
                } else {
                    (
                        ExecutionMode::McpStateful,
                        format!("Targeted micro-edit -> MCP stateful on `{app_str}`."),
                    )
                }
            }
            TaskComplexity::CreateOrBulk => {
                if transport != BatchTransport::None {
                    (
                        ExecutionMode::CliBatch,
                        format!(
                            "Create/bulk generation -> 1-shot `CliBatch` (`{}`) on `{app_str}`.",
                            transport.as_str()
                        ),
                    )
                } else {
                    (
                        ExecutionMode::CliDirect,
                        format!("Create/bulk on `{app_str}` -> `CliDirect`."),
                    )
                }
            }
            TaskComplexity::MultiStepPipeline => (
                ExecutionMode::Hybrid,
                format!(
                    "Multi-step pipeline -> `Hybrid` (CLI/MCP read + `{}` batch write) on `{app_str}`.",
                    transport.as_str()
                ),
            ),
        }
    };

    let est_tokens_saved = match execution_mode {
        ExecutionMode::CliDirect | ExecutionMode::CliBatch => estimated_cli_tokens_saved(app_str),
        ExecutionMode::Hybrid => estimated_cli_tokens_saved(app_str) / 2,
        ExecutionMode::McpStateful => 0,
    };

    RoutingDecision {
        tier: RoutingTier::Tier2IntentComplexity,
        domain_scope: domain_scope.to_string(),
        app_name,
        cli_path,
        batch_transport: transport,
        action_group,
        complexity,
        execution_mode,
        suggested_command: None,
        used_fallback: false,
        est_tokens_saved,
        rationale,
    }
}

fn classify_complexity(lower: &str, action_group: ActionGroup) -> TaskComplexity {
    let has_pipeline_cue = contains_any(
        lower,
        &[
            " and then ",
            " then ",
            " sau đó ",
            " rồi ",
            "pipeline",
            "workflow",
            "from pdf to",
            "từ pdf sang",
            "read and update",
            "đọc và cập nhật",
        ],
    );
    if has_pipeline_cue {
        return TaskComplexity::MultiStepPipeline;
    }

    let has_bulk_or_create_cue = contains_any(
        lower,
        &[
            "create ",
            "generate ",
            "build ",
            "tạo ",
            "lập báo cáo",
            "bulk",
            "batch",
            "all slides",
            "hàng loạt",
            "100 rows",
            "full report",
            "new document",
            "new spreadsheet",
            "new presentation",
        ],
    );
    if has_bulk_or_create_cue {
        return TaskComplexity::CreateOrBulk;
    }

    let has_micro_edit_cue = contains_any(
        lower,
        &[
            "fix typo",
            "sửa chữ",
            "change cell",
            "update cell",
            "rename",
            "replace ",
            "tweak",
            "undo",
            "redo",
            "select ",
            "cursor",
            "caret",
        ],
    );
    if has_micro_edit_cue {
        return TaskComplexity::MicroEdit;
    }

    match action_group {
        ActionGroup::Inspect => TaskComplexity::Inspect,
        ActionGroup::ConvertExport => TaskComplexity::CreateOrBulk,
        ActionGroup::WriteData | ActionGroup::StyleLayout => TaskComplexity::CreateOrBulk,
    }
}

fn is_mail_hitl_mutation(lower: &str) -> bool {
    contains_any(
        lower,
        &[
            "send mail",
            "send email",
            "send message",
            "gửi mail",
            "gửi email",
            "reply ",
            "forward ",
            "delete mail",
            "delete email",
            "xóa mail",
            "xóa email",
            "remove account",
            "add account",
        ],
    )
}

fn is_interactive_gui_or_selection_query(lower: &str) -> bool {
    contains_any(
        lower,
        &[
            "selected text",
            "selected shape",
            "current selection",
            "caret",
            "undo",
            "redo",
            "ui_click",
            "ui_inspect",
            "wait_for_changes",
            "frida",
            "adb",
            "core_person_ask",
            "timeline gui",
        ],
    )
}

fn infer_domain_and_app(lower: &str, input_paths: &[&Path]) -> (String, Option<String>) {
    // 1. Check file extensions first (highest signal).
    for path in input_paths {
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let ext_l = ext.to_ascii_lowercase();
            match ext_l.as_str() {
                "docx" | "doc" | "rtf" | "odt" => {
                    return ("office.document".to_string(), Some("word".to_string()));
                }
                "xlsx" | "xls" | "csv" | "tsv" => {
                    return ("office.spreadsheet".to_string(), Some("grid".to_string()));
                }
                "pptx" | "ppt" | "deckcraft" => {
                    return (
                        "office.presentation".to_string(),
                        Some("deck".to_string()),
                    );
                }
                "pdf" => return ("office.pdf".to_string(), Some("pdf".to_string())),
                "dwg" | "dxf" => return ("cad.drawing".to_string(), Some("cad".to_string())),
                "fig" | "figcraft" => return ("design.ui".to_string(), Some("fig".to_string())),
                "eml" | "msg" | "pst" | "mbox" => {
                    return ("comm.mail".to_string(), Some("mail".to_string()));
                }
                "psd" | "png" | "jpg" | "jpeg" | "webp" | "tiff" => {
                    return ("media.photo".to_string(), Some("photo".to_string()));
                }
                "mp4" | "mov" | "mkv" | "webm" | "fcproj" | "fcgt" => {
                    return ("media.video".to_string(), Some("film".to_string()));
                }
                "ecproj" | "ecprojx" | "ectemplate" | "aep" | "aepx" | "lottie" => {
                    return ("media.effect".to_string(), Some("effect".to_string()));
                }
                "cany" => {
                    return (
                        "re.craft_anything".to_string(),
                        Some("craft-anything".to_string()),
                    );
                }
                _ => {}
            }
        }
    }

    // 2. Check explicit app/keyword cues.
    if contains_any(lower, &["craft-anything", "craft anything", ".cany", "triage binary", "reverse engineer"]) {
        return (
            "re.craft_anything".to_string(),
            Some("craft-anything".to_string()),
        );
    }
    if contains_any(
        lower,
        &[
            "http://",
            "https://",
            "tìm kiếm web",
            "tim kiem web",
            "tìm kiếm trên mạng",
            "tim kiem tren mang",
            "tìm trên mạng",
            "tim tren mang",
            "tìm kiếm thông tin",
            "tim kiem thong tin",
            "tra cứu thông tin",
            "tra cuu thong tin",
            "tra cứu mạng",
            "tra cuu mang",
            "tra cứu online",
            "tra cuu online",
            "nghiên cứu sâu",
            "nghien cuu sau",
            "nghiên cứu về",
            "nghien cuu ve",
            "tổng hợp thông tin",
            "tong hop thong tin",
            "kiểm chứng",
            "kiem chung",
            "xác minh thông tin",
            "xac minh thong tin",
            "deep research",
            "web search",
            "search online",
            "search the web",
            "search for information",
            "find information",
            "google search",
            "fact check",
            "fact-check",
            "verify claim",
            "verify claims",
            "synthesize findings",
            "so sánh thị trường",
            "so sanh thi truong",
            "tin tức mới nhất",
            "tin tuc moi nhat",
            "tìm hiểu trên mạng",
            "tim hieu tren mang",
            "giá vàng",
            "gia vang",
            "tỷ giá",
            "ty gia",
            "thời tiết",
            "thoi tiet",
            "latest news",
            "current price",
        ],
    ) {
        return ("research.web".to_string(), Some("research".to_string()));
    }
    if contains_any(lower, &["pdf", ".pdf"]) {
        return ("office.pdf".to_string(), Some("pdf".to_string()));
    }
    if contains_any(lower, &["word", "docx", "văn bản", "báo cáo word"]) {
        return ("office.document".to_string(), Some("word".to_string()));
    }
    if contains_any(lower, &["excel", "grid", "xlsx", "spreadsheet", "bảng tính"]) {
        return ("office.spreadsheet".to_string(), Some("grid".to_string()));
    }
    if contains_any(lower, &["powerpoint", "deck", "pptx", "slide", "trình chiếu"]) {
        return (
            "office.presentation".to_string(),
            Some("deck".to_string()),
        );
    }
    if contains_any(lower, &["mail", "email", "inbox", "hộp thư", "pst"]) {
        return ("comm.mail".to_string(), Some("mail".to_string()));
    }
    if contains_any(lower, &["notecraft", "ghi chú", "onenote", "joplin", "note page"]) {
        return ("knowledge.note".to_string(), Some("note".to_string()));
    }
    if contains_any(lower, &["cad", "dwg", "dxf", "bản vẽ"]) {
        return ("cad.drawing".to_string(), Some("cad".to_string()));
    }
    if contains_any(lower, &["figcraft", "figma", "ui design", "design_context"]) {
        return ("design.ui".to_string(), Some("fig".to_string()));
    }
    if contains_any(lower, &["photocraft", "photo", "ảnh", "image edit"]) {
        return ("media.photo".to_string(), Some("photo".to_string()));
    }
    if contains_any(
        lower,
        &[
            "effectcraft",
            "vfx",
            "motion graphics",
            "keyframe",
            "compositing",
            "kỹ xảo",
            "ky xao",
            "xóa phông",
            "xoa phong",
            "tách nền video",
            "tach nen video",
            "đồ họa chuyển động",
            "do hoa chuyen dong",
            "ecproj",
            "aep",
            "lottie",
        ],
    ) {
        return ("media.effect".to_string(), Some("effect".to_string()));
    }
    if contains_any(
        lower,
        &[
            "filmcraft",
            "video",
            "timeline",
            "mp4",
            "fcproj",
            "lumetri",
            "ghép video",
            "chỉnh sửa film",
        ],
    ) {
        return ("media.video".to_string(), Some("film".to_string()));
    }

    // 3. Fallback to mcp-router AppDomain inference.
    if let Some(dom) = AppDomain::infer_from_query(lower).into_iter().next() {
        let srv = dom.canonical_server_id().to_string();
        let scope = domain_scope_for_server(&srv)
            .unwrap_or(dom.domain_scope())
            .to_string();
        return (scope, Some(srv));
    }

    ("general".to_string(), None)
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_discovery::AppDiscoveryConfig;
    use agent_types::DataPaths;
    use std::time::Duration;

    fn setup_router() -> (tempfile::TempDir, Storage, HierarchicalRouter) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = DataPaths::from_root(dir.path().to_path_buf());
        paths.ensure_dirs().expect("dirs");
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).expect("storage");

        // Seed active apps for testing.
        for (app, scope, transport) in [
            ("pdf", "office.pdf", "temp_file"),
            ("word", "office.document", "stdin"),
            ("mail", "comm.mail", "multi_cmd"),
            ("note", "knowledge.note", "none"),
            ("fig", "design.ui", "temp_file"),
        ] {
            let mut row = InstalledApp::new(app, scope, "v1");
            row.cli_path = Some(format!("C:\\apps\\{app}-cli.exe"));
            row.batch_transport = transport.to_string();
            row.status = InstalledAppStatus::Active;
            storage.upsert_installed_app(&row).expect("upsert");
        }

        let discovery = Arc::new(AppDiscoveryWatcher::with_config(
            paths,
            storage.clone(),
            AppDiscoveryConfig {
                include_system_dirs: false,
                probe_version_flag: false,
                debounce: Duration::from_millis(50),
                ..Default::default()
            },
        ));
        let router = HierarchicalRouter::new(storage.clone(), discovery);
        (dir, storage, router)
    }

    #[tokio::test]
    async fn tier1_deterministic_routes_pdf_merge_and_word_convert_to_cli_direct() {
        let (_dir, _storage, router) = setup_router();

        let dec_pdf = router
            .route("Merge report_a.pdf and report_b.pdf into final.pdf", &[Path::new("report_a.pdf")])
            .await
            .expect("route pdf");
        assert_eq!(dec_pdf.tier, RoutingTier::Tier1Deterministic);
        assert_eq!(dec_pdf.execution_mode, ExecutionMode::CliDirect);
        assert_eq!(dec_pdf.suggested_command.as_deref(), Some("combine"));
        assert!(dec_pdf.est_tokens_saved > 0);

        let dec_word = router
            .route("Convert quarterly.docx to pdf", &[Path::new("quarterly.docx")])
            .await
            .expect("route word");
        assert_eq!(dec_word.tier, RoutingTier::Tier1Deterministic);
        assert_eq!(dec_word.execution_mode, ExecutionMode::CliDirect);
        assert_eq!(dec_word.suggested_command.as_deref(), Some("convert"));
    }

    #[tokio::test]
    async fn tier2_enforces_mail_hitl_mcp_and_note_mcp_and_fig_cli_batch() {
        let (_dir, _storage, router) = setup_router();

        let mail_send = router
            .route("Send email to finance@corp.com with Q4 numbers", &[])
            .await
            .expect("route mail send");
        assert_eq!(mail_send.tier, RoutingTier::Tier2IntentComplexity);
        assert_eq!(mail_send.execution_mode, ExecutionMode::McpStateful);

        let note_edit = router
            .route("Create a new note page for sprint retrospective", &[])
            .await
            .expect("route note");
        assert_eq!(note_edit.execution_mode, ExecutionMode::McpStateful);

        let fig_bulk = router
            .route("Create a new landing page layout in FigCraft", &[])
            .await
            .expect("route fig");
        assert_eq!(fig_bulk.execution_mode, ExecutionMode::CliBatch);
        assert_eq!(fig_bulk.est_tokens_saved, 12_100);
    }

    #[tokio::test]
    async fn tier3_fallback_and_telemetry_persistence() {
        let (_dir, storage, router) = setup_router();

        let dec = router
            .route("Merge a.pdf and b.pdf", &[Path::new("a.pdf")])
            .await
            .expect("route");
        let fb = router.fallback_decision(&dec, "pdfcraft-cli exited with code 1");
        assert_eq!(fb.tier, RoutingTier::Tier3Fallback);
        assert_eq!(fb.execution_mode, ExecutionMode::McpStateful);
        assert!(fb.used_fallback);

        let saved = router
            .record_telemetry(&fb, 42, true, None)
            .expect("record telemetry");
        assert_eq!(saved.routing_tier, "tier3_fallback");
        assert!(saved.used_fallback);

        let rows = storage
            .list_routing_telemetry(Some("office.pdf"), 10)
            .expect("list telemetry");
        assert_eq!(rows.len(), 1);
    }

    #[tokio::test]
    async fn web_research_prompts_and_urls_route_to_research_web_without_affecting_office() {
        let (_dir, _storage, router) = setup_router();

        let deep = router
            .route("Nghiên cứu sâu về xu hướng AI agent 2026", &[])
            .await
            .expect("route deep research");
        assert_eq!(deep.domain_scope, "research.web");
        assert_eq!(deep.app_name.as_deref(), Some("research"));
        assert_eq!(deep.execution_mode, ExecutionMode::Hybrid);

        let url_read = router
            .route("Tóm tắt bài viết https://example.com/news", &[])
            .await
            .expect("route url read");
        assert_eq!(url_read.domain_scope, "research.web");
        assert_eq!(url_read.execution_mode, ExecutionMode::CliDirect);

        let office = router
            .route("Soạn báo cáo tài chính bằng Word", &[])
            .await
            .expect("route office");
        assert_eq!(office.domain_scope, "office.document");
        assert_eq!(office.app_name.as_deref(), Some("word"));
    }

    #[tokio::test]
    async fn uppercase_vietnamese_queries_hit_tier1_deterministic_fast_path() {
        let (_dir, _storage, router) = setup_router();

        let pdf_merge = router
            .route("GỘP PDF hợp đồng quý 1", &[])
            .await
            .expect("route uppercase Vietnamese pdf merge");
        assert_eq!(pdf_merge.tier, RoutingTier::Tier1Deterministic);
        assert_eq!(pdf_merge.domain_scope, "office.pdf");
        assert_eq!(pdf_merge.suggested_command.as_deref(), Some("combine"));

        let word_conv = router
            .route("CHUYỂN ĐỔI báo cáo Word sang docx", &[])
            .await
            .expect("route uppercase Vietnamese word convert");
        assert_eq!(word_conv.tier, RoutingTier::Tier1Deterministic);
        assert_eq!(word_conv.domain_scope, "office.document");
        assert_eq!(word_conv.suggested_command.as_deref(), Some("convert"));
    }

    #[tokio::test]
    async fn effectcraft_routes_to_media_effect_and_heavy_schema_micro_edit_is_hybrid() {
        let (_dir, storage, router) = setup_router();
        let mut eff = InstalledApp::new("effect", "media.effect", "v0.27.0");
        eff.cli_path = Some("C:\\apps\\effectcraft-cli.exe".to_string());
        eff.batch_transport = "stdin".to_string();
        eff.status = InstalledAppStatus::Active;
        storage.upsert_installed_app(&eff).expect("upsert effect");

        let vfx = router
            .route("Tạo đồ họa chuyển động VFX keyframe trên comp.ecproj", &[Path::new("comp.ecproj")])
            .await
            .expect("route effect");
        assert_eq!(vfx.domain_scope, "media.effect");
        assert_eq!(vfx.app_name.as_deref(), Some("effect"));
        assert_eq!(vfx.batch_transport, BatchTransport::Stdin);
        assert_eq!(vfx.est_tokens_saved, 7_500);

        let micro = router
            .route("rename layer in effectcraft", &[])
            .await
            .expect("route effect micro-edit");
        assert_eq!(micro.domain_scope, "media.effect");
        assert_eq!(micro.execution_mode, ExecutionMode::Hybrid);

        let render = router
            .route("render preview png for effectcraft comp", &[])
            .await
            .expect("route effect render");
        assert_eq!(render.tier, RoutingTier::Tier1Deterministic);
        assert_eq!(render.suggested_command.as_deref(), Some("render"));
    }
}
