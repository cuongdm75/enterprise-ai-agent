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
            "done" => Some(Self::Done),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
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
            SwarmMessageKind::Done,
            SwarmMessageKind::Error,
        ];
        for k in msg_kinds {
            assert_eq!(SwarmMessageKind::parse(k.as_str()), Some(k));
        }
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
}
