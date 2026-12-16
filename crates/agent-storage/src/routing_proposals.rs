use std::collections::HashSet;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Result, Storage, StorageError, parse_dt};

const ROUTING_PROPOSAL_COLS: &str = "proposal_id, job_id, signal_kind, user_intent_sample, \
    target_tool_full_name, human_readable_summary, proposed_tags_json, \
    proposed_append_description, confidence, status, created_at";

/// Lifecycle status of a self-tuning routing improvement proposal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingProposalStatus {
    #[default]
    Pending,
    Approved,
    Rejected,
    Reverted,
}

impl RoutingProposalStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Reverted => "reverted",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pending" => Some(Self::Pending),
            "approved" => Some(Self::Approved),
            "rejected" => Some(Self::Rejected),
            "reverted" => Some(Self::Reverted),
            _ => None,
        }
    }
}

/// Friction signal category that triggered a routing proposal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrictionSignalKind {
    #[default]
    RetrievalMiss,
    ValidationRetry,
    UserCorrection,
}

impl FrictionSignalKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::RetrievalMiss => "retrieval_miss",
            Self::ValidationRetry => "validation_retry",
            Self::UserCorrection => "user_correction",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "retrieval_miss" => Some(Self::RetrievalMiss),
            "validation_retry" => Some(Self::ValidationRetry),
            "user_correction" => Some(Self::UserCorrection),
            _ => None,
        }
    }
}

/// Persisted self-tuning routing proposal row in SQLite (`routing_proposals`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoutingProposal {
    pub proposal_id: String,
    pub job_id: Option<String>,
    pub signal_kind: FrictionSignalKind,
    pub user_intent_sample: String,
    pub target_tool_full_name: String,
    pub human_readable_summary: String,
    pub proposed_tags: Vec<String>,
    pub proposed_append_description: String,
    pub confidence: f64,
    pub status: RoutingProposalStatus,
    pub created_at: DateTime<Utc>,
}

/// Input payload for inserting or upserting a routing improvement proposal.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NewRoutingProposal {
    pub proposal_id: Option<String>,
    pub job_id: Option<String>,
    pub signal_kind: FrictionSignalKind,
    pub user_intent_sample: String,
    pub target_tool_full_name: String,
    pub human_readable_summary: String,
    pub proposed_tags: Vec<String>,
    pub proposed_append_description: String,
    pub confidence: f64,
    pub status: RoutingProposalStatus,
}

impl NewRoutingProposal {
    /// Creates a new pending [`NewRoutingProposal`] with an auto-generated UUID v4 on insert.
    pub fn new(
        signal_kind: FrictionSignalKind,
        user_intent_sample: impl Into<String>,
        target_tool_full_name: impl Into<String>,
        human_readable_summary: impl Into<String>,
    ) -> Self {
        Self {
            proposal_id: None,
            job_id: None,
            signal_kind,
            user_intent_sample: user_intent_sample.into(),
            target_tool_full_name: target_tool_full_name.into(),
            human_readable_summary: human_readable_summary.into(),
            proposed_tags: Vec::new(),
            proposed_append_description: String::new(),
            confidence: 0.0,
            status: RoutingProposalStatus::Pending,
        }
    }
}

impl Storage {
    /// Inserts a new routing proposal row into `routing_proposals`.
    pub fn insert_routing_proposal(&self, prop: &NewRoutingProposal) -> Result<RoutingProposal> {
        let conn = self.lock_conn()?;
        insert_routing_proposal_with_conn(&conn, prop, prop.status)
    }

