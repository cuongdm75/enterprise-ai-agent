use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::skill::SkillImprovementProposal;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmStatus {
    Analyzing,
    Planning,
    Executing,
    Reviewing,
    Evaluating,
    Reworking,
    ImprovingSkills,
    Completed,
    Failed,
    Cancelled,
}

impl SwarmStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Analyzing => "analyzing",
            Self::Planning => "planning",
            Self::Executing => "executing",
            Self::Reviewing => "reviewing",
            Self::Evaluating => "evaluating",
            Self::Reworking => "reworking",
            Self::ImprovingSkills => "improving_skills",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "analyzing" => Some(Self::Analyzing),
            "planning" => Some(Self::Planning),
            "executing" => Some(Self::Executing),
            "reviewing" => Some(Self::Reviewing),
            "evaluating" => Some(Self::Evaluating),
            "reworking" => Some(Self::Reworking),
            "improving_skills" => Some(Self::ImprovingSkills),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmAgentRole {
    Orchestrator,
    Subagent,
    Evaluator,
    SkillImprover,
}

impl SwarmAgentRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Orchestrator => "orchestrator",
            Self::Subagent => "subagent",
            Self::Evaluator => "evaluator",
            Self::SkillImprover => "skill_improver",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "orchestrator" => Some(Self::Orchestrator),
            "subagent" => Some(Self::Subagent),
            "evaluator" => Some(Self::Evaluator),
            "skill_improver" => Some(Self::SkillImprover),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmAgentStatus {
    Queued,
    Thinking,
    Running,
    Reviewing,
    Reworking,
    Completed,
    Failed,
    Skipped,
}

impl SwarmAgentStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Thinking => "thinking",
            Self::Running => "running",
            Self::Reviewing => "reviewing",
            Self::Reworking => "reworking",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "queued" => Some(Self::Queued),
            "thinking" => Some(Self::Thinking),
            "running" => Some(Self::Running),
            "reviewing" => Some(Self::Reviewing),
            "reworking" => Some(Self::Reworking),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "skipped" => Some(Self::Skipped),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmMessageKind {
    Plan,
    SkillSelected,
    Dispatch,
    Progress,
    ToolCall,
    Result,
    Review,
    Evaluation,
    Rework,
    SkillProposal,
    Handoff,
    Compact,
    Checkpoint,
    Done,
    Error,
}

impl SwarmMessageKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::SkillSelected => "skill_selected",
            Self::Dispatch => "dispatch",
            Self::Progress => "progress",
            Self::ToolCall => "tool_call",
            Self::Result => "result",
            Self::Review => "review",
            Self::Evaluation => "evaluation",
            Self::Rework => "rework",
            Self::SkillProposal => "skill_proposal",
            Self::Handoff => "handoff",
            Self::Compact => "compact",
            Self::Checkpoint => "checkpoint",
            Self::Done => "done",
            Self::Error => "error",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "plan" => Some(Self::Plan),
            "skill_selected" => Some(Self::SkillSelected),
            "dispatch" => Some(Self::Dispatch),
            "progress" => Some(Self::Progress),
            "tool_call" => Some(Self::ToolCall),
            "result" => Some(Self::Result),
            "review" => Some(Self::Review),
            "evaluation" => Some(Self::Evaluation),
            "rework" => Some(Self::Rework),
            "skill_proposal" => Some(Self::SkillProposal),
            "handoff" => Some(Self::Handoff),
            "compact" => Some(Self::Compact),
            "checkpoint" => Some(Self::Checkpoint),
            "done" => Some(Self::Done),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmBoardLayer {
    Session,
    Orchestrator,
    Wave,
    Worker,
    Evaluator,
}

