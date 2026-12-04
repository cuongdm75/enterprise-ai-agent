use agent_storage::Storage;
use agent_types::{TaskRecord, ToolSpec};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

pub fn board_tool_specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "board__create_task".to_string(),
        description:
            "Create a proposed task card on the Control Board for human review and assignment."
                .to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "title": {
                    "type": "string",
                    "description": "Short task title"
                },
                "assignee": {
                    "type": "string",
                    "description": "Suggested person or department responsible"
                },
                "priority": {
                    "type": "string",
                    "enum": ["low", "normal", "high", "urgent"],
                    "description": "Task priority level"
                },
                "due": {
                    "type": "string",
                    "description": "Optional deadline in YYYY-MM-DD or RFC3339 format"
                },
                "summary": {
                    "type": "string",
                    "description": "Concise summary of the task and SOP basis"
                },
                "attachments": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Related file names or paths"
                }
            },
            "required": ["title", "assignee", "summary"]
        }),
    }]
}

pub fn execute_board_tool(
    storage: &Storage,
    job_id: &str,
    tool_name: &str,
    args: &Value,
) -> std::result::Result<String, String> {
    match tool_name {
        "board__create_task" => {
            let title = args
                .get("title")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing `title` argument".to_string())?;
            let assignee = args
                .get("assignee")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing `assignee` argument".to_string())?;
            let raw_summary = args
                .get("summary")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing `summary` argument".to_string())?;
            let priority = args
                .get("priority")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| Some("normal".to_string()));

            let due_raw = args.get("due").and_then(|v| v.as_str()).map(str::trim);
            let due_at = due_raw.and_then(parse_due_lenient);
            let summary = match (due_raw, due_at) {
                (Some(raw), None) if !raw.is_empty() => format!("{raw_summary} (Hạn: {raw})"),
                _ => raw_summary.to_string(),
            };

            let attachments: Vec<String> = args
                .get("attachments")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();

            let task_id = Uuid::new_v4().to_string();
            let rec = TaskRecord {
                id: task_id.clone(),
                job_id: job_id.to_string(),
                assignee: assignee.to_string(),
                title: title.to_string(),
                attachment_paths_json: serde_json::to_string(&attachments)
                    .unwrap_or_else(|_| "[]".to_string()),
                status: "proposed".to_string(),
                due_at,
                priority,
                summary: Some(summary),
                created_at: Utc::now(),
            };

            storage
                .insert_task(&rec)
                .map_err(|e| format!("failed to persist board task: {e}"))?;

            Ok(json!({
                "task_id": task_id,
                "status": "proposed",
                "assignee": assignee
            })
            .to_string())
        }
        other => Err(format!("unknown builtin board tool `{other}`")),
    }
}

fn parse_due_lenient(raw: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(d) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        return d
            .and_hms_opt(17, 0, 0)
            .map(|ndt| DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_types::{Job, JobStatus};
    use tempfile::TempDir;

    #[test]
    fn board_create_task_persists_proposed_task() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("state.db"), &tmp.path().join("snaps")).unwrap();
        let now = Utc::now();
        storage
            .create_job(&Job {
                id: "j-board".to_string(),
                title: "Mail".to_string(),
                source: "mail".to_string(),
                flow_id: Some("mail-triage".to_string()),
                workspace: tmp.path().to_string_lossy().to_string(),
                input_path: None,
                status: JobStatus::Executing,
                tainted: true,
                messages_json: "[]".to_string(),
                active_servers_json: "[]".to_string(),
                step_count: 0,
                verify_attempts: 0,
                token_in: 0,
                token_out: 0,
                cost_usd: 0.0,
                last_error: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        let out = execute_board_tool(
            &storage,
            "j-board",
            "board__create_task",
            &json!({
                "title": "Báo giá ABC",
                "assignee": "Phòng Kinh doanh",
                "priority": "high",
                "due": "2026-12-15",
                "summary": "Khách hỏi báo giá",
                "attachments": ["rfq.pdf"]
            }),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["status"], "proposed");

        let tasks = storage.list_tasks("j-board").unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].assignee, "Phòng Kinh doanh");
        assert!(tasks[0].due_at.is_some());
    }
}