    /// Inserts a pending routing proposal or merges into an existing pending proposal for the
    /// same `target_tool_full_name` when either the normalized intent key matches or tags overlap
    /// within the same `job_id`.
    pub fn upsert_pending_routing_proposal(
        &self,
        prop: &NewRoutingProposal,
    ) -> Result<RoutingProposal> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {ROUTING_PROPOSAL_COLS} FROM routing_proposals \
             WHERE status = ?1 AND target_tool_full_name = ?2 \
             ORDER BY created_at DESC, rowid DESC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![
                RoutingProposalStatus::Pending.as_str(),
                prop.target_tool_full_name
            ],
            row_to_routing_proposal,
        )?;
        let mut candidates = Vec::new();
        for row in rows {
            candidates.push(row?);
        }
        drop(stmt);

        let incoming_intent_key = normalize_intent_key(&prop.user_intent_sample);
        let matched = candidates.into_iter().find(|existing| {
            let intent_matches = !incoming_intent_key.is_empty()
                && normalize_intent_key(&existing.user_intent_sample) == incoming_intent_key;
            let same_job_tag_overlap = existing.job_id.is_some()
                && existing.job_id == prop.job_id
                && has_overlapping_tags(&existing.proposed_tags, &prop.proposed_tags);
            intent_matches || same_job_tag_overlap
        });

        let Some(existing) = matched else {
            return insert_routing_proposal_with_conn(&conn, prop, RoutingProposalStatus::Pending);
        };

        let merged_tags = merge_tags_case_insensitive(&existing.proposed_tags, &prop.proposed_tags);
        let merged_tags_json = serde_json::to_string(&merged_tags)?;
        let merged_confidence = max_confidence(existing.confidence, prop.confidence);
        let merged_desc = pick_richer_description(
            &existing.proposed_append_description,
            &prop.proposed_append_description,
        );
        let merged_summary =
            pick_non_empty_summary(&existing.human_readable_summary, &prop.human_readable_summary);
        let merged_job_id = existing.job_id.clone().or_else(|| prop.job_id.clone());

        conn.execute(
            r#"
            UPDATE routing_proposals SET
                job_id = ?2,
                human_readable_summary = ?3,
                proposed_tags_json = ?4,
                proposed_append_description = ?5,
                confidence = ?6
            WHERE proposal_id = ?1
            "#,
            params![
                existing.proposal_id,
                merged_job_id,
                merged_summary,
                merged_tags_json,
                merged_desc,
                merged_confidence,
            ],
        )?;

        Ok(RoutingProposal {
            proposal_id: existing.proposal_id,
            job_id: merged_job_id,
            signal_kind: existing.signal_kind,
            user_intent_sample: existing.user_intent_sample,
            target_tool_full_name: existing.target_tool_full_name,
            human_readable_summary: merged_summary,
            proposed_tags: merged_tags,
            proposed_append_description: merged_desc,
            confidence: merged_confidence,
            status: existing.status,
            created_at: existing.created_at,
        })
    }

    /// Fetches a single routing proposal by `proposal_id`.
    pub fn get_routing_proposal(&self, proposal_id: &str) -> Result<RoutingProposal> {
        let conn = self.lock_conn()?;
        get_routing_proposal_with_conn(&conn, proposal_id)
    }

    /// Lists routing proposals optionally filtered by `status_filter`, newest first.
    pub fn list_routing_proposals(
        &self,
        status_filter: Option<RoutingProposalStatus>,
    ) -> Result<Vec<RoutingProposal>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        match status_filter {
            Some(status) => {
                let sql = format!(
                    "SELECT {ROUTING_PROPOSAL_COLS} FROM routing_proposals \
                     WHERE status = ?1 ORDER BY created_at DESC, rowid DESC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![status.as_str()], row_to_routing_proposal)?;
                for row in rows {
                    out.push(row?);
                }
            }
            None => {
                let sql = format!(
                    "SELECT {ROUTING_PROPOSAL_COLS} FROM routing_proposals \
                     ORDER BY created_at DESC, rowid DESC"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], row_to_routing_proposal)?;
                for row in rows {
                    out.push(row?);
                }
            }
        }
        Ok(out)
    }

    /// Lists all routing proposals associated with `job_id`, newest first.
    pub fn list_routing_proposals_for_job(&self, job_id: &str) -> Result<Vec<RoutingProposal>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {ROUTING_PROPOSAL_COLS} FROM routing_proposals \
             WHERE job_id = ?1 ORDER BY created_at DESC, rowid DESC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![job_id], row_to_routing_proposal)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Updates the status of `proposal_id` and returns the updated [`RoutingProposal`].
    pub fn update_routing_proposal_status(
        &self,
        proposal_id: &str,
        status: RoutingProposalStatus,
    ) -> Result<RoutingProposal> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE routing_proposals SET status = ?2 WHERE proposal_id = ?1",
            params![proposal_id, status.as_str()],
        )?;
        if affected == 0 {
            return Err(StorageError::ProposalNotFound(proposal_id.to_string()));
        }
        get_routing_proposal_with_conn(&conn, proposal_id)
    }
}

