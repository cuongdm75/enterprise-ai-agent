use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use agent_storage::normalize_absolute_path;
use agent_types::PermissionTier;
use serde_json::Value;

pub const PATH_ARG_KEYS: &[&str] = &["path", "output", "file", "table_path"];

#[derive(Debug, Clone)]
pub struct PolicyEngine {
    global_tiers: BTreeMap<String, PermissionTier>,
    flow_tiers: BTreeMap<String, PermissionTier>,
    business_servers: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    SnapshotThenAllow { paths: Vec<PathBuf> },
    RequireApproval { reason: String, tainted_guard: bool },
    Denied { reason: String },
}

impl PolicyEngine {
    pub fn new(
        global_tiers: BTreeMap<String, PermissionTier>,
        flow_tiers: BTreeMap<String, PermissionTier>,
    ) -> Self {
        Self {
            global_tiers,
            flow_tiers,
            business_servers: BTreeSet::new(),
        }
    }

    pub fn with_business_servers(
        global_tiers: BTreeMap<String, PermissionTier>,
        flow_tiers: BTreeMap<String, PermissionTier>,
        business_servers: BTreeSet<String>,
    ) -> Self {
        Self {
            global_tiers,
            flow_tiers,
            business_servers,
        }
    }

    pub fn classify(&self, tool_name: &str) -> PermissionTier {
        if let Some(tier) = self.flow_tiers.get(tool_name) {
            return *tier;
        }
        if let Some(tier) = self.global_tiers.get(tool_name) {
            return *tier;
        }

        // Wildcard patterns like "*__delete"
        for (pattern, tier) in self.flow_tiers.iter().chain(self.global_tiers.iter()) {
            if let Some(suffix) = pattern.strip_prefix('*')
                && tool_name.ends_with(suffix)
            {
                return *tier;
            }
        }

        if tool_name == "mail__send" || tool_name.ends_with("__delete") {
            return PermissionTier::ExternalSideEffect;
        }

        let (server, raw_tool) = tool_name
            .split_once("__")
            .map(|(s, t)| (s, t.to_ascii_lowercase()))
            .unwrap_or(("", tool_name.to_ascii_lowercase()));

        let is_read_only = [
            "read", "extract", "list", "get", "search", "find", "query", "describe", "fetch",
            "check", "measure", "inspect", "probe", "validate", "analyze", "compare",
        ]
        .iter()
        .any(|kw| raw_tool.contains(kw));
        if is_read_only {
            return PermissionTier::ReadOnly;
        }

        // External Business MCP write/mutate tools default to Tier 3 ExternalSideEffect.
        if self.business_servers.contains(server) {
            PermissionTier::ExternalSideEffect
        } else {
            PermissionTier::DraftWrite
        }
    }

    pub fn evaluate(
        &self,
        tool_name: &str,
        args: &Value,
        workspace: &Path,
        allowed_input: Option<&Path>,
        tainted: bool,
    ) -> std::result::Result<(PolicyDecision, Value), String> {
        let tier = self.classify(tool_name);
        if tier == PermissionTier::Disabled {
            return Ok((
                PolicyDecision::Denied {
                    reason: format!("Tool `{tool_name}` is Disabled by Policy Engine"),
                },
                args.clone(),
            ));
        }

        let (paths, normalized_args) =
            extract_and_validate_paths(args, workspace, allowed_input, tier)?;

        let decision = match tier {
            PermissionTier::ReadOnly => PolicyDecision::Allow,
            PermissionTier::DraftWrite => PolicyDecision::SnapshotThenAllow { paths },
            PermissionTier::ExternalSideEffect => {
                let reason = if tainted {
                    format!(
                        "TAINTED INPUT GUARD: Job contains untrusted external data and attempted Tier 3 action `{tool_name}`"
                    )
                } else {
                    format!(
                        "Tier 3 ExternalSideEffect action `{tool_name}` requires human approval"
                    )
                };
                PolicyDecision::RequireApproval {
                    reason,
                    tainted_guard: tainted,
                }
            }
            PermissionTier::Disabled => unreachable!("handled above"),
        };
        Ok((decision, normalized_args))
    }
}

pub fn extract_and_validate_paths(
    args: &Value,
    workspace: &Path,
    allowed_input: Option<&Path>,
    tier: PermissionTier,
) -> std::result::Result<(Vec<PathBuf>, Value), String> {
    let ws_canon = normalize_absolute_path(workspace)
        .map_err(|e| format!("failed to canonicalize workspace: {e}"))?;
    let input_canon = allowed_input
        .map(normalize_absolute_path)
        .transpose()
        .map_err(|e| format!("failed to canonicalize input path: {e}"))?;

    let mut out = Vec::new();
    let mut normalized = args.clone();
    let Some(obj) = normalized.as_object_mut() else {
        return Ok((out, normalized));
    };

    let has_separate_output = obj.get("output").and_then(|v| v.as_str()).is_some();

    for key in PATH_ARG_KEYS {
        if let Some(val) = obj.get(*key).and_then(|v| v.as_str()).map(str::to_owned) {
            let raw = Path::new(&val);
            let resolved = if raw.is_absolute() {
                normalize_absolute_path(raw)
            } else {
                normalize_absolute_path(&ws_canon.join(raw))
            }
            .map_err(|e| format!("invalid path `{val}` for `{key}`: {e}"))?;

            let in_workspace = resolved.starts_with(&ws_canon);
            let is_read_arg =
                tier == PermissionTier::ReadOnly || (*key != "output" && has_separate_output);
            let is_allowed_readonly_input =
                is_read_arg && input_canon.as_ref().is_some_and(|inp| &resolved == inp);

            if !in_workspace && !is_allowed_readonly_input {
                return Err(format!(
                    "sandbox violation: path `{val}` resolves to `{}` outside workspace `{}`",
                    resolved.display(),
                    ws_canon.display()
                ));
            }
            obj.insert(
                (*key).to_string(),
                Value::String(resolved.to_string_lossy().to_string()),
            );
            if in_workspace {
                out.push(resolved);
            }
        }
    }
    Ok((out, normalized))
}
