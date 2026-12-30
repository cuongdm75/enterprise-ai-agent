use agent_types::{ClarificationRecord, ClarificationStatus};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;

use crate::{Result, Storage, StorageError, parse_dt};

const CLARIFICATION_COLS: &str = "id, job_id, session_id, round_no, status, domain, reason, \
    questions_json, answers_json, used_defaults, created_at, answered_at";

/// Input payload for creating a structured clarification prompt row in `clarifications`.
#[derive(Debug, Clone)]
pub struct NewClarification {
    pub id: Option<String>,
    pub job_id: String,
    pub session_id: Option<String>,
    pub round_no: i64,
    pub domain: String,
    pub reason: String,
    pub questions_json: String,
}

impl NewClarification {
    pub fn new(
        job_id: impl Into<String>,
        round_no: i64,
        domain: impl Into<String>,
        reason: impl Into<String>,
        questions_json: impl Into<String>,
    ) -> Self {
        Self {
            id: None,
            job_id: job_id.into(),
            session_id: None,
            round_no,
            domain: domain.into(),
            reason: reason.into(),
            questions_json: questions_json.into(),
        }
    }

    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }
}

impl Storage {
    /// Inserts a new pending clarification record for a job.
    pub fn create_clarification(&self, entry: &NewClarification) -> Result<ClarificationRecord> {
        let id = entry
            .id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let created_at = Utc::now();
        let created_str = created_at.to_rfc3339();
        let conn = self.lock_conn()?;
        conn.execute(
            r#"
            INSERT INTO clarifications (
                id, job_id, session_id, round_no, status, domain, reason,
                questions_json, answers_json, used_defaults, created_at, answered_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, 0, ?9, NULL)
            "#,
            params![
                id,
                entry.job_id,
                entry.session_id,
                entry.round_no,
                ClarificationStatus::Pending.as_str(),
                entry.domain,
                entry.reason,
                entry.questions_json,
                created_str,
            ],
        )?;
        Ok(ClarificationRecord {
            id,
            job_id: entry.job_id.clone(),
            session_id: entry.session_id.clone(),
            round_no: entry.round_no,
            status: ClarificationStatus::Pending,
            domain: entry.domain.clone(),
            reason: entry.reason.clone(),
            questions_json: entry.questions_json.clone(),
            answers_json: None,
            used_defaults: false,
            created_at,
            answered_at: None,
        })
    }

    /// Fetches a single clarification record by ID.
    pub fn get_clarification(&self, id: &str) -> Result<Option<ClarificationRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {CLARIFICATION_COLS} FROM clarifications WHERE id = ?1");
        let row = conn
            .query_row(&sql, params![id], row_to_clarification)
            .optional()?;
        Ok(row)
    }

    /// Returns the most recent `pending` clarification for `job_id`, if any.
    pub fn get_pending_clarification(&self, job_id: &str) -> Result<Option<ClarificationRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {CLARIFICATION_COLS} FROM clarifications \
             WHERE job_id = ?1 AND status = 'pending' \
             ORDER BY created_at DESC, rowid DESC LIMIT 1"
        );
        let row = conn
            .query_row(&sql, params![job_id], row_to_clarification)
            .optional()?;
        Ok(row)
    }

    /// Lists all clarification records for `job_id` in chronological order.
    pub fn list_clarifications_for_job(&self, job_id: &str) -> Result<Vec<ClarificationRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {CLARIFICATION_COLS} FROM clarifications \
             WHERE job_id = ?1 \
             ORDER BY round_no ASC, created_at ASC, rowid ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![job_id], row_to_clarification)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Counts how many clarification rounds have been recorded for `job_id`.
    pub fn count_clarification_rounds(&self, job_id: &str) -> Result<i64> {
        let conn = self.lock_conn()?;
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM clarifications WHERE job_id = ?1",
            params![job_id],
            |r| r.get(0),
        )?;
        Ok(count)
    }

    /// Marks a clarification record as `answered` (or `skipped_defaults` when `used_defaults == true`).
    pub fn resolve_clarification(
        &self,
        id: &str,
        answers_json: &str,
        used_defaults: bool,
    ) -> Result<ClarificationRecord> {
        let status = if used_defaults {
            ClarificationStatus::SkippedDefaults
        } else {
            ClarificationStatus::Answered
        };
        let answered_at = Utc::now();
        let answered_str = answered_at.to_rfc3339();
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            r#"
            UPDATE clarifications
            SET status = ?2,
                answers_json = ?3,
                used_defaults = ?4,
                answered_at = ?5
            WHERE id = ?1
            "#,
            params![
                id,
                status.as_str(),
                answers_json,
                if used_defaults { 1 } else { 0 },
                answered_str,
            ],
        )?;
        if affected == 0 {
            return Err(StorageError::ClarificationNotFound(id.to_string()));
        }
        let sql = format!("SELECT {CLARIFICATION_COLS} FROM clarifications WHERE id = ?1");
        let rec = conn.query_row(&sql, params![id], row_to_clarification)?;
        Ok(rec)
    }

    /// Marks all currently `pending` clarifications for `job_id` as `superseded`.
    pub fn supersede_pending_clarifications(&self, job_id: &str) -> Result<usize> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            r#"
            UPDATE clarifications
            SET status = 'superseded',
                answered_at = COALESCE(answered_at, ?2)
            WHERE job_id = ?1 AND status = 'pending'
            "#,
            params![job_id, Utc::now().to_rfc3339()],
        )?;
        Ok(affected)
    }
}