fn insert_routing_proposal_with_conn(
    conn: &Connection,
    prop: &NewRoutingProposal,
    status: RoutingProposalStatus,
) -> Result<RoutingProposal> {
    let proposal_id = prop
        .proposal_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let proposed_tags = merge_tags_case_insensitive(&[], &prop.proposed_tags);
    let proposed_tags_json = serde_json::to_string(&proposed_tags)?;
    let confidence = if prop.confidence.is_nan() {
        0.0
    } else {
        prop.confidence
    };
    let created_at = Utc::now();
    let created_at_str = created_at.to_rfc3339();

    conn.execute(
        r#"
        INSERT INTO routing_proposals (
            proposal_id, job_id, signal_kind, user_intent_sample, target_tool_full_name,
            human_readable_summary, proposed_tags_json, proposed_append_description,
            confidence, status, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
        "#,
        params![
            proposal_id,
            prop.job_id,
            prop.signal_kind.as_str(),
            prop.user_intent_sample,
            prop.target_tool_full_name,
            prop.human_readable_summary,
            proposed_tags_json,
            prop.proposed_append_description,
            confidence,
            status.as_str(),
            created_at_str,
        ],
    )?;

    Ok(RoutingProposal {
        proposal_id,
        job_id: prop.job_id.clone(),
        signal_kind: prop.signal_kind,
        user_intent_sample: prop.user_intent_sample.clone(),
        target_tool_full_name: prop.target_tool_full_name.clone(),
        human_readable_summary: prop.human_readable_summary.clone(),
        proposed_tags,
        proposed_append_description: prop.proposed_append_description.clone(),
        confidence,
        status,
        created_at,
    })
}

fn get_routing_proposal_with_conn(conn: &Connection, proposal_id: &str) -> Result<RoutingProposal> {
    let sql = format!("SELECT {ROUTING_PROPOSAL_COLS} FROM routing_proposals WHERE proposal_id = ?1");
    conn.query_row(&sql, params![proposal_id], row_to_routing_proposal)
        .optional()?
        .ok_or_else(|| StorageError::ProposalNotFound(proposal_id.to_string()))
}

fn normalize_intent_key(intent: &str) -> String {
    let mut normalized = String::with_capacity(intent.len());
    let mut prev_space = true;
    for ch in intent.chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                normalized.push(lower);
            }
            prev_space = false;
        } else if !prev_space {
            normalized.push(' ');
            prev_space = true;
        }
    }
    if normalized.ends_with(' ') {
        normalized.pop();
    }
    normalized
}

fn has_overlapping_tags(existing: &[String], incoming: &[String]) -> bool {
    let existing_keys: HashSet<String> = existing
        .iter()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if existing_keys.is_empty() {
        return false;
    }
    incoming.iter().any(|t| {
        let key = t.trim().to_lowercase();
        !key.is_empty() && existing_keys.contains(&key)
    })
}

fn merge_tags_case_insensitive(existing: &[String], incoming: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    for tag in existing.iter().chain(incoming.iter()) {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_lowercase()) {
            merged.push(trimmed.to_string());
        }
    }
    merged
}

fn max_confidence(existing: f64, incoming: f64) -> f64 {
    match (existing.is_nan(), incoming.is_nan()) {
        (true, true) => 0.0,
        (true, false) => incoming,
        (false, true) => existing,
        (false, false) => existing.max(incoming),
    }
}

fn pick_richer_description(existing: &str, incoming: &str) -> String {
    let existing_trimmed = existing.trim();
    let incoming_trimmed = incoming.trim();
    if incoming_trimmed.is_empty() {
        return existing.to_string();
    }
    if existing_trimmed.is_empty()
        || incoming_trimmed.chars().count() > existing_trimmed.chars().count()
    {
        incoming_trimmed.to_string()
    } else {
        existing.to_string()
    }
}

fn pick_non_empty_summary(existing: &str, incoming: &str) -> String {
    let incoming_trimmed = incoming.trim();
    if incoming_trimmed.is_empty() {
        existing.to_string()
    } else {
        incoming_trimmed.to_string()
    }
}

