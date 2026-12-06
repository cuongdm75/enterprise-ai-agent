use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

fn default_true() -> bool {
    true
}

fn default_skill_version() -> String {
    "1.0.0".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillFrontmatter {
    pub name: String,
    pub description: String,
    #[serde(default, alias = "allowed-tools")]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default, alias = "argument-hint")]
    pub argument_hint: Option<String>,
    #[serde(default = "default_true", alias = "user-invocable")]
    pub user_invocable: bool,
    #[serde(default, alias = "disable-model-invocation")]
    pub disable_model_invocation: bool,
    #[serde(default = "default_skill_version")]
    pub version: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillDocument {
    pub id: String,
    pub frontmatter: SkillFrontmatter,
    pub body: String,
    pub raw_markdown: String,
    pub file_path: String,
    pub source: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveSkillInput {
    pub id: Option<String>,
    pub raw_markdown: Option<String>,
    pub frontmatter: Option<SkillFrontmatter>,
    pub body: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillImprovementProposal {
    pub id: String,
    pub swarm_id: String,
    pub skill_name: String,
    pub is_new_skill: bool,
    pub title: String,
    pub rationale: String,
    pub diff_summary: String,
    pub proposed_content: String,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub decided_at: Option<DateTime<Utc>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_frontmatter_aliases_and_defaults() {
        let json = serde_json::json!({
            "name": "pdf-extract",
            "description": "Extract tables from PDF",
            "allowed-tools": ["filesystem.read_file"],
            "argument-hint": "<path>",
            "user-invocable": false,
            "disable-model-invocation": true
        });
        let fm: SkillFrontmatter = serde_json::from_value(json).unwrap();
        assert_eq!(fm.name, "pdf-extract");
        assert_eq!(fm.allowed_tools, vec!["filesystem.read_file"]);
        assert_eq!(fm.argument_hint.as_deref(), Some("<path>"));
        assert!(!fm.user_invocable);
        assert!(fm.disable_model_invocation);
        assert_eq!(fm.version, "1.0.0");
        assert!(fm.enabled);

        let serialized = serde_json::to_value(&fm).unwrap();
        assert!(serialized.get("allowedTools").is_some());
        assert!(serialized.get("userInvocable").is_some());
    }
}
