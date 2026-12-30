use std::collections::{BTreeMap, BTreeSet};

use agent_types::{
    DesignArtifactDelta, DesignArtifactRef, DesignProjectPhase, DesignProjectRecord,
    DesignRevisionDiff, DesignRevisionFieldChange, DesignRevisionRecord,
};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use uuid::Uuid;

use crate::{Result, Storage, StorageError, parse_dt};

const PROJECT_COLS: &str = "id, slug, name, domain, root_path, phase, active_revision_id, \
    latest_manifest_json, created_at, updated_at";

const REVISION_COLS: &str = "id, project_id, rev_no, label, parent_rev_id, phase, job_id, \
    session_id, instruction, manifest_json, artifacts_json, diff_summary_json, created_at";

const MAX_DIFF_CHANGES: usize = 128;

/// Input payload for creating a persistent design project in `design_projects`.
#[derive(Debug, Clone)]
pub struct NewDesignProject {
    pub id: Option<String>,
    pub slug: String,
    pub name: String,
    pub domain: String,
    pub root_path: String,
    pub phase: DesignProjectPhase,
    pub latest_manifest_json: Option<String>,
}

impl NewDesignProject {
    pub fn new(
        slug: impl Into<String>,
        name: impl Into<String>,
        domain: impl Into<String>,
        root_path: impl Into<String>,
    ) -> Self {
        Self {
            id: None,
            slug: slug.into(),
            name: name.into(),
            domain: domain.into(),
            root_path: root_path.into(),
            phase: DesignProjectPhase::Brief,
            latest_manifest_json: None,
        }
    }

    pub fn with_phase(mut self, phase: DesignProjectPhase) -> Self {
        self.phase = phase;
        self
    }

    pub fn with_manifest_json(mut self, manifest_json: impl Into<String>) -> Self {
        self.latest_manifest_json = Some(manifest_json.into());
        self
    }
}

/// Input payload for appending a versioned revision row in `design_revisions`.
#[derive(Debug, Clone)]
pub struct NewDesignRevision {
    pub id: Option<String>,
    pub project_id: String,
    pub label: String,
    pub parent_rev_id: Option<String>,
    pub phase: DesignProjectPhase,
    pub job_id: Option<String>,
    pub session_id: Option<String>,
    pub instruction: String,
    pub manifest_json: String,
    pub artifacts_json: String,
    pub diff_summary_json: Option<String>,
}

impl NewDesignRevision {
    pub fn new(
        project_id: impl Into<String>,
        label: impl Into<String>,
        phase: DesignProjectPhase,
        instruction: impl Into<String>,
        manifest_json: impl Into<String>,
        artifacts_json: impl Into<String>,
    ) -> Self {
        Self {
            id: None,
            project_id: project_id.into(),
            label: label.into(),
            parent_rev_id: None,
            phase,
            job_id: None,
            session_id: None,
            instruction: instruction.into(),
            manifest_json: manifest_json.into(),
            artifacts_json: artifacts_json.into(),
            diff_summary_json: None,
        }
    }

    pub fn with_job_id(mut self, job_id: impl Into<String>) -> Self {
        self.job_id = Some(job_id.into());
        self
    }

    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }
}