fn row_to_clarification(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClarificationRecord> {
    let status_str: String = r.get(4)?;
    let used_defaults_int: i64 = r.get(9)?;
    let created_str: String = r.get(10)?;
    let answered_opt: Option<String> = r.get(11)?;
    Ok(ClarificationRecord {
        id: r.get(0)?,
        job_id: r.get(1)?,
        session_id: r.get(2)?,
        round_no: r.get(3)?,
        status: ClarificationStatus::parse(&status_str).unwrap_or(ClarificationStatus::Pending),
        domain: r.get(5)?,
        reason: r.get(6)?,
        questions_json: r.get(7)?,
        answers_json: r.get(8)?,
        used_defaults: used_defaults_int != 0,
        created_at: parse_dt(&created_str),
        answered_at: answered_opt.as_deref().map(parse_dt),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_types::{
        ClarificationInputType, ClarificationOption, ClarificationQuestion, Job, JobStatus,
    };
    use tempfile::TempDir;

    fn seed_job(storage: &Storage, job_id: &str) {
        let now = Utc::now();
        storage
            .create_job(&Job {
                id: job_id.to_string(),
                title: "clarify test".to_string(),
                source: "chat".to_string(),
                flow_id: None,
                workspace: "D:\\EAA\\test".to_string(),
                input_path: None,
                status: JobStatus::AwaitingInput,
                tainted: false,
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
    }

    #[test]
    fn clarifications_crud_round_count_defaults_and_supersede() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(&tmp.path().join("eaa_system.db"), &tmp.path().join("snaps"))
            .unwrap();
        seed_job(&storage, "job-clar-1");

        assert!(storage.get_pending_clarification("job-clar-1").unwrap().is_none());
        assert_eq!(storage.count_clarification_rounds("job-clar-1").unwrap(), 0);

        let questions = vec![ClarificationQuestion {
            id: "floor_height_mm".to_string(),
            prompt: "Chiều cao tầng?".to_string(),
            input_type: ClarificationInputType::Select,
            required: true,
            options: vec![ClarificationOption {
                value: "3300".to_string(),
                label: "3.3m".to_string(),
            }],
            default: Some(serde_json::json!("3300")),
            validation: None,
        }];
        let q_json = serde_json::to_string(&questions).unwrap();

        let c1 = storage
            .create_clarification(
                &NewClarification::new("job-clar-1", 1, "cad.draft", "Thiếu chiều cao tầng", &q_json)
                    .with_session_id("sess-1"),
            )
            .unwrap();
        assert_eq!(c1.status, ClarificationStatus::Pending);
        assert_eq!(c1.parse_questions().unwrap(), questions);
        assert_eq!(storage.count_clarification_rounds("job-clar-1").unwrap(), 1);
        assert_eq!(
            storage.get_pending_clarification("job-clar-1").unwrap().unwrap().id,
            c1.id
        );

        let resolved = storage
            .resolve_clarification(&c1.id, r#"{"floor_height_mm":"3300"}"#, false)
            .unwrap();
        assert_eq!(resolved.status, ClarificationStatus::Answered);
        assert!(!resolved.used_defaults);
        assert!(resolved.answered_at.is_some());
        assert!(storage.get_pending_clarification("job-clar-1").unwrap().is_none());

        let c2 = storage
            .create_clarification(&NewClarification::new(
                "job-clar-1",
                2,
                "cad.draft",
                "Chọn hướng mái",
                &q_json,
            ))
            .unwrap();
        let skipped = storage
            .resolve_clarification(&c2.id, r#"{"floor_height_mm":"3300"}"#, true)
            .unwrap();
        assert_eq!(skipped.status, ClarificationStatus::SkippedDefaults);
        assert!(skipped.used_defaults);
        assert_eq!(storage.count_clarification_rounds("job-clar-1").unwrap(), 2);

        let c3 = storage
            .create_clarification(&NewClarification::new(
                "job-clar-1",
                3,
                "cad.draft",
                "Supersede test",
                &q_json,
            ))
            .unwrap();
        assert_eq!(storage.supersede_pending_clarifications("job-clar-1").unwrap(), 1);
        assert_eq!(
            storage.get_clarification(&c3.id).unwrap().unwrap().status,
            ClarificationStatus::Superseded
        );

        let err = storage
            .resolve_clarification("missing-id", "{}", false)
            .unwrap_err();
        assert!(matches!(err, StorageError::ClarificationNotFound(_)));
    }
}