fn row_to_routing_proposal(r: &rusqlite::Row<'_>) -> rusqlite::Result<RoutingProposal> {
    let signal_str: String = r.get(2)?;
    let tags_json: String = r.get(6)?;
    let status_str: String = r.get(9)?;
    let created_str: String = r.get(10)?;

    let signal_kind = FrictionSignalKind::parse(&signal_str).unwrap_or_else(|| {
        tracing::warn!(signal_kind = %signal_str, "unknown friction signal kind in DB; defaulting to retrieval_miss");
        FrictionSignalKind::RetrievalMiss
    });
    let status = RoutingProposalStatus::parse(&status_str).unwrap_or_else(|| {
        tracing::warn!(status = %status_str, "unknown routing proposal status in DB; defaulting to pending");
        RoutingProposalStatus::Pending
    });
    let proposed_tags: Vec<String> = serde_json::from_str(&tags_json).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(err))
    })?;

    Ok(RoutingProposal {
        proposal_id: r.get(0)?,
        job_id: r.get(1)?,
        signal_kind,
        user_intent_sample: r.get(3)?,
        target_tool_full_name: r.get(4)?,
        human_readable_summary: r.get(5)?,
        proposed_tags,
        proposed_append_description: r.get(7)?,
        confidence: r.get(8)?,
        status,
        created_at: parse_dt(&created_str),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_proposal(
        job_id: Option<&str>,
        intent: &str,
        tool: &str,
        tags: &[&str],
    ) -> NewRoutingProposal {
        NewRoutingProposal {
            proposal_id: None,
            job_id: job_id.map(str::to_string),
            signal_kind: FrictionSignalKind::RetrievalMiss,
            user_intent_sample: intent.to_string(),
            target_tool_full_name: tool.to_string(),
            human_readable_summary: "Giúp AI nhận ra công cụ xuất bảng PDF chính xác hơn."
                .to_string(),
            proposed_tags: tags.iter().map(|s| (*s).to_string()).collect(),
            proposed_append_description: "Dùng để trích xuất bảng từ file PDF hóa đơn.".to_string(),
            confidence: 0.82,
            status: RoutingProposalStatus::Pending,
        }
    }

    #[test]
    fn enum_parse_and_serde_roundtrip() {
        assert_eq!(RoutingProposalStatus::Pending.as_str(), "pending");
        assert_eq!(RoutingProposalStatus::Approved.as_str(), "approved");
        assert_eq!(RoutingProposalStatus::Rejected.as_str(), "rejected");
        assert_eq!(RoutingProposalStatus::Reverted.as_str(), "reverted");
        assert_eq!(
            RoutingProposalStatus::parse("Approved"),
            Some(RoutingProposalStatus::Approved)
        );
        assert_eq!(RoutingProposalStatus::parse("unknown"), None);

        let serialized_status = serde_json::to_string(&RoutingProposalStatus::Reverted).unwrap();
        assert_eq!(serialized_status, "\"reverted\"");

        assert_eq!(FrictionSignalKind::RetrievalMiss.as_str(), "retrieval_miss");
        assert_eq!(
            FrictionSignalKind::ValidationRetry.as_str(),
            "validation_retry"
        );
        assert_eq!(FrictionSignalKind::UserCorrection.as_str(), "user_correction");
        assert_eq!(
            FrictionSignalKind::parse("validation_retry"),
            Some(FrictionSignalKind::ValidationRetry)
        );
        assert_eq!(FrictionSignalKind::parse("invalid"), None);

        let serialized_kind = serde_json::to_string(&FrictionSignalKind::UserCorrection).unwrap();
        assert_eq!(serialized_kind, "\"user_correction\"");
    }

    #[test]
    fn routing_proposals_crud_status_transitions_and_sqlite_master_clean() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("proposals.db"), &tmp.path().join("snaps")).unwrap();

        let p1 = storage
            .insert_routing_proposal(&sample_proposal(
                Some("job-1"),
                "Trích xuất bảng hóa đơn PDF",
                "pdf__extract_tables",
                &["hóa đơn", "invoice", "HÓA ĐƠN"],
            ))
            .unwrap();
        assert!(!p1.proposal_id.is_empty());
        assert_eq!(p1.status, RoutingProposalStatus::Pending);
        assert_eq!(p1.proposed_tags, vec!["hóa đơn", "invoice"]);

        let mut p2_input = sample_proposal(
            Some("job-2"),
            "Chỉnh sửa công thức Excel",
            "grid__write_range",
            &["công thức", "formula"],
        );
        p2_input.proposal_id = Some("custom-prop-2".to_string());
        p2_input.signal_kind = FrictionSignalKind::UserCorrection;
        let p2 = storage.insert_routing_proposal(&p2_input).unwrap();
        assert_eq!(p2.proposal_id, "custom-prop-2");
        assert_eq!(p2.signal_kind, FrictionSignalKind::UserCorrection);

        let fetched = storage.get_routing_proposal(&p1.proposal_id).unwrap();
        assert_eq!(fetched.target_tool_full_name, "pdf__extract_tables");
        assert!(matches!(
            storage.get_routing_proposal("missing-id"),
            Err(StorageError::ProposalNotFound(_))
        ));

        assert_eq!(storage.list_routing_proposals(None).unwrap().len(), 2);
        assert_eq!(
            storage
                .list_routing_proposals(Some(RoutingProposalStatus::Pending))
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            storage.list_routing_proposals_for_job("job-1").unwrap().len(),
            1
        );

        // Pending -> Approved -> Reverted
        let approved = storage
            .update_routing_proposal_status(&p1.proposal_id, RoutingProposalStatus::Approved)
            .unwrap();
        assert_eq!(approved.status, RoutingProposalStatus::Approved);
        assert_eq!(
            storage
                .list_routing_proposals(Some(RoutingProposalStatus::Approved))
                .unwrap()
                .len(),
            1
        );

        let reverted = storage
            .update_routing_proposal_status(&p1.proposal_id, RoutingProposalStatus::Reverted)
            .unwrap();
        assert_eq!(reverted.status, RoutingProposalStatus::Reverted);

        // Pending -> Rejected
        let rejected = storage
            .update_routing_proposal_status(&p2.proposal_id, RoutingProposalStatus::Rejected)
            .unwrap();
        assert_eq!(rejected.status, RoutingProposalStatus::Rejected);
        assert!(matches!(
            storage.update_routing_proposal_status("missing-id", RoutingProposalStatus::Approved),
            Err(StorageError::ProposalNotFound(_))
        ));

        // Verify schema + indexes and zero "tool" substring in sqlite_master.
        let master_items: Vec<(String, String)> = storage
            .with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT type, name FROM sqlite_master WHERE type IN ('table', 'view', 'index')",
                )?;
                let rows =
                    stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                let mut items = Vec::new();
                for row in rows {
                    items.push(row?);
                }
                Ok(items)
            })
            .unwrap();
        assert!(
            master_items
                .iter()
                .any(|(t, n)| t == "table" && n == "routing_proposals")
        );
        assert!(
            master_items
                .iter()
                .any(|(t, n)| t == "index" && n == "idx_routing_proposals_status")
        );
        assert!(
            master_items
                .iter()
                .any(|(t, n)| t == "index" && n == "idx_routing_proposals_job")
        );
        for (_, name) in &master_items {
            let lower = name.to_ascii_lowercase();
            let is_expected_tool_table = lower == "mcp_tools"
                || lower.starts_with("idx_mcp_tools_")
                || lower.starts_with("sqlite_autoindex_mcp_tools_")
                || lower == "tool_embeddings"
                || lower.starts_with("idx_tool_embeddings_")
                || lower.starts_with("sqlite_autoindex_tool_embeddings_");
            assert!(
                !lower.contains("tool") || is_expected_tool_table,
                "unexpected tool substring in sqlite_master object: {name}"
            );
        }
    }

    #[test]
    fn upsert_pending_deduplicates_by_normalized_intent_and_same_job_tag_overlap() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("upsert.db"), &tmp.path().join("snaps")).unwrap();

        let first = storage
            .upsert_pending_routing_proposal(&sample_proposal(
                Some("job-10"),
                "Xuất báo cáo PDF!",
                "pdf__extract_tables",
                &["báo cáo", "pdf"],
            ))
            .unwrap();

        // Dedup by normalized intent key across punctuation/case/whitespace differences.
        let mut second_input = sample_proposal(
            Some("job-11"),
            "  xuất   báo cáo   pdf ",
            "pdf__extract_tables",
            &["PDF", "bảng kê"],
        );
        second_input.confidence = 0.94;
        second_input.proposed_append_description =
            "Dùng để trích xuất bảng từ file PDF hóa đơn và đối chiếu công nợ.".to_string();
        second_input.human_readable_summary =
            "Cập nhật từ khóa giúp AI chọn đúng công cụ đọc bảng PDF.".to_string();

        let merged = storage
            .upsert_pending_routing_proposal(&second_input)
            .unwrap();
        assert_eq!(merged.proposal_id, first.proposal_id);
        assert_eq!(merged.proposed_tags, vec!["báo cáo", "pdf", "bảng kê"]);
        assert!((merged.confidence - 0.94).abs() < 1e-9);
        assert_eq!(
            merged.proposed_append_description,
            "Dùng để trích xuất bảng từ file PDF hóa đơn và đối chiếu công nợ."
        );
        assert_eq!(
            merged.human_readable_summary,
            "Cập nhật từ khóa giúp AI chọn đúng công cụ đọc bảng PDF."
        );

        // Dedup by overlapping tags for the same job_id even with a different intent sample.
        let mut third_input = sample_proposal(
            Some("job-10"),
            "Lấy dữ liệu bảng biểu từ chứng từ",
            "pdf__extract_tables",
            &["BẢNG KÊ", "chứng từ"],
        );
        third_input.confidence = 0.65; // lower than 0.94 -> keep 0.94
        third_input.proposed_append_description = "Ngắn hơn".to_string(); // shorter -> keep richer
        third_input.human_readable_summary = "   ".to_string(); // empty -> keep existing

        let merged_again = storage
            .upsert_pending_routing_proposal(&third_input)
            .unwrap();
        assert_eq!(merged_again.proposal_id, first.proposal_id);
        assert_eq!(
            merged_again.proposed_tags,
            vec!["báo cáo", "pdf", "bảng kê", "chứng từ"]
        );
        assert!((merged_again.confidence - 0.94).abs() < 1e-9);
        assert_eq!(
            merged_again.proposed_append_description,
            "Dùng để trích xuất bảng từ file PDF hóa đơn và đối chiếu công nợ."
        );
        assert_eq!(
            merged_again.human_readable_summary,
            "Cập nhật từ khóa giúp AI chọn đúng công cụ đọc bảng PDF."
        );

        // Once approved, a new matching signal creates a fresh pending proposal instead of mutating approved.
        storage
            .update_routing_proposal_status(&first.proposal_id, RoutingProposalStatus::Approved)
            .unwrap();
        let post_approval = storage
            .upsert_pending_routing_proposal(&sample_proposal(
                Some("job-10"),
                "Xuất báo cáo PDF",
                "pdf__extract_tables",
                &["pdf"],
            ))
            .unwrap();
        assert_ne!(post_approval.proposal_id, first.proposal_id);
        assert_eq!(post_approval.status, RoutingProposalStatus::Pending);
        assert_eq!(storage.list_routing_proposals(None).unwrap().len(), 2);
    }

    #[test]
    fn poisoned_mutex_returns_storage_error_lock_poisoned() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(
            &tmp.path().join("poison_rp.db"),
            &tmp.path().join("snaps"),
        )
        .unwrap();

        let poisoned_storage = storage.clone();
        let handle = std::thread::spawn(move || {
            let _guard = poisoned_storage.conn.lock().unwrap();
            panic!("intentional panic to poison mutex");
        });
        assert!(handle.join().is_err());

        let prop = sample_proposal(Some("j"), "intent", "pdf__extract_tables", &["pdf"]);
        assert!(matches!(
            storage.insert_routing_proposal(&prop),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.upsert_pending_routing_proposal(&prop),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.get_routing_proposal("p"),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.list_routing_proposals(None),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.list_routing_proposals_for_job("j"),
            Err(StorageError::LockPoisoned)
        ));
        assert!(matches!(
            storage.update_routing_proposal_status("p", RoutingProposalStatus::Approved),
            Err(StorageError::LockPoisoned)
        ));
    }
}
