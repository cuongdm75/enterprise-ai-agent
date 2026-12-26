use std::collections::HashSet;
use std::sync::{Arc, Mutex, RwLock};

use agent_runtime::AgentRuntime;
use agent_storage::ExecutionPlan;
use agent_types::{ApprovalKind, SnapshotRecord};
use llm_gateway::UsageLedger;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

pub const AGENT_STREAM_EVENT: &str = "agent://stream";
pub const TOOLS_SYNCED_EVENT: &str = "tools-synced";
pub const TOOLS_INDEX_UPDATED_EVENT: &str = "tools-index-updated";
pub const APP_INDEX_UPDATED_EVENT: &str = "app-index-updated";
pub const SETTINGS_UPDATED_EVENT: &str = "settings-updated";
pub const RESEARCH_PROGRESS_EVENT: &str = "research-progress";
pub const LLM_ROUTE_FALLBACK_EVENT: &str = "llm-route-fallback";

const STREAM_CHANNEL_CAPACITY: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolsIndexUpdatedEvent {
    pub reason: String,
    pub total_tools: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppIndexUpdatedDto {
    pub reason: String,
    pub added_apps: Vec<String>,
    pub updated_apps: Vec<String>,
    pub removed_apps: Vec<String>,
    pub activated_overrides: usize,
    pub invalidated_cache_entries: usize,
    pub affected_domains: Vec<String>,
    pub timestamp: String,
}

impl From<agent_runtime::AppIndexUpdatedEvent> for AppIndexUpdatedDto {
    fn from(ev: agent_runtime::AppIndexUpdatedEvent) -> Self {
        Self {
            reason: ev.reason,
            added_apps: ev.added_apps,
            updated_apps: ev.updated_apps,
            removed_apps: ev.removed_apps,
            activated_overrides: ev.activated_overrides,
            invalidated_cache_entries: ev.invalidated_cache_entries,
            affected_domains: ev.affected_domains,
            timestamp: ev.timestamp.to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResearchSourceCardDto {
    pub doc_id: String,
    pub citation_index: usize,
    pub title: String,
    pub domain: String,
    pub url: String,
    pub favicon_url: Option<String>,
    pub snippet: String,
    pub saved_to_workspace: bool,
    pub expires_at: Option<String>,
}

impl From<research_agent::ResearchSourceCard> for ResearchSourceCardDto {
    fn from(card: research_agent::ResearchSourceCard) -> Self {
        Self {
            doc_id: card.doc_id,
            citation_index: card.citation_index,
            title: card.title,
            domain: card.domain,
            url: card.url,
            favicon_url: card.favicon_url,
            snippet: card.snippet,
            saved_to_workspace: card.saved_to_workspace,
            expires_at: card.expires_at,
        }
    }
}

pub fn research_stage_as_str(stage: research_agent::ResearchStage) -> &'static str {
    match stage {
        research_agent::ResearchStage::DecomposingQueries => "decomposing_queries",
        research_agent::ResearchStage::Searching => "searching",
        research_agent::ResearchStage::Fetching => "fetching",
        research_agent::ResearchStage::Indexing => "indexing",
        research_agent::ResearchStage::Synthesizing => "synthesizing",
        research_agent::ResearchStage::Exporting => "exporting",
        research_agent::ResearchStage::Completed => "completed",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResearchProgressDto {
    pub job_id: String,
    pub stage: String,
    pub message: String,
    pub queries_done: usize,
    pub queries_total: usize,
    pub urls_fetched: usize,
    pub urls_total: usize,
    pub chunks_indexed: usize,
    pub contradictions: usize,
    pub sources: Vec<ResearchSourceCardDto>,
}

impl From<research_agent::ResearchProgressUpdate> for ResearchProgressDto {
    fn from(update: research_agent::ResearchProgressUpdate) -> Self {
        Self {
            job_id: update.job_id,
            stage: research_stage_as_str(update.stage).to_string(),
            message: update.message,
            queries_done: update.queries_done,
            queries_total: update.queries_total,
            urls_fetched: update.urls_fetched,
            urls_total: update.urls_total,
            chunks_indexed: update.chunks_indexed,
            contradictions: update.contradictions,
            sources: update
                .sources
                .into_iter()
                .map(ResearchSourceCardDto::from)
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AgentStreamEvent {
    #[serde(rename_all = "camelCase")]
    Thought {
        job_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_key: Option<String>,
        message_index: usize,
        role: String,
        content: String,
        timestamp: String,
    },
    #[serde(rename_all = "camelCase")]
    ThoughtDelta {
        job_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_key: Option<String>,
        message_index: usize,
        role: String,
        delta: String,
        timestamp: String,
    },
    #[serde(rename_all = "camelCase")]
    PlanCommitted {
        job_id: String,
        plan: ExecutionPlan,
        step_index: i64,
        timestamp: String,
    },
    #[serde(rename_all = "camelCase")]
    ToolCall {
        job_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_key: Option<String>,
        step_no: i64,
        tool_name: String,
        phase: String,
        status: String,
        latency_ms: i64,
        result_summary: Option<String>,
        timestamp: String,
    },
    #[serde(rename_all = "camelCase")]
    TokenUsage {
        job_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_key: Option<String>,
        token_in: i64,
        token_out: i64,
        total_tokens: i64,
        cost_usd: f64,
        provider: String,
        model: String,
        route_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effective_provider: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effective_model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_route: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback_used: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback_reason: Option<String>,
        timestamp: String,
    },
    #[serde(rename_all = "camelCase")]
    CheckpointProgress {
        job_id: String,
        checkpoint_id: i64,
        step_index: i64,
        status: String,
        active_tools: Vec<String>,
        temp_files: Vec<String>,
        has_handoff: bool,
        timestamp: String,
    },
    #[serde(rename_all = "camelCase")]
    RequireApproval {
        job_id: String,
        approval_id: String,
        step_id: String,
        tool_name: String,
        args_json: String,
        summary: String,
        #[serde(default)]
        approval_kind: ApprovalKind,
        is_destructive: bool,
        snapshots: Vec<SnapshotRecord>,
        timestamp: String,
    },
    #[serde(rename_all = "camelCase")]
    StatusChanged {
        job_id: String,
        status: String,
        error: Option<String>,
        timestamp: String,
    },
    #[serde(rename_all = "camelCase")]
    OptimizationSuggested {
        job_id: String,
        proposal_id: String,
        target_tool_full_name: String,
        human_readable_summary: String,
        proposed_tags: Vec<String>,
        confidence: f64,
        timestamp: String,
    },
    #[serde(rename_all = "camelCase")]
    RouteFallback {
        job_id: String,
        from_route_id: String,
        from_model: String,
        to_route_id: String,
        to_model: String,
        reason: String,
        circuit_opened: bool,
        latency_ms: u64,
        timestamp: String,
    },
    #[serde(rename_all = "camelCase")]
    SubagentStatusChanged {
        job_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        swarm_id: Option<String>,
        agent_key: String,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default)]
        deps: Vec<String>,
        timestamp: String,
    },
}

pub struct InFlightJobGuard {
    job_id: String,
    in_flight: Arc<Mutex<HashSet<String>>>,
}

impl Drop for InFlightJobGuard {
    fn drop(&mut self) {
        let mut guard = self
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.remove(&self.job_id);
    }
}

pub struct AppState {
    pub runtime: Arc<AgentRuntime>,
    pub stream_tx: broadcast::Sender<AgentStreamEvent>,
    pub usage_ledger: UsageLedger,
    pub active_route_id: RwLock<Option<String>>,
    pub in_flight_jobs: Arc<Mutex<HashSet<String>>>,
}

impl AppState {
    pub fn new(runtime: Arc<AgentRuntime>) -> Self {
        let initial_route = runtime.config_snapshot().gateway.primary_route;
        let (stream_tx, _) = broadcast::channel(STREAM_CHANNEL_CAPACITY);
        Self {
            runtime,
            stream_tx,
            usage_ledger: UsageLedger::new(),
            active_route_id: RwLock::new(initial_route),
            in_flight_jobs: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn try_reserve_job_slot(&self, job_id: &str) -> Result<InFlightJobGuard, String> {
        let mut guard = self
            .in_flight_jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !guard.insert(job_id.to_string()) {
            return Err(format!(
                "Phiên làm việc `{job_id}` đang chạy hoặc đang chờ xử lý; vui lòng đợi lượt hiện tại hoàn tất."
            ));
        }
        Ok(InFlightJobGuard {
            job_id: job_id.to_string(),
            in_flight: Arc::clone(&self.in_flight_jobs),
        })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AgentStreamEvent> {
        self.stream_tx.subscribe()
    }

    pub fn publish(&self, event: AgentStreamEvent) {
        let _ = self.stream_tx.send(event);
    }

    pub fn emit_subagent_status(
        &self,
        job_id: impl Into<String>,
        swarm_id: Option<String>,
        agent_key: impl Into<String>,
        status: impl Into<String>,
        model: Option<String>,
        deps: Vec<String>,
    ) {
        self.publish(AgentStreamEvent::SubagentStatusChanged {
            job_id: job_id.into(),
            swarm_id,
            agent_key: agent_key.into(),
            status: status.into(),
            model,
            deps,
            timestamp: chrono::Utc::now().to_rfc3339(),
        });
    }

    pub fn active_route_id(&self) -> Option<String> {
        self.active_route_id
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_active_route_id(&self, route_id: Option<String>) {
        let mut guard = self
            .active_route_id
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *guard = route_id;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_stream_event_serializes_with_camel_case_and_snake_case_plan() {
        let ev = AgentStreamEvent::PlanCommitted {
            job_id: "job-1".to_string(),
            plan: ExecutionPlan {
                task_summary: "Build report".to_string(),
                steps: vec!["Step 1".to_string()],
                target_domains: vec!["word".to_string()],
            },
            step_index: 2,
            timestamp: "2026-12-14T00:00:00Z".to_string(),
        };
        let serialized = serde_json::to_value(&ev);
        assert!(serialized.is_ok());
        if let Ok(v) = serialized {
            assert_eq!(v["kind"], "planCommitted");
            assert_eq!(v["jobId"], "job-1");
            assert_eq!(v["stepIndex"], 2);
            assert_eq!(v["plan"]["task_summary"], "Build report");
            assert_eq!(v["plan"]["target_domains"][0], "word");
        }
    }

    #[test]
    fn agent_stream_event_optimization_suggested_serializes_camel_case() {
        let ev = AgentStreamEvent::OptimizationSuggested {
            job_id: "job-9".to_string(),
            proposal_id: "prop-42".to_string(),
            target_tool_full_name: "grid__write_sheet".to_string(),
            human_readable_summary: "Gợi ý bổ sung từ khóa bảng kê chi phí.".to_string(),
            proposed_tags: vec!["bang ke".to_string(), "chi phi".to_string()],
            confidence: 0.88,
            timestamp: "2026-12-14T12:00:00Z".to_string(),
        };
        let serialized = serde_json::to_value(&ev);
        assert!(serialized.is_ok());
        if let Ok(v) = serialized {
            assert_eq!(v["kind"], "optimizationSuggested");
            assert_eq!(v["jobId"], "job-9");
            assert_eq!(v["proposalId"], "prop-42");
            assert_eq!(v["targetToolFullName"], "grid__write_sheet");
            assert_eq!(
                v["humanReadableSummary"],
                "Gợi ý bổ sung từ khóa bảng kê chi phí."
            );
            assert_eq!(v["proposedTags"][0], "bang ke");
            assert_eq!(v["proposedTags"][1], "chi phi");
            assert_eq!(v["confidence"], 0.88);
            assert_eq!(v["timestamp"], "2026-12-14T12:00:00Z");
        }
    }

    #[test]
    fn app_index_updated_dto_converts_and_serializes_camel_case() {
        let ev = agent_runtime::AppIndexUpdatedEvent {
            reason: "fs_watcher".to_string(),
            added_apps: vec!["word".to_string()],
            updated_apps: vec!["grid".to_string()],
            removed_apps: vec![],
            activated_overrides: 3,
            invalidated_cache_entries: 5,
            affected_domains: vec!["office.document".to_string(), "office.spreadsheet".to_string()],
            timestamp: chrono::DateTime::parse_from_rfc3339("2026-12-15T10:00:00Z")
                .expect("rfc3339")
                .with_timezone(&chrono::Utc),
        };
        let dto = AppIndexUpdatedDto::from(ev);
        let serialized = serde_json::to_value(&dto).expect("serialize");
        assert_eq!(APP_INDEX_UPDATED_EVENT, "app-index-updated");
        assert_eq!(serialized["reason"], "fs_watcher");
        assert_eq!(serialized["addedApps"][0], "word");
        assert_eq!(serialized["updatedApps"][0], "grid");
        assert_eq!(serialized["activatedOverrides"], 3);
        assert_eq!(serialized["invalidatedCacheEntries"], 5);
        assert_eq!(serialized["affectedDomains"][0], "office.document");
    }

    #[test]
    fn agent_stream_event_subagent_status_and_optional_agent_key_serialize_cleanly() {
        let delta_without_key = AgentStreamEvent::ThoughtDelta {
            job_id: "job-1".to_string(),
            agent_key: None,
            message_index: 0,
            role: "assistant".to_string(),
            delta: "hello".to_string(),
            timestamp: "2026-12-23T00:00:00Z".to_string(),
        };
        let v_no_key = serde_json::to_value(&delta_without_key).expect("serialize");
        assert_eq!(v_no_key["kind"], "thoughtDelta");
        assert!(v_no_key.get("agentKey").is_none());

        let sub = AgentStreamEvent::SubagentStatusChanged {
            job_id: "job-1".to_string(),
            swarm_id: Some("swarm-1".to_string()),
            agent_key: "oil-analyst".to_string(),
            status: "running".to_string(),
            model: Some("web/gemini-default".to_string()),
            deps: vec!["planner".to_string()],
            timestamp: "2026-12-23T00:00:00Z".to_string(),
        };
        let v_sub = serde_json::to_value(&sub).expect("serialize");
        assert_eq!(v_sub["kind"], "subagentStatusChanged");
        assert_eq!(v_sub["jobId"], "job-1");
        assert_eq!(v_sub["swarmId"], "swarm-1");
        assert_eq!(v_sub["agentKey"], "oil-analyst");
        assert_eq!(v_sub["status"], "running");
        assert_eq!(v_sub["model"], "web/gemini-default");
        assert_eq!(v_sub["deps"][0], "planner");
    }

    #[test]
    fn agent_stream_event_token_usage_serializes_model_attribution_camel_case() {
        let ev = AgentStreamEvent::TokenUsage {
            job_id: "job-attr".to_string(),
            agent_key: None,
            token_in: 120,
            token_out: 45,
            total_tokens: 165,
            cost_usd: 0.01,
            provider: "ollama-fallback".to_string(),
            model: "gpt-oss:120b".to_string(),
            route_id: Some("ollama-fallback".to_string()),
            effective_provider: Some("ollama-fallback".to_string()),
            effective_model: Some("gpt-oss:120b".to_string()),
            requested_route: Some("openai-primary".to_string()),
            fallback_used: Some(true),
            fallback_reason: Some("429 rate limited".to_string()),
            timestamp: "2026-12-26T00:00:00Z".to_string(),
        };
        let v = serde_json::to_value(&ev).expect("serialize");
        assert_eq!(v["kind"], "tokenUsage");
        assert_eq!(v["effectiveProvider"], "ollama-fallback");
        assert_eq!(v["effectiveModel"], "gpt-oss:120b");
        assert_eq!(v["requestedRoute"], "openai-primary");
        assert_eq!(v["fallbackUsed"], true);
        assert_eq!(v["fallbackReason"], "429 rate limited");
    }
}