impl Storage {
    /// Creates a persistent project container row in `design_projects`.
    pub fn create_design_project(&self, input: &NewDesignProject) -> Result<DesignProjectRecord> {
        let id = input
            .id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("proj_{}", &Uuid::new_v4().to_string()[..12]));
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let conn = self.lock_conn()?;
        conn.execute(
            r#"
            INSERT INTO design_projects (
                id, slug, name, domain, root_path, phase, active_revision_id,
                latest_manifest_json, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, ?8, ?9)
            "#,
            params![
                id,
                input.slug,
                input.name,
                input.domain,
                input.root_path,
                input.phase.as_str(),
                input.latest_manifest_json,
                now_str,
                now_str,
            ],
        )?;
        Ok(DesignProjectRecord {
            id,
            slug: input.slug.clone(),
            name: input.name.clone(),
            domain: input.domain.clone(),
            root_path: input.root_path.clone(),
            phase: input.phase,
            active_revision_id: None,
            latest_manifest_json: input.latest_manifest_json.clone(),
            created_at: now,
            updated_at: now,
        })
    }

    /// Fetches a project by either `id` or `slug`.
    pub fn get_design_project(&self, id_or_slug: &str) -> Result<Option<DesignProjectRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {PROJECT_COLS} FROM design_projects WHERE id = ?1 OR slug = ?1 LIMIT 1"
        );
        let row = conn
            .query_row(&sql, params![id_or_slug], row_to_design_project)
            .optional()?;
        Ok(row)
    }

    /// Lists all design projects, most recently updated first.
    pub fn list_design_projects(&self) -> Result<Vec<DesignProjectRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {PROJECT_COLS} FROM design_projects ORDER BY updated_at DESC, id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_design_project)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Updates a project's workflow phase (`brief | clarifying | detail_2d | detail_3d | iterating | finalized`).
    pub fn update_design_project_phase(
        &self,
        id_or_slug: &str,
        phase: DesignProjectPhase,
    ) -> Result<DesignProjectRecord> {
        let now_str = Utc::now().to_rfc3339();
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE design_projects SET phase = ?2, updated_at = ?3 WHERE id = ?1 OR slug = ?1",
            params![id_or_slug, phase.as_str(), now_str],
        )?;
        if affected == 0 {
            return Err(StorageError::DesignProjectNotFound(
                id_or_slug.to_string(),
            ));
        }
        let sql = format!(
            "SELECT {PROJECT_COLS} FROM design_projects WHERE id = ?1 OR slug = ?1 LIMIT 1"
        );
        let updated = conn.query_row(&sql, params![id_or_slug], row_to_design_project)?;
        Ok(updated)
    }

    /// Atomically appends a new immutable revision (`rev_no = MAX + 1`) and advances
    /// `design_projects.active_revision_id`, `latest_manifest_json`, `phase`, and `updated_at`.
    pub fn append_design_revision(&self, input: &NewDesignRevision) -> Result<DesignRevisionRecord> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;

        let project_row: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT id, active_revision_id FROM design_projects WHERE id = ?1 OR slug = ?1 LIMIT 1",
                params![input.project_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((project_id, current_active_rev_id)) = project_row else {
            return Err(StorageError::DesignProjectNotFound(
                input.project_id.clone(),
            ));
        };

        let next_rev_no: i64 = tx.query_row(
            "SELECT COALESCE(MAX(rev_no), 0) + 1 FROM design_revisions WHERE project_id = ?1",
            params![project_id],
            |r| r.get(0),
        )?;

        let rev_id = input
            .id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("rev_{}_{next_rev_no:03}", &Uuid::new_v4().to_string()[..8]));
        let parent_rev_id = input.parent_rev_id.clone().or(current_active_rev_id);
        let created_at = Utc::now();
        let created_str = created_at.to_rfc3339();

        tx.execute(
            r#"
            INSERT INTO design_revisions (
                id, project_id, rev_no, label, parent_rev_id, phase, job_id, session_id,
                instruction, manifest_json, artifacts_json, diff_summary_json, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
            "#,
            params![
                rev_id,
                project_id,
                next_rev_no,
                input.label,
                parent_rev_id,
                input.phase.as_str(),
                input.job_id,
                input.session_id,
                input.instruction,
                input.manifest_json,
                input.artifacts_json,
                input.diff_summary_json,
                created_str,
            ],
        )?;

        tx.execute(
            r#"
            UPDATE design_projects
            SET active_revision_id = ?2,
                latest_manifest_json = ?3,
                phase = ?4,
                updated_at = ?5
            WHERE id = ?1
            "#,
            params![
                project_id,
                rev_id,
                input.manifest_json,
                input.phase.as_str(),
                created_str,
            ],
        )?;

        tx.commit()?;

        Ok(DesignRevisionRecord {
            id: rev_id,
            project_id,
            rev_no: next_rev_no,
            label: input.label.clone(),
            parent_rev_id,
            phase: input.phase,
            job_id: input.job_id.clone(),
            session_id: input.session_id.clone(),
            instruction: input.instruction.clone(),
            manifest_json: input.manifest_json.clone(),
            artifacts_json: input.artifacts_json.clone(),
            diff_summary_json: input.diff_summary_json.clone(),
            created_at,
        })
    }

    /// Lists all revisions for `project_id` ordered oldest → newest (`rev_no ASC`).
    pub fn list_project_revisions(&self, project_id: &str) -> Result<Vec<DesignRevisionRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {REVISION_COLS} FROM design_revisions \
             WHERE project_id = ?1 ORDER BY rev_no ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![project_id], row_to_design_revision)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Returns only the newest revision (`ORDER BY rev_no DESC LIMIT 1`) for `project_id`.
    pub fn get_latest_project_revision(
        &self,
        project_id: &str,
    ) -> Result<Option<DesignRevisionRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {REVISION_COLS} FROM design_revisions \
             WHERE project_id = ?1 ORDER BY rev_no DESC LIMIT 1"
        );
        let row = conn
            .query_row(&sql, params![project_id], row_to_design_revision)
            .optional()?;
        Ok(row)
    }

    /// Returns the total number of revisions stored for `project_id` without loading manifests.
    pub fn count_project_revisions(&self, project_id: &str) -> Result<i64> {
        let conn = self.lock_conn()?;
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM design_revisions WHERE project_id = ?1",
            params![project_id],
            |r| r.get(0),
        )?;
        Ok(count)
    }

    /// Fetches a specific revision by `(project_id, rev_no)`.
    pub fn get_project_revision(
        &self,
        project_id: &str,
        rev_no: i64,
    ) -> Result<Option<DesignRevisionRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {REVISION_COLS} FROM design_revisions \
             WHERE project_id = ?1 AND rev_no = ?2 LIMIT 1"
        );
        let row = conn
            .query_row(&sql, params![project_id, rev_no], row_to_design_revision)
            .optional()?;
        Ok(row)
    }

    /// Fetches a specific revision by its primary key ID.
    pub fn get_project_revision_by_id(&self, revision_id: &str) -> Result<Option<DesignRevisionRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {REVISION_COLS} FROM design_revisions WHERE id = ?1 LIMIT 1");
        let row = conn
            .query_row(&sql, params![revision_id], row_to_design_revision)
            .optional()?;
        Ok(row)
    }

    /// Computes a structured JSON manifest diff + artifact blake3/bytes delta between `rev_a` and `rev_b`.
    pub fn diff_project_revisions(
        &self,
        project_id: &str,
        rev_a: i64,
        rev_b: i64,
    ) -> Result<DesignRevisionDiff> {
        let a = self
            .get_project_revision(project_id, rev_a)?
            .ok_or_else(|| StorageError::DesignRevisionNotFound(format!("{project_id}@v{rev_a}")))?;
        let b = self
            .get_project_revision(project_id, rev_b)?
            .ok_or_else(|| StorageError::DesignRevisionNotFound(format!("{project_id}@v{rev_b}")))?;

        let val_a: Value = serde_json::from_str(&a.manifest_json)?;
        let val_b: Value = serde_json::from_str(&b.manifest_json)?;
        let mut changed_fields = Vec::new();
        diff_json_values("", &val_a, &val_b, &mut changed_fields);

        let arts_a: Vec<DesignArtifactRef> =
            serde_json::from_str(&a.artifacts_json).unwrap_or_default();
        let arts_b: Vec<DesignArtifactRef> =
            serde_json::from_str(&b.artifacts_json).unwrap_or_default();
        let artifact_deltas = diff_artifact_lists(&arts_a, &arts_b);

        let summary = if changed_fields.is_empty() && artifact_deltas.is_empty() {
            format!("v{rev_a} → v{rev_b}: no changes")
        } else {
            format!(
                "v{rev_a} → v{rev_b}: {} manifest field(s) changed, {} artifact delta(s)",
                changed_fields.len(),
                artifact_deltas.len()
            )
        };

        Ok(DesignRevisionDiff {
            project_id: project_id.to_string(),
            from_rev_no: rev_a,
            to_rev_no: rev_b,
            changed_fields,
            artifact_deltas,
            summary,
        })
    }

    /// Creates a **non-destructive forward-revert revision** (`v<N+1>-revert-to-v<target>`)
    /// restoring the target revision's manifest and artifact references while preserving full
    /// revision history and keeping the project open and editable.
    pub fn record_revert_revision(
        &self,
        project_id: &str,
        target_rev_no: i64,
        job_id: Option<&str>,
        session_id: Option<&str>,
    ) -> Result<DesignRevisionRecord> {
        let project = self
            .get_design_project(project_id)?
            .ok_or_else(|| StorageError::DesignProjectNotFound(project_id.to_string()))?;
        let target = self
            .get_project_revision(&project.id, target_rev_no)?
            .ok_or_else(|| {
                StorageError::DesignRevisionNotFound(format!("{}@v{target_rev_no}", project.id))
            })?;

        let current_rev = match project.active_revision_id.as_deref() {
            Some(rid) => self.get_project_revision_by_id(rid)?,
            None => None,
        };
        let diff_summary_json = current_rev.and_then(|cur| {
            self.diff_project_revisions(&project.id, cur.rev_no, target_rev_no)
                .ok()
                .and_then(|d| serde_json::to_string(&d).ok())
        });

        let mut rev = NewDesignRevision::new(
            &project.id,
            format!("revert-to-v{target_rev_no}"),
            target.phase,
            format!("Revert project to revision v{target_rev_no} ({})", target.label),
            &target.manifest_json,
            &target.artifacts_json,
        );
        rev.parent_rev_id = project.active_revision_id;
        rev.job_id = job_id.map(str::to_string);
        rev.session_id = session_id.map(str::to_string);
        rev.diff_summary_json = diff_summary_json;
        self.append_design_revision(&rev)
    }

    /// Links a job (and any associated `chat_sessions` row) to a persistent `design_projects` row.
    pub fn link_job_to_project(&self, job_id: &str, project_id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        let exists: Option<String> = conn
            .query_row(
                "SELECT id FROM design_projects WHERE id = ?1 OR slug = ?1 LIMIT 1",
                params![project_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(canonical_project_id) = exists else {
            return Err(StorageError::DesignProjectNotFound(project_id.to_string()));
        };
        let affected = conn.execute(
            "UPDATE jobs SET project_id = ?2, updated_at = ?3 WHERE id = ?1",
            params![job_id, canonical_project_id, Utc::now().to_rfc3339()],
        )?;
        if affected == 0 {
            return Err(StorageError::JobNotFound(job_id.to_string()));
        }
        conn.execute(
            "UPDATE chat_sessions SET project_id = ?2, updated_at = ?3 WHERE id = ?1 OR job_id = ?1",
            params![job_id, canonical_project_id, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }
}

fn diff_json_values(
    prefix: &str,
    a: &Value,
    b: &Value,
    out: &mut Vec<DesignRevisionFieldChange>,
) {
    if out.len() >= MAX_DIFF_CHANGES || a == b {
        return;
    }
    match (a, b) {
        (Value::Object(map_a), Value::Object(map_b)) => {
            let mut keys: BTreeSet<&str> = BTreeSet::new();
            for k in map_a.keys() {
                keys.insert(k.as_str());
            }
            for k in map_b.keys() {
                keys.insert(k.as_str());
            }
            for k in keys {
                let path = if prefix.is_empty() {
                    k.to_string()
                } else {
                    format!("{prefix}.{k}")
                };
                match (map_a.get(k), map_b.get(k)) {
                    (Some(va), Some(vb)) => diff_json_values(&path, va, vb, out),
                    (Some(va), None) => out.push(DesignRevisionFieldChange {
                        path,
                        before: va.clone(),
                        after: Value::Null,
                    }),
                    (None, Some(vb)) => out.push(DesignRevisionFieldChange {
                        path,
                        before: Value::Null,
                        after: vb.clone(),
                    }),
                    (None, None) => {}
                }
                if out.len() >= MAX_DIFF_CHANGES {
                    return;
                }
            }
        }
        (Value::Array(arr_a), Value::Array(arr_b)) => {
            let max_len = arr_a.len().max(arr_b.len());
            for idx in 0..max_len {
                let path = format!("{prefix}[{idx}]");
                match (arr_a.get(idx), arr_b.get(idx)) {
                    (Some(va), Some(vb)) => diff_json_values(&path, va, vb, out),
                    (Some(va), None) => out.push(DesignRevisionFieldChange {
                        path,
                        before: va.clone(),
                        after: Value::Null,
                    }),
                    (None, Some(vb)) => out.push(DesignRevisionFieldChange {
                        path,
                        before: Value::Null,
                        after: vb.clone(),
                    }),
                    (None, None) => {}
                }
                if out.len() >= MAX_DIFF_CHANGES {
                    return;
                }
            }
        }
        _ => out.push(DesignRevisionFieldChange {
            path: if prefix.is_empty() {
                "$".to_string()
            } else {
                prefix.to_string()
            },
            before: a.clone(),
            after: b.clone(),
        }),
    }
}

fn diff_artifact_lists(
    a: &[DesignArtifactRef],
    b: &[DesignArtifactRef],
) -> Vec<DesignArtifactDelta> {
    let map_a: BTreeMap<&str, &DesignArtifactRef> =
        a.iter().map(|item| (item.rel_path.as_str(), item)).collect();
    let map_b: BTreeMap<&str, &DesignArtifactRef> =
        b.iter().map(|item| (item.rel_path.as_str(), item)).collect();
    let mut keys: BTreeSet<&str> = BTreeSet::new();
    keys.extend(map_a.keys().copied());
    keys.extend(map_b.keys().copied());

    let mut deltas = Vec::new();
    for rel_path in keys {
        match (map_a.get(rel_path), map_b.get(rel_path)) {
            (None, Some(nb)) => deltas.push(DesignArtifactDelta {
                rel_path: rel_path.to_string(),
                kind: nb.kind.clone(),
                status: "added".to_string(),
                bytes_before: None,
                bytes_after: Some(nb.bytes),
                blake3_changed: true,
            }),
            (Some(oa), None) => deltas.push(DesignArtifactDelta {
                rel_path: rel_path.to_string(),
                kind: oa.kind.clone(),
                status: "removed".to_string(),
                bytes_before: Some(oa.bytes),
                bytes_after: None,
                blake3_changed: true,
            }),
            (Some(oa), Some(nb)) => {
                let hash_changed = oa.blake3 != nb.blake3 || oa.bytes != nb.bytes;
                if hash_changed {
                    deltas.push(DesignArtifactDelta {
                        rel_path: rel_path.to_string(),
                        kind: nb.kind.clone(),
                        status: "modified".to_string(),
                        bytes_before: Some(oa.bytes),
                        bytes_after: Some(nb.bytes),
                        blake3_changed: oa.blake3 != nb.blake3,
                    });
                }
            }
            (None, None) => {}
        }
    }
    deltas
}

fn row_to_design_project(r: &rusqlite::Row<'_>) -> rusqlite::Result<DesignProjectRecord> {
    let phase_str: String = r.get(5)?;
    let created_str: String = r.get(8)?;
    let updated_str: String = r.get(9)?;
    Ok(DesignProjectRecord {
        id: r.get(0)?,
        slug: r.get(1)?,
        name: r.get(2)?,
        domain: r.get(3)?,
        root_path: r.get(4)?,
        phase: DesignProjectPhase::parse(&phase_str).unwrap_or(DesignProjectPhase::Brief),
        active_revision_id: r.get(6)?,
        latest_manifest_json: r.get(7)?,
        created_at: parse_dt(&created_str),
        updated_at: parse_dt(&updated_str),
    })
}

fn row_to_design_revision(r: &rusqlite::Row<'_>) -> rusqlite::Result<DesignRevisionRecord> {
    let phase_str: String = r.get(5)?;
    let created_str: String = r.get(12)?;
    Ok(DesignRevisionRecord {
        id: r.get(0)?,
        project_id: r.get(1)?,
        rev_no: r.get(2)?,
        label: r.get(3)?,
        parent_rev_id: r.get(4)?,
        phase: DesignProjectPhase::parse(&phase_str).unwrap_or(DesignProjectPhase::Brief),
        job_id: r.get(6)?,
        session_id: r.get(7)?,
        instruction: r.get(8)?,
        manifest_json: r.get(9)?,
        artifacts_json: r.get(10)?,
        diff_summary_json: r.get(11)?,
        created_at: parse_dt(&created_str),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_types::{Job, JobStatus};
    use tempfile::TempDir;

    fn seed_job(storage: &Storage, job_id: &str) {
        let now = Utc::now();
        storage
            .create_job(&Job {
                id: job_id.to_string(),
                title: "house project".to_string(),
                source: "chat".to_string(),
                flow_id: None,
                workspace: "D:\\EAA\\projects\\nha-8x24".to_string(),
                input_path: None,
                status: JobStatus::Completed,
                tainted: false,
                messages_json: "[]".to_string(),
                active_servers_json: r#"["cad"]"#.to_string(),
                step_count: 2,
                verify_attempts: 0,
                token_in: 100,
                token_out: 200,
                cost_usd: 0.0,
                last_error: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
    }

    #[test]
    fn design_projects_revisions_diff_forward_revert_and_job_link() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(&tmp.path().join("eaa_system.db"), &tmp.path().join("snaps"))
            .unwrap();
        seed_job(&storage, "job-p1");

        let proj = storage
            .create_design_project(
                &NewDesignProject::new(
                    "nha-8x24-demo",
                    "Nhà ống 2 tầng 8x24m",
                    "cad.house",
                    "D:\\EAA\\projects\\nha-8x24-demo",
                )
                .with_phase(DesignProjectPhase::Brief),
            )
            .unwrap();

        // Lookup by slug and id both work.
        assert_eq!(
            storage.get_design_project("nha-8x24-demo").unwrap().unwrap().id,
            proj.id
        );
        assert_eq!(storage.list_design_projects().unwrap().len(), 1);

        storage.link_job_to_project("job-p1", &proj.slug).unwrap();
        let linked_proj_id: Option<String> = storage
            .with_conn(|c| {
                Ok(c.query_row(
                    "SELECT project_id FROM jobs WHERE id = ?1",
                    params!["job-p1"],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(linked_proj_id.as_deref(), Some(proj.id.as_str()));

        let v1_manifest = serde_json::json!({
            "schema_version": 1,
            "plot": { "width": 8000, "length": 24000 },
            "stairs": [{ "id": "main_stair", "side": "right" }]
        })
        .to_string();
        let v1_arts = serde_json::to_string(&vec![DesignArtifactRef {
            kind: "dxf".to_string(),
            rel_path: "current/floorplan.dxf".to_string(),
            blake3: Some("aaa111".to_string()),
            bytes: 1000,
        }])
        .unwrap();

        let v1 = storage
            .append_design_revision(
                &NewDesignRevision::new(
                    &proj.id,
                    "detail-2d",
                    DesignProjectPhase::Detail2d,
                    "vẽ nhà 2 tầng 8x24m",
                    &v1_manifest,
                    &v1_arts,
                )
                .with_job_id("job-p1"),
            )
            .unwrap();
        assert_eq!(v1.rev_no, 1);
        assert_eq!(v1.parent_rev_id, None);

        let v2_manifest = serde_json::json!({
            "schema_version": 1,
            "plot": { "width": 8000, "length": 24000 },
            "stairs": [{ "id": "main_stair", "side": "left" }]
        })
        .to_string();
        let v2_arts = serde_json::to_string(&vec![
            DesignArtifactRef {
                kind: "dxf".to_string(),
                rel_path: "current/floorplan.dxf".to_string(),
                blake3: Some("bbb222".to_string()),
                bytes: 1200,
            },
            DesignArtifactRef {
                kind: "png".to_string(),
                rel_path: "current/preview.png".to_string(),
                blake3: Some("ccc333".to_string()),
                bytes: 90000,
            },
        ])
        .unwrap();

        let v2 = storage
            .append_design_revision(&NewDesignRevision::new(
                &proj.id,
                "move-stair-left",
                DesignProjectPhase::Iterating,
                "đổi cầu thang sang bên trái",
                &v2_manifest,
                &v2_arts,
            ))
            .unwrap();
        assert_eq!(v2.rev_no, 2);
        assert_eq!(v2.parent_rev_id.as_deref(), Some(v1.id.as_str()));

        let diff = storage.diff_project_revisions(&proj.id, 1, 2).unwrap();
        assert_eq!(diff.changed_fields.len(), 1);
        assert_eq!(diff.changed_fields[0].path, "stairs[0].side");
        assert_eq!(diff.changed_fields[0].before, serde_json::json!("right"));
        assert_eq!(diff.changed_fields[0].after, serde_json::json!("left"));
        assert_eq!(diff.artifact_deltas.len(), 2);

        // Forward-revert to v1 creates v3 while keeping v1 and v2 intact.
        let v3 = storage
            .record_revert_revision(&proj.id, 1, Some("job-p1"), Some("sess-2"))
            .unwrap();
        assert_eq!(v3.rev_no, 3);
        assert_eq!(v3.label, "revert-to-v1");
        assert_eq!(v3.parent_rev_id.as_deref(), Some(v2.id.as_str()));
        assert_eq!(v3.manifest_json, v1_manifest);
        assert!(v3.diff_summary_json.is_some());
        assert_eq!(storage.list_project_revisions(&proj.id).unwrap().len(), 3);

        let after_revert = storage.get_design_project(&proj.id).unwrap().unwrap();
        assert_eq!(after_revert.active_revision_id.as_deref(), Some(v3.id.as_str()));
        assert_eq!(after_revert.phase, DesignProjectPhase::Detail2d);

        let finalized = storage
            .update_design_project_phase(&proj.id, DesignProjectPhase::Finalized)
            .unwrap();
        assert_eq!(finalized.phase, DesignProjectPhase::Finalized);
    }
}