impl SwarmBoardLayer {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Orchestrator => "orchestrator",
            Self::Wave => "wave",
            Self::Worker => "worker",
            Self::Evaluator => "evaluator",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "session" => Some(Self::Session),
            "orchestrator" => Some(Self::Orchestrator),
            "wave" => Some(Self::Wave),
            "worker" => Some(Self::Worker),
            "evaluator" => Some(Self::Evaluator),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmBoardMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<SwarmBoardLayer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_turn: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wave_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_swarm_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtask_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_reached: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_ref: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmBoardFilter {
    #[serde(default)]
    pub layer: Option<String>,
    #[serde(default)]
    pub kind: Option<SwarmMessageKind>,
    #[serde(default)]
    pub round: Option<i64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHandoffPacket {
    pub job_id: String,
    pub swarm_id: String,
    pub session_turn: i64,
    pub round: i64,
    pub wave_index: Option<usize>,
    pub goal: String,
    pub completed_subtasks: Vec<String>,
    pub pending_subtasks: Vec<String>,
    pub verified_artifacts: Vec<String>,
    pub unresolved_findings: Vec<String>,
    pub evaluation_score: Option<i64>,
    pub summary: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmPlanTask {
    pub agent_key: String,
    pub name: String,
    pub objective: String,
    #[serde(default)]
    pub assigned_skills: Vec<String>,
    #[serde(default)]
    pub servers: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub expected_outputs: Vec<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub write_scope: Vec<String>,
    #[serde(default)]
    pub concurrency_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmPlan {
    pub goal: String,
    pub analysis: String,
    #[serde(default)]
    pub selected_skills: Vec<String>,
    #[serde(default)]
    pub tasks: Vec<SwarmPlanTask>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmRun {
    pub id: String,
    pub job_id: String,
    pub user_prompt: String,
    pub goal: String,
    pub status: SwarmStatus,
    pub plan: Option<SwarmPlan>,
    #[serde(default)]
    pub selected_skills: Vec<String>,
    pub rework_round: i64,
    pub max_rework_rounds: i64,
    pub evaluation_score: Option<i64>,
    pub evaluation_summary: Option<String>,
    pub final_output: Option<String>,
    pub token_in: i64,
    pub token_out: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmAgentNode {
    pub id: String,
    pub swarm_id: String,
    pub agent_key: String,
    pub name: String,
    pub role: SwarmAgentRole,
    pub status: SwarmAgentStatus,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub assigned_skills: Vec<String>,
    #[serde(default)]
    pub servers: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub objective: String,
    pub attempt: i64,
    pub output_summary: Option<String>,
    #[serde(default)]
    pub artifacts: Vec<String>,
    pub error: Option<String>,
    pub token_in: i64,
    pub token_out: i64,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmMessage {
    pub id: i64,
    pub swarm_id: String,
    pub from_agent: String,
    pub to_agent: String,
    pub kind: SwarmMessageKind,
    pub content: String,
    pub metadata: Option<Value>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SwarmDetailDto {
    pub run: SwarmRun,
    pub agents: Vec<SwarmAgentNode>,
    pub messages: Vec<SwarmMessage>,
    pub proposals: Vec<SkillImprovementProposal>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartSwarmInput {
    pub prompt: String,
    #[serde(default)]
    pub conversation_id: Option<String>,
    pub input_path: Option<String>,
    pub max_rework_rounds: Option<u32>,
    pub skill_hints: Option<Vec<String>>,
    pub auto_apply_skill_improvements: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RerunSwarmInput {
    pub swarm_id: String,
    #[serde(default)]
    pub max_rework_rounds: Option<u32>,
    #[serde(default)]
    pub skill_hints: Option<Vec<String>>,
    #[serde(default)]
    pub auto_apply_skill_improvements: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swarm_enums_roundtrip() {
        let statuses = [
            SwarmStatus::Analyzing,
            SwarmStatus::Planning,
            SwarmStatus::Executing,
            SwarmStatus::Reviewing,
            SwarmStatus::Evaluating,
            SwarmStatus::Reworking,
            SwarmStatus::ImprovingSkills,
            SwarmStatus::Completed,
            SwarmStatus::Failed,
            SwarmStatus::Cancelled,
        ];
        for s in statuses {
            assert_eq!(SwarmStatus::parse(s.as_str()), Some(s));
        }

        let roles = [
            SwarmAgentRole::Orchestrator,
            SwarmAgentRole::Subagent,
            SwarmAgentRole::Evaluator,
            SwarmAgentRole::SkillImprover,
        ];
        for r in roles {
            assert_eq!(SwarmAgentRole::parse(r.as_str()), Some(r));
        }

        let agent_statuses = [
            SwarmAgentStatus::Queued,
            SwarmAgentStatus::Thinking,
            SwarmAgentStatus::Running,
            SwarmAgentStatus::Reviewing,
            SwarmAgentStatus::Reworking,
            SwarmAgentStatus::Completed,
            SwarmAgentStatus::Failed,
            SwarmAgentStatus::Skipped,
        ];
        for st in agent_statuses {
            assert_eq!(SwarmAgentStatus::parse(st.as_str()), Some(st));
        }

        let msg_kinds = [
            SwarmMessageKind::Plan,
            SwarmMessageKind::SkillSelected,
            SwarmMessageKind::Dispatch,
            SwarmMessageKind::Progress,
            SwarmMessageKind::ToolCall,
            SwarmMessageKind::Result,
            SwarmMessageKind::Review,
            SwarmMessageKind::Evaluation,
            SwarmMessageKind::Rework,
            SwarmMessageKind::SkillProposal,
            SwarmMessageKind::Handoff,
            SwarmMessageKind::Compact,
            SwarmMessageKind::Checkpoint,
            SwarmMessageKind::Done,
            SwarmMessageKind::Error,
        ];
        for k in msg_kinds {
            assert_eq!(SwarmMessageKind::parse(k.as_str()), Some(k));
        }

        let layers = [
            SwarmBoardLayer::Session,
            SwarmBoardLayer::Orchestrator,
            SwarmBoardLayer::Wave,
            SwarmBoardLayer::Worker,
            SwarmBoardLayer::Evaluator,
        ];
        for l in layers {
            assert_eq!(SwarmBoardLayer::parse(l.as_str()), Some(l));
        }
    }

    #[test]
    fn swarm_board_meta_and_session_handoff_packet_serde_roundtrip() {
        let empty: SwarmBoardMeta = serde_json::from_str("{}").expect("empty meta");
        assert!(empty.layer.is_none());
        assert_eq!(serde_json::to_string(&empty).unwrap(), "{}");

        let meta = SwarmBoardMeta {
            layer: Some(SwarmBoardLayer::Wave),
            session_turn: Some(2),
            round: Some(1),
            wave_index: Some(0),
            parent_swarm_id: Some("sw-parent".to_string()),
            subtask_key: Some("worker-a".to_string()),
            artifact_count: Some(3),
            before_tokens: Some(1200),
            after_tokens: Some(400),
            stage_reached: Some(2),
            checkpoint_ref: Some("cp-42".to_string()),
        };
        let meta_json = serde_json::to_string(&meta).unwrap();
        let meta_back: SwarmBoardMeta = serde_json::from_str(&meta_json).unwrap();
        assert_eq!(meta_back.layer, Some(SwarmBoardLayer::Wave));
        assert_eq!(meta_back.session_turn, Some(2));
        assert_eq!(meta_back.round, Some(1));
        assert_eq!(meta_back.wave_index, Some(0));
        assert_eq!(meta_back.parent_swarm_id.as_deref(), Some("sw-parent"));
        assert_eq!(meta_back.subtask_key.as_deref(), Some("worker-a"));
        assert_eq!(meta_back.artifact_count, Some(3));
        assert_eq!(meta_back.before_tokens, Some(1200));
        assert_eq!(meta_back.after_tokens, Some(400));
        assert_eq!(meta_back.stage_reached, Some(2));
        assert_eq!(meta_back.checkpoint_ref.as_deref(), Some("cp-42"));

        let packet = SessionHandoffPacket {
            job_id: "job-1".to_string(),
            swarm_id: "sw-1".to_string(),
            session_turn: 3,
            round: 1,
            wave_index: Some(2),
            goal: "Ship report".to_string(),
            completed_subtasks: vec!["extract".to_string()],
            pending_subtasks: vec!["verify".to_string()],
            verified_artifacts: vec!["out/report.docx".to_string()],
            unresolved_findings: vec!["check chart axis".to_string()],
            evaluation_score: Some(88),
            summary: "Draft ready".to_string(),
        };
        let packet_json = serde_json::to_string(&packet).unwrap();
        let packet_back: SessionHandoffPacket = serde_json::from_str(&packet_json).unwrap();
        assert_eq!(packet_back.job_id, "job-1");
        assert_eq!(packet_back.swarm_id, "sw-1");
        assert_eq!(packet_back.session_turn, 3);
        assert_eq!(packet_back.round, 1);
        assert_eq!(packet_back.wave_index, Some(2));
        assert_eq!(packet_back.goal, "Ship report");
        assert_eq!(packet_back.completed_subtasks, vec!["extract".to_string()]);
        assert_eq!(packet_back.pending_subtasks, vec!["verify".to_string()]);
        assert_eq!(packet_back.verified_artifacts, vec!["out/report.docx".to_string()]);
        assert_eq!(packet_back.unresolved_findings, vec!["check chart axis".to_string()]);
        assert_eq!(packet_back.evaluation_score, Some(88));
        assert_eq!(packet_back.summary, "Draft ready");
    }

    #[test]
    fn swarm_plan_task_serde_backward_compatible_and_roundtrips_parallel_fields() {
        let legacy_json = r#"{
            "agentKey": "analyst",
            "name": "Analyst",
            "objective": "Analyze data"
        }"#;
        let legacy: SwarmPlanTask = serde_json::from_str(legacy_json).expect("legacy json");
        assert_eq!(legacy.agent_key, "analyst");
        assert!(legacy.write_scope.is_empty());
        assert_eq!(legacy.concurrency_hint, None);

        let full_json = r#"{
            "agentKey": "writer",
            "name": "Writer",
            "objective": "Draft report",
            "writeScope": ["reports/q4.docx"],
            "concurrencyHint": "isolated_write"
        }"#;
        let full: SwarmPlanTask = serde_json::from_str(full_json).expect("full json");
        assert_eq!(full.write_scope, vec!["reports/q4.docx".to_string()]);
        assert_eq!(full.concurrency_hint.as_deref(), Some("isolated_write"));
    }

    #[test]
    fn swarm_board_filter_serde_roundtrip_and_defaults() {
        let empty: SwarmBoardFilter = serde_json::from_str("{}").expect("empty filter");
        assert!(empty.layer.is_none());
        assert!(empty.kind.is_none());
        assert!(empty.round.is_none());
        assert!(empty.limit.is_none());

        let json = r#"{
            "layer": "wave",
            "kind": "handoff",
            "round": 2,
            "limit": 50
        }"#;
        let filter: SwarmBoardFilter = serde_json::from_str(json).expect("full filter");
        assert_eq!(filter.layer.as_deref(), Some("wave"));
        assert_eq!(filter.kind, Some(SwarmMessageKind::Handoff));
        assert_eq!(filter.round, Some(2));
        assert_eq!(filter.limit, Some(50));

        let roundtrip: SwarmBoardFilter =
            serde_json::from_str(&serde_json::to_string(&filter).unwrap()).unwrap();
        assert_eq!(roundtrip.layer, filter.layer);
        assert_eq!(roundtrip.kind, filter.kind);
        assert_eq!(roundtrip.round, filter.round);
        assert_eq!(roundtrip.limit, filter.limit);
    }
}
