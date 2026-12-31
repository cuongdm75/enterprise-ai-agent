use agent_types::{
    SkillImprovementProposal, SwarmAgentNode, SwarmAgentRole, SwarmAgentStatus, SwarmBoardFilter,
    SwarmBoardLayer, SwarmDetailDto, SwarmMessage, SwarmMessageKind, SwarmPlan, SwarmRun,
    SwarmStatus,
};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::{Result, Storage, StorageError, parse_dt};

const ACTIVE_SWARM_STATUSES_SQL: &str =
    "('analyzing', 'planning', 'executing', 'reviewing', 'evaluating', 'reworking', 'improving_skills')";

const SWARM_RUN_COLS: &str = "id, job_id, user_prompt, goal, status, plan_json, selected_skills_json, \
    rework_round, max_rework_rounds, evaluation_score, evaluation_summary, final_output, \
    token_in, token_out, created_at, updated_at";

const SWARM_AGENT_COLS: &str = "id, swarm_id, agent_key, name, role, status, assigned_skills_json, \
    servers_json, depends_on_json, objective, attempt, output_summary, artifacts_json, error, \
    token_in, token_out, started_at, finished_at, model";

const SWARM_MESSAGE_COLS: &str =
    "id, swarm_id, from_agent, to_agent, kind, content, metadata_json, created_at";

const SKILL_PROPOSAL_COLS: &str = "id, swarm_id, skill_name, is_new_skill, title, rationale, \
    diff_summary, proposed_content, status, created_at, decided_at";

impl Storage {
    pub fn create_swarm_run(&self, run: &SwarmRun) -> Result<()> {
        let plan_json = run.plan.as_ref().map(serde_json::to_string).transpose()?;
        let selected_skills_json = serde_json::to_string(&run.selected_skills)?;

        self.with_conn(|conn| {
            conn.execute(
                r#"
                INSERT INTO swarm_runs (
                    id, job_id, user_prompt, goal, status, plan_json, selected_skills_json,
                    rework_round, max_rework_rounds, evaluation_score, evaluation_summary,
                    final_output, token_in, token_out, created_at, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                "#,
                params![
                    run.id,
                    run.job_id,
                    run.user_prompt,
                    run.goal,
                    run.status.as_str(),
                    plan_json,
                    selected_skills_json,
                    run.rework_round,
                    run.max_rework_rounds,
                    run.evaluation_score,
                    run.evaluation_summary,
                    run.final_output,
                    run.token_in,
                    run.token_out,
                    run.created_at.to_rfc3339(),
                    run.updated_at.to_rfc3339(),
                ],
            )?;
            let _ = crate::chat_logs::ensure_swarm_chat_session_conn(conn, run)?;
            Ok(())
        })
    }

    pub fn update_swarm_run(&self, run: &SwarmRun) -> Result<()> {
        let plan_json = run.plan.as_ref().map(serde_json::to_string).transpose()?;
        let selected_skills_json = serde_json::to_string(&run.selected_skills)?;

        let now_str = Utc::now().to_rfc3339();
        self.with_conn(|conn| {
            let affected = conn.execute(
                r#"
                UPDATE swarm_runs SET
                    job_id = ?2,
                    user_prompt = ?3,
                    goal = ?4,
                    status = ?5,
                    plan_json = ?6,
                    selected_skills_json = ?7,
                    rework_round = ?8,
                    max_rework_rounds = ?9,
                    evaluation_score = ?10,
                    evaluation_summary = ?11,
                    final_output = ?12,
                    token_in = ?13,
                    token_out = ?14,
                    updated_at = ?15
                WHERE id = ?1
                "#,
                params![
                    run.id,
                    run.job_id,
                    run.user_prompt,
                    run.goal,
                    run.status.as_str(),
                    plan_json,
                    selected_skills_json,
                    run.rework_round,
                    run.max_rework_rounds,
                    run.evaluation_score,
                    run.evaluation_summary,
                    run.final_output,
                    run.token_in,
                    run.token_out,
                    now_str,
                ],
            )?;
            if affected == 0 {
                return Err(StorageError::SwarmNotFound(run.id.clone()));
            }
            let session_key = if run.job_id.trim().is_empty() {
                run.id.as_str()
            } else {
                run.job_id.as_str()
            };
            conn.execute(
                "UPDATE chat_sessions SET updated_at = ?2 WHERE id = ?1 OR job_id = ?1",
                params![session_key, now_str],
            )?;
            Ok(())
        })
    }

    pub fn get_swarm_run(&self, swarm_id: &str) -> Result<SwarmRun> {
        self.with_conn(|conn| query_swarm_run(conn, swarm_id))
    }

    pub fn get_swarm_run_by_job(&self, job_id: &str) -> Result<Option<SwarmRun>> {
        self.with_conn(|conn| {
            let sql = format!(
                "SELECT {SWARM_RUN_COLS} FROM swarm_runs WHERE job_id = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 1"
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            stmt.query_row(params![job_id], row_to_swarm_run)
                .optional()
                .map_err(StorageError::from)
        })
    }

    pub fn list_swarm_runs_by_job(&self, job_id: &str) -> Result<Vec<SwarmRun>> {
        self.with_conn(|conn| {
            let sql = format!(
                "SELECT {SWARM_RUN_COLS} FROM swarm_runs WHERE job_id = ?1 ORDER BY created_at ASC, rowid ASC"
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(params![job_id], row_to_swarm_run)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn list_swarm_runs(&self) -> Result<Vec<SwarmRun>> {
        self.with_conn(|conn| {
            let sql = format!(
                "SELECT {SWARM_RUN_COLS} FROM swarm_runs ORDER BY created_at DESC, rowid DESC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], row_to_swarm_run)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Returns distinct `job_id`s that have at least one row in `swarm_runs`.
    pub fn list_swarm_job_ids(&self) -> Result<std::collections::HashSet<String>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare_cached("SELECT DISTINCT job_id FROM swarm_runs")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            let mut out = std::collections::HashSet::new();
            for row in rows {
                out.insert(row?);
            }
            Ok(out)
        })
    }

    /// Fetches completed swarm runs meeting `min_score` in bounded pages.
    pub fn list_completed_swarm_runs_page(
        &self,
        min_score: i64,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<SwarmRun>> {
        self.with_conn(|conn| {
            let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
            let offset_i64 = i64::try_from(offset).unwrap_or(i64::MAX);
            let sql = format!(
                "SELECT {SWARM_RUN_COLS} FROM swarm_runs \
                 WHERE status = 'completed' AND evaluation_score IS NOT NULL AND evaluation_score >= ?1 \
                 ORDER BY created_at DESC, rowid DESC LIMIT ?2 OFFSET ?3"
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(params![min_score, limit_i64, offset_i64], row_to_swarm_run)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Counts swarm runs that are not completed or score below `min_score`.
    pub fn count_failed_or_low_swarm_runs(&self, min_score: i64) -> Result<usize> {
        self.with_conn(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM swarm_runs \
                 WHERE status != 'completed' OR evaluation_score IS NULL OR evaluation_score < ?1",
                params![min_score],
                |r| r.get(0),
            )?;
            Ok(count.max(0) as usize)
        })
    }

    pub fn upsert_swarm_agent(&self, agent: &SwarmAgentNode) -> Result<()> {
        let assigned_skills_json = serde_json::to_string(&agent.assigned_skills)?;
        let servers_json = serde_json::to_string(&agent.servers)?;
        let depends_on_json = serde_json::to_string(&agent.depends_on)?;
        let artifacts_json = serde_json::to_string(&agent.artifacts)?;

        self.with_conn(|conn| {
            conn.execute(
                r#"
                INSERT INTO swarm_agents (
                    id, swarm_id, agent_key, name, role, status,
                    assigned_skills_json, servers_json, depends_on_json,
                    objective, attempt, output_summary, artifacts_json,
                    error, token_in, token_out, started_at, finished_at, model
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
                ON CONFLICT(id) DO UPDATE SET
                    swarm_id = excluded.swarm_id,
                    agent_key = excluded.agent_key,
                    name = excluded.name,
                    role = excluded.role,
                    status = excluded.status,
                    assigned_skills_json = excluded.assigned_skills_json,
                    servers_json = excluded.servers_json,
                    depends_on_json = excluded.depends_on_json,
                    objective = excluded.objective,
                    attempt = excluded.attempt,
                    output_summary = excluded.output_summary,
                    artifacts_json = excluded.artifacts_json,
                    error = excluded.error,
                    token_in = excluded.token_in,
                    token_out = excluded.token_out,
                    started_at = excluded.started_at,
                    finished_at = excluded.finished_at,
                    model = excluded.model
                "#,
                params![
                    agent.id,
                    agent.swarm_id,
                    agent.agent_key,
                    agent.name,
                    agent.role.as_str(),
                    agent.status.as_str(),
                    assigned_skills_json,
                    servers_json,
                    depends_on_json,
                    agent.objective,
                    agent.attempt,
                    agent.output_summary,
                    artifacts_json,
                    agent.error,
                    agent.token_in,
                    agent.token_out,
                    agent.started_at.map(|d| d.to_rfc3339()),
                    agent.finished_at.map(|d| d.to_rfc3339()),
                    agent.model,
                ],
            )?;
            Ok(())
        })
    }

    pub fn list_swarm_agents(&self, swarm_id: &str) -> Result<Vec<SwarmAgentNode>> {
        self.with_conn(|conn| query_swarm_agents(conn, swarm_id))
    }

    pub fn add_swarm_agent_tokens(
        &self,
        swarm_id: &str,
        agent_key: &str,
        delta_in: i64,
        delta_out: i64,
    ) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                r#"
                UPDATE swarm_agents
                SET token_in = token_in + ?3,
                    token_out = token_out + ?4
                WHERE swarm_id = ?1 AND agent_key = ?2
                "#,
                params![swarm_id, agent_key, delta_in, delta_out],
            )?;
            Ok(())
        })
    }

    pub fn add_swarm_run_tokens(
        &self,
        swarm_id: &str,
        delta_in: i64,
        delta_out: i64,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let affected = tx.execute(
                r#"
                UPDATE swarm_runs
                SET token_in = token_in + ?2,
                    token_out = token_out + ?3,
                    updated_at = ?4
                WHERE id = ?1
                "#,
                params![swarm_id, delta_in, delta_out, &now],
            )?;
            if affected == 0 {
                return Err(StorageError::SwarmNotFound(swarm_id.to_string()));
            }
            let job_id: String = tx.query_row(
                "SELECT job_id FROM swarm_runs WHERE id = ?1",
                params![swarm_id],
                |r| r.get(0),
            )?;
            tx.execute(
                r#"
                UPDATE jobs
                SET token_in = token_in + ?2,
                    token_out = token_out + ?3,
                    updated_at = ?4
                WHERE id = ?1
                "#,
                params![job_id, delta_in, delta_out, &now],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn append_swarm_message(
        &self,
        swarm_id: &str,
        from_agent: &str,
        to_agent: &str,
        kind: SwarmMessageKind,
        content: &str,
        metadata: Option<&Value>,
    ) -> Result<SwarmMessage> {
        let created_at = Utc::now();
        let metadata_json = metadata.map(serde_json::to_string).transpose()?;

        self.with_conn(|conn| {
            conn.execute(
                r#"
                INSERT INTO swarm_messages (
                    swarm_id, from_agent, to_agent, kind, content, metadata_json, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                "#,
                params![
                    swarm_id,
                    from_agent,
                    to_agent,
                    kind.as_str(),
                    content,
                    metadata_json,
                    created_at.to_rfc3339(),
                ],
            )?;
            let id = conn.last_insert_rowid();
            Ok(SwarmMessage {
                id,
                swarm_id: swarm_id.to_string(),
                from_agent: from_agent.to_string(),
                to_agent: to_agent.to_string(),
                kind,
                content: content.to_string(),
                metadata: metadata.cloned(),
                created_at,
            })
        })
    }

    pub fn list_swarm_messages(&self, swarm_id: &str) -> Result<Vec<SwarmMessage>> {
        self.with_conn(|conn| query_swarm_messages(conn, swarm_id))
    }

    pub fn list_swarm_messages_filtered(
        &self,
        swarm_id: &str,
        filter: &SwarmBoardFilter,
    ) -> Result<Vec<SwarmMessage>> {
        let mut messages = self.with_conn(|conn| match filter.kind {
            Some(kind) => {
                let sql = format!(
                    "SELECT {SWARM_MESSAGE_COLS} FROM swarm_messages \
                     WHERE swarm_id = ?1 AND kind = ?2 \
                     ORDER BY id ASC"
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                let rows = stmt.query_map(params![swarm_id, kind.as_str()], row_to_swarm_message)?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                Ok(out)
            }
            None => query_swarm_messages(conn, swarm_id),
        })?;

        let target_layer = filter
            .layer
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());

        if target_layer.is_some() || filter.round.is_some() {
            messages.retain(|msg| {
                if let Some(ref layer) = target_layer
                    && !matches_swarm_message_layer(msg, layer)
                {
                    return false;
                }
                if let Some(round) = filter.round {
                    let msg_round = msg
                        .metadata
                        .as_ref()
                        .and_then(|m| m.get("round"))
                        .and_then(Value::as_i64);
                    if msg_round != Some(round) {
                        return false;
                    }
                }
                true
            });
        }

        if let Some(n) = filter.limit
            && n > 0
            && messages.len() > n
        {
            let drain_count = messages.len() - n;
            messages.drain(..drain_count);
        }

        Ok(messages)
    }

    pub fn list_swarm_messages_by_kinds(
        &self,
        swarm_id: &str,
        kinds: &[SwarmMessageKind],
    ) -> Result<Vec<SwarmMessage>> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        self.with_conn(|conn| {
            let placeholders = (0..kinds.len())
                .map(|i| format!("?{}", i + 2))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "SELECT {SWARM_MESSAGE_COLS} FROM swarm_messages \
                 WHERE swarm_id = ?1 AND kind IN ({placeholders}) \
                 ORDER BY id ASC"
            );
            let mut param_values: Vec<String> = Vec::with_capacity(kinds.len() + 1);
            param_values.push(swarm_id.to_string());
            for kind in kinds {
                param_values.push(kind.as_str().to_string());
            }
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(
                rusqlite::params_from_iter(param_values.iter()),
                row_to_swarm_message,
            )?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn list_latest_handoffs_for_job(
        &self,
        job_id: &str,
        limit: usize,
    ) -> Result<Vec<SwarmMessage>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        self.with_conn(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT swarm_messages.id, swarm_messages.swarm_id, swarm_messages.from_agent, \
                 swarm_messages.to_agent, swarm_messages.kind, swarm_messages.content, \
                 swarm_messages.metadata_json, swarm_messages.created_at \
                 FROM swarm_messages \
                 INNER JOIN swarm_runs ON swarm_messages.swarm_id = swarm_runs.id \
                 WHERE swarm_runs.job_id = ?1 \
                   AND swarm_messages.kind IN ('handoff', 'checkpoint') \
                 ORDER BY swarm_messages.created_at DESC, swarm_messages.id DESC \
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![job_id, limit_i64], row_to_swarm_message)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn create_skill_proposal(&self, p: &SkillImprovementProposal) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                r#"
                INSERT INTO skill_proposals (
                    id, swarm_id, skill_name, is_new_skill, title, rationale,
                    diff_summary, proposed_content, status, created_at, decided_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                "#,
                params![
                    p.id,
                    p.swarm_id,
                    p.skill_name,
                    if p.is_new_skill { 1 } else { 0 },
                    p.title,
                    p.rationale,
                    p.diff_summary,
                    p.proposed_content,
                    p.status,
                    p.created_at.to_rfc3339(),
                    p.decided_at.map(|d| d.to_rfc3339()),
                ],
            )?;
            Ok(())
        })
    }

    pub fn get_skill_proposal(&self, proposal_id: &str) -> Result<SkillImprovementProposal> {
        self.with_conn(|conn| {
            let sql = format!("SELECT {SKILL_PROPOSAL_COLS} FROM skill_proposals WHERE id = ?1");
            conn.query_row(&sql, params![proposal_id], row_to_skill_proposal)
                .optional()?
                .ok_or_else(|| StorageError::ProposalNotFound(proposal_id.to_string()))
        })
    }

    pub fn list_skill_proposals(
        &self,
        swarm_id: Option<&str>,
    ) -> Result<Vec<SkillImprovementProposal>> {
        self.with_conn(|conn| query_skill_proposals(conn, swarm_id))
    }

    pub fn update_skill_proposal_status(&self, proposal_id: &str, status: &str) -> Result<()> {
        let decided_at = if status == "pending" {
            None
        } else {
            Some(Utc::now().to_rfc3339())
        };

        self.with_conn(|conn| {
            let affected = conn.execute(
                "UPDATE skill_proposals SET status = ?2, decided_at = ?3 WHERE id = ?1",
                params![proposal_id, status, decided_at],
            )?;
            if affected == 0 {
                return Err(StorageError::ProposalNotFound(proposal_id.to_string()));
            }
            Ok(())
        })
    }

    pub fn update_skill_proposal_content(
        &self,
        proposal_id: &str,
        proposed_content: &str,
        title: Option<&str>,
    ) -> Result<SkillImprovementProposal> {
        self.with_conn(|conn| {
            let affected = if let Some(new_title) = title.map(str::trim).filter(|t| !t.is_empty()) {
                conn.execute(
                    "UPDATE skill_proposals SET proposed_content = ?2, title = ?3 WHERE id = ?1",
                    params![proposal_id, proposed_content, new_title],
                )?
            } else {
                conn.execute(
                    "UPDATE skill_proposals SET proposed_content = ?2 WHERE id = ?1",
                    params![proposal_id, proposed_content],
                )?
            };
            if affected == 0 {
                return Err(StorageError::ProposalNotFound(proposal_id.to_string()));
            }
            let sql = format!("SELECT {SKILL_PROPOSAL_COLS} FROM skill_proposals WHERE id = ?1");
            conn.query_row(&sql, params![proposal_id], row_to_skill_proposal)
                .optional()?
                .ok_or_else(|| StorageError::ProposalNotFound(proposal_id.to_string()))
        })
    }

    pub fn get_swarm_detail(&self, swarm_id: &str) -> Result<SwarmDetailDto> {
        self.with_conn(|conn| {
            let run = query_swarm_run(conn, swarm_id)?;
            let agents = query_swarm_agents(conn, swarm_id)?;
            let messages = query_swarm_messages(conn, swarm_id)?;
            let proposals = query_skill_proposals(conn, Some(swarm_id))?;
            Ok(SwarmDetailDto {
                run,
                agents,
                messages,
                proposals,
            })
        })
    }

    pub fn recover_orphaned_swarms(&self) -> Result<usize> {
        let now = Utc::now().to_rfc3339();
        self.with_conn(|conn| {
            let agent_sql = format!(
                r#"
                UPDATE swarm_agents
                SET status = 'failed',
                    error = COALESCE(error, 'Interrupted while running'),
                    finished_at = COALESCE(finished_at, ?1)
                WHERE status IN ('queued', 'thinking', 'running', 'reviewing', 'reworking')
                  AND swarm_id IN (
                      SELECT id FROM swarm_runs WHERE status IN {ACTIVE_SWARM_STATUSES_SQL} OR status = 'failed'
                  )
                "#
            );
            conn.execute(&agent_sql, params![&now])?;

            conn.execute(
                r#"
                UPDATE swarm_agents
                SET status = 'skipped',
                    finished_at = COALESCE(finished_at, ?1)
                WHERE status IN ('queued', 'thinking', 'running', 'reviewing', 'reworking')
                  AND swarm_id IN (
                      SELECT id FROM swarm_runs WHERE status = 'cancelled'
                  )
                "#,
                params![&now],
            )?;

            let run_sql = format!(
                r#"
                UPDATE swarm_runs
                SET status = 'failed',
                    updated_at = ?1
                WHERE status IN {ACTIVE_SWARM_STATUSES_SQL}
                "#
            );
            let affected = conn.execute(&run_sql, params![&now])?;
            Ok(affected)
        })
    }
}

fn query_swarm_run(conn: &Connection, swarm_id: &str) -> Result<SwarmRun> {
    let sql = format!("SELECT {SWARM_RUN_COLS} FROM swarm_runs WHERE id = ?1");
    conn.query_row(&sql, params![swarm_id], row_to_swarm_run)
        .optional()?
        .ok_or_else(|| StorageError::SwarmNotFound(swarm_id.to_string()))
}

fn query_swarm_agents(conn: &Connection, swarm_id: &str) -> Result<Vec<SwarmAgentNode>> {
    let sql =
        format!("SELECT {SWARM_AGENT_COLS} FROM swarm_agents WHERE swarm_id = ?1 ORDER BY rowid ASC");
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params![swarm_id], row_to_swarm_agent)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub(crate) fn query_swarm_agents_by_job(
    conn: &Connection,
    job_id: &str,
) -> Result<Vec<SwarmAgentNode>> {
    let mut run_stmt = conn.prepare_cached(
        "SELECT id FROM swarm_runs WHERE job_id = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 1",
    )?;
    let swarm_id: Option<String> = run_stmt
        .query_row(params![job_id], |r| r.get(0))
        .optional()?;
    match swarm_id {
        Some(sid) => query_swarm_agents(conn, &sid),
        None => Ok(Vec::new()),
    }
}

fn query_swarm_messages(conn: &Connection, swarm_id: &str) -> Result<Vec<SwarmMessage>> {
    let sql = format!(
        "SELECT {SWARM_MESSAGE_COLS} FROM swarm_messages WHERE swarm_id = ?1 ORDER BY id ASC"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params![swarm_id], row_to_swarm_message)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn infer_swarm_message_layer(msg: &SwarmMessage) -> &'static str {
    if let Some(explicit) = msg
        .metadata
        .as_ref()
        .and_then(|m| m.get("layer"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some(parsed) = SwarmBoardLayer::parse(&explicit.to_ascii_lowercase())
    {
        return parsed.as_str();
    }

    let from_lower = msg.from_agent.to_ascii_lowercase();
    let to_lower = msg.to_agent.to_ascii_lowercase();
    let meta = msg.metadata.as_ref();
    let has_session_turn = meta
        .and_then(|m| m.get("sessionTurn"))
        .and_then(Value::as_i64)
        .is_some();
    let has_wave_index = meta
        .and_then(|m| m.get("waveIndex"))
        .and_then(Value::as_i64)
        .is_some();

    if from_lower.contains("session") || to_lower.contains("session") || has_session_turn {
        return SwarmBoardLayer::Session.as_str();
    }
    if from_lower.contains("evaluator")
        || matches!(
            msg.kind,
            SwarmMessageKind::Evaluation | SwarmMessageKind::Review | SwarmMessageKind::Rework
        )
    {
        return SwarmBoardLayer::Evaluator.as_str();
    }
    if from_lower.contains("wave") || to_lower.contains("wave") || has_wave_index {
        return SwarmBoardLayer::Wave.as_str();
    }
    if from_lower.contains("orchestrator")
        || from_lower == "system"
        || matches!(
            msg.kind,
            SwarmMessageKind::Plan
                | SwarmMessageKind::SkillSelected
                | SwarmMessageKind::Dispatch
                | SwarmMessageKind::Done
        )
    {
        return SwarmBoardLayer::Orchestrator.as_str();
    }
    if matches!(
        msg.kind,
        SwarmMessageKind::ToolCall | SwarmMessageKind::Progress | SwarmMessageKind::Result
    ) {
        return SwarmBoardLayer::Worker.as_str();
    }
    SwarmBoardLayer::Orchestrator.as_str()
}

fn matches_swarm_message_layer(msg: &SwarmMessage, target_layer_lower: &str) -> bool {
    let actual_lower = msg
        .metadata
        .as_ref()
        .and_then(|m| m.get("layer"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| infer_swarm_message_layer(msg).to_string());
    actual_lower == target_layer_lower
}

fn query_skill_proposals(
    conn: &Connection,
    swarm_id: Option<&str>,
) -> Result<Vec<SkillImprovementProposal>> {
    let mut out = Vec::new();
    match swarm_id {
        Some(sid) => {
            let sql = format!(
                "SELECT {SKILL_PROPOSAL_COLS} FROM skill_proposals WHERE swarm_id = ?1 ORDER BY created_at DESC, rowid DESC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![sid], row_to_skill_proposal)?;
            for row in rows {
                out.push(row?);
            }
        }
        None => {
            let sql = format!(
                "SELECT {SKILL_PROPOSAL_COLS} FROM skill_proposals ORDER BY created_at DESC, rowid DESC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], row_to_skill_proposal)?;
            for row in rows {
                out.push(row?);
            }
        }
    }
    Ok(out)
}

fn parse_string_vec(json_str: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(json_str).unwrap_or_default()
}

fn row_to_swarm_run(r: &rusqlite::Row<'_>) -> rusqlite::Result<SwarmRun> {
    let status_str: String = r.get(4)?;
    let plan_json: Option<String> = r.get(5)?;
    let selected_skills_json: String = r.get(6)?;
    let created_str: String = r.get(14)?;
    let updated_str: String = r.get(15)?;

    Ok(SwarmRun {
        id: r.get(0)?,
        job_id: r.get(1)?,
        user_prompt: r.get(2)?,
        goal: r.get(3)?,
        status: SwarmStatus::parse(&status_str).unwrap_or(SwarmStatus::Failed),
        plan: plan_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<SwarmPlan>(s).ok()),
        selected_skills: parse_string_vec(&selected_skills_json),
        rework_round: r.get(7)?,
        max_rework_rounds: r.get(8)?,
        evaluation_score: r.get(9)?,
        evaluation_summary: r.get(10)?,
        final_output: r.get(11)?,
        token_in: r.get(12)?,
        token_out: r.get(13)?,
        created_at: parse_dt(&created_str),
        updated_at: parse_dt(&updated_str),
    })
}

fn row_to_swarm_agent(r: &rusqlite::Row<'_>) -> rusqlite::Result<SwarmAgentNode> {
    let role_str: String = r.get(4)?;
    let status_str: String = r.get(5)?;
    let assigned_skills_json: String = r.get(6)?;
    let servers_json: String = r.get(7)?;
    let depends_on_json: String = r.get(8)?;
    let artifacts_json: String = r.get(12)?;
    let started_str: Option<String> = r.get(16)?;
    let finished_str: Option<String> = r.get(17)?;

    Ok(SwarmAgentNode {
        id: r.get(0)?,
        swarm_id: r.get(1)?,
        agent_key: r.get(2)?,
        name: r.get(3)?,
        role: SwarmAgentRole::parse(&role_str).unwrap_or(SwarmAgentRole::Subagent),
        status: SwarmAgentStatus::parse(&status_str).unwrap_or(SwarmAgentStatus::Failed),
        assigned_skills: parse_string_vec(&assigned_skills_json),
        servers: parse_string_vec(&servers_json),
        depends_on: parse_string_vec(&depends_on_json),
        objective: r.get(9)?,
        attempt: r.get(10)?,
        output_summary: r.get(11)?,
        artifacts: parse_string_vec(&artifacts_json),
        error: r.get(13)?,
        token_in: r.get(14)?,
        token_out: r.get(15)?,
        started_at: started_str.as_deref().map(parse_dt),
        finished_at: finished_str.as_deref().map(parse_dt),
        model: r.get(18)?,
    })
}

fn row_to_swarm_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<SwarmMessage> {
    let kind_str: String = r.get(4)?;
    let metadata_json: Option<String> = r.get(6)?;
    let created_str: String = r.get(7)?;

    Ok(SwarmMessage {
        id: r.get(0)?,
        swarm_id: r.get(1)?,
        from_agent: r.get(2)?,
        to_agent: r.get(3)?,
        kind: SwarmMessageKind::parse(&kind_str).unwrap_or(SwarmMessageKind::Progress),
        content: r.get(5)?,
        metadata: metadata_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok()),
        created_at: parse_dt(&created_str),
    })
}

fn row_to_skill_proposal(r: &rusqlite::Row<'_>) -> rusqlite::Result<SkillImprovementProposal> {
    let is_new_int: i64 = r.get(3)?;
    let created_str: String = r.get(9)?;
    let decided_str: Option<String> = r.get(10)?;

    Ok(SkillImprovementProposal {
        id: r.get(0)?,
        swarm_id: r.get(1)?,
        skill_name: r.get(2)?,
        is_new_skill: is_new_int != 0,
        title: r.get(4)?,
        rationale: r.get(5)?,
        diff_summary: r.get(6)?,
        proposed_content: r.get(7)?,
        status: r.get(8)?,
        created_at: parse_dt(&created_str),
        decided_at: decided_str.as_deref().map(parse_dt),
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use agent_types::{Job, JobStatus, SwarmAgentNode, SwarmAgentRole, SwarmAgentStatus, SwarmRun, SwarmStatus};
    use chrono::Utc;
    use tempfile::TempDir;

    use super::*;

    fn test_job(id: &str, ws: &Path) -> Job {
        let now = Utc::now();
        Job {
            id: id.to_string(),
            title: "Swarm parent job".to_string(),
            source: "cli".to_string(),
            flow_id: None,
            workspace: ws.to_string_lossy().to_string(),
            input_path: None,
            status: JobStatus::Executing,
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
        }
    }

    fn test_swarm_run(id: &str, job_id: &str) -> SwarmRun {
        let now = Utc::now();
        SwarmRun {
            id: id.to_string(),
            job_id: job_id.to_string(),
            user_prompt: "Run swarm".to_string(),
            goal: "Complete task".to_string(),
            status: SwarmStatus::Executing,
            plan: None,
            selected_skills: vec![],
            rework_round: 0,
            max_rework_rounds: 2,
            evaluation_score: None,
            evaluation_summary: None,
            final_output: None,
            token_in: 0,
            token_out: 0,
            created_at: now,
            updated_at: now,
        }
    }

    fn test_swarm_agent(swarm_id: &str, agent_key: &str) -> SwarmAgentNode {
        SwarmAgentNode {
            id: format!("{swarm_id}:{agent_key}"),
            swarm_id: swarm_id.to_string(),
            agent_key: agent_key.to_string(),
            name: agent_key.to_string(),
            role: SwarmAgentRole::Subagent,
            status: SwarmAgentStatus::Running,
            model: None,
            assigned_skills: vec![],
            servers: vec![],
            depends_on: vec![],
            objective: "Work".to_string(),
            attempt: 1,
            output_summary: None,
            artifacts: vec![],
            error: None,
            token_in: 0,
            token_out: 0,
            started_at: Some(Utc::now()),
            finished_at: None,
        }
    }

    #[test]
    fn add_swarm_agent_tokens_increments_atomically() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("agent_tok.db"), &tmp.path().join("snaps")).unwrap();

        storage
            .create_swarm_run(&test_swarm_run("sw-a1", "job-a1"))
            .unwrap();
        storage
            .upsert_swarm_agent(&test_swarm_agent("sw-a1", "worker-1"))
            .unwrap();

        storage
            .add_swarm_agent_tokens("sw-a1", "worker-1", 120, 45)
            .unwrap();
        storage
            .add_swarm_agent_tokens("sw-a1", "worker-1", 80, 15)
            .unwrap();

        let agents = storage.list_swarm_agents("sw-a1").unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].token_in, 200);
        assert_eq!(agents[0].token_out, 60);
    }

    #[test]
    fn add_swarm_run_tokens_increments_and_syncs_parent_job() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        let storage =
            Storage::open(&tmp.path().join("run_tok.db"), &tmp.path().join("snaps")).unwrap();

        let mut parent = test_job("job-parent", &ws);
        parent.token_in = 50;
        parent.token_out = 10;
        storage.create_job(&parent).unwrap();
        storage
            .create_swarm_run(&test_swarm_run("sw-r1", "job-parent"))
            .unwrap();

        storage.add_swarm_run_tokens("sw-r1", 300, 110).unwrap();
        storage.add_swarm_run_tokens("sw-r1", 200, 90).unwrap();

        let run = storage.get_swarm_run("sw-r1").unwrap();
        assert_eq!(run.token_in, 500);
        assert_eq!(run.token_out, 200);

        let synced_job = storage.get_job("job-parent").unwrap();
        assert_eq!(synced_job.token_in, 550);
        assert_eq!(synced_job.token_out, 210);

        assert!(matches!(
            storage.add_swarm_run_tokens("missing-swarm", 10, 5),
            Err(StorageError::SwarmNotFound(_))
        ));
    }

    #[test]
    fn recover_orphaned_swarms_cleans_up_stuck_agents_on_failed_and_cancelled_runs() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("orphan.db"), &tmp.path().join("snaps")).unwrap();

        let mut failed_run = test_swarm_run("sw-fail", "job-fail");
        failed_run.status = SwarmStatus::Failed;
        storage.create_swarm_run(&failed_run).unwrap();
        storage
            .upsert_swarm_agent(&test_swarm_agent("sw-fail", "stuck-worker"))
            .unwrap();

        let mut cancelled_run = test_swarm_run("sw-can", "job-can");
        cancelled_run.status = SwarmStatus::Cancelled;
        storage.create_swarm_run(&cancelled_run).unwrap();
        storage
            .upsert_swarm_agent(&test_swarm_agent("sw-can", "stuck-can"))
            .unwrap();

        storage.recover_orphaned_swarms().unwrap();

        let fail_agents = storage.list_swarm_agents("sw-fail").unwrap();
        assert_eq!(fail_agents[0].status, SwarmAgentStatus::Failed);
        assert!(fail_agents[0].finished_at.is_some());

        let can_agents = storage.list_swarm_agents("sw-can").unwrap();
        assert_eq!(can_agents[0].status, SwarmAgentStatus::Skipped);
        assert!(can_agents[0].finished_at.is_some());
    }

    #[test]
    fn swarm_agent_model_roundtrip_and_legacy_migration() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("swarm_model.db");
        let snaps = tmp.path().join("snaps");
        fs::create_dir_all(&snaps).unwrap();

        // Simulate legacy swarm_agents table without `model` column.
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE swarm_runs (
                    id TEXT PRIMARY KEY,
                    job_id TEXT NOT NULL,
                    user_prompt TEXT NOT NULL,
                    goal TEXT NOT NULL,
                    status TEXT NOT NULL,
                    plan_json TEXT,
                    selected_skills_json TEXT NOT NULL,
                    rework_round INTEGER NOT NULL DEFAULT 0,
                    max_rework_rounds INTEGER NOT NULL DEFAULT 2,
                    evaluation_score INTEGER,
                    evaluation_summary TEXT,
                    final_output TEXT,
                    token_in INTEGER NOT NULL DEFAULT 0,
                    token_out INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE TABLE swarm_agents (
                    id TEXT PRIMARY KEY,
                    swarm_id TEXT NOT NULL REFERENCES swarm_runs(id) ON DELETE CASCADE,
                    agent_key TEXT NOT NULL,
                    name TEXT NOT NULL,
                    role TEXT NOT NULL,
                    status TEXT NOT NULL,
                    assigned_skills_json TEXT NOT NULL,
                    servers_json TEXT NOT NULL,
                    depends_on_json TEXT NOT NULL,
                    objective TEXT NOT NULL,
                    attempt INTEGER NOT NULL DEFAULT 1,
                    output_summary TEXT,
                    artifacts_json TEXT NOT NULL,
                    error TEXT,
                    token_in INTEGER NOT NULL DEFAULT 0,
                    token_out INTEGER NOT NULL DEFAULT 0,
                    started_at TEXT,
                    finished_at TEXT
                );
                "#,
            )
            .unwrap();
        }

        // Opening Storage runs idempotent migration (and second open stays idempotent).
        let storage = Storage::open(&db_path, &snaps).unwrap();
        drop(storage);
        let storage = Storage::open(&db_path, &snaps).unwrap();

        storage
            .create_swarm_run(&test_swarm_run("sw-mod", "job-mod"))
            .unwrap();

        let mut agent = test_swarm_agent("sw-mod", "vision-worker");
        agent.model = Some("qwen3-vl:8b".to_string());
        storage.upsert_swarm_agent(&agent).unwrap();

        let loaded = storage.list_swarm_agents("sw-mod").unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].model.as_deref(), Some("qwen3-vl:8b"));

        // Update model via ON CONFLICT DO UPDATE.
        agent.model = Some("gpt-oss:120b".to_string());
        storage.upsert_swarm_agent(&agent).unwrap();
        let updated = storage.list_swarm_agents("sw-mod").unwrap();
        assert_eq!(updated[0].model.as_deref(), Some("gpt-oss:120b"));

        // Clear model back to None.
        agent.model = None;
        storage.upsert_swarm_agent(&agent).unwrap();
        let cleared = storage.list_swarm_agents("sw-mod").unwrap();
        assert_eq!(cleared[0].model, None);
    }

    #[test]
    fn update_skill_proposal_content_persists_edits() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("state.db");
        let snaps = tmp.path().join("snaps");
        let storage = Storage::open(&db_path, &snaps).unwrap();

        storage
            .create_swarm_run(&test_swarm_run("sw-prop", "job-prop"))
            .unwrap();

        let proposal = SkillImprovementProposal {
            id: "prop-1".to_string(),
            swarm_id: "sw-prop".to_string(),
            skill_name: "report-writer".to_string(),
            is_new_skill: false,
            title: "Original title".to_string(),
            rationale: "Improve formatting".to_string(),
            diff_summary: "Add executive summary".to_string(),
            proposed_content: "# Original\nContent".to_string(),
            status: "pending".to_string(),
            created_at: Utc::now(),
            decided_at: None,
        };
        storage.create_skill_proposal(&proposal).unwrap();

        let updated = storage
            .update_skill_proposal_content(
                "prop-1",
                "# Edited\nBetter content",
                Some("Updated title"),
            )
            .unwrap();
        assert_eq!(updated.proposed_content, "# Edited\nBetter content");
        assert_eq!(updated.title, "Updated title");
        assert_eq!(updated.status, "pending");

        let reloaded = storage.get_skill_proposal("prop-1").unwrap();
        assert_eq!(reloaded.proposed_content, "# Edited\nBetter content");
        assert_eq!(reloaded.title, "Updated title");
    }

    #[test]
    fn swarm_handoff_compact_checkpoint_messages_filter_and_latest_for_job() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("handoffs.db"), &tmp.path().join("snaps")).unwrap();

        storage
            .create_swarm_run(&test_swarm_run("sw-j1-a", "job-1"))
            .unwrap();
        storage
            .create_swarm_run(&test_swarm_run("sw-j1-b", "job-1"))
            .unwrap();
        storage
            .create_swarm_run(&test_swarm_run("sw-j2-a", "job-2"))
            .unwrap();

        let meta = serde_json::json!({
            "layer": "wave",
            "waveIndex": 0,
            "beforeTokens": 900,
            "afterTokens": 300
        });

        let m_plan = storage
            .append_swarm_message(
                "sw-j1-a",
                "orchestrator",
                "all",
                SwarmMessageKind::Plan,
                "plan body",
                None,
            )
            .unwrap();
        let m_compact = storage
            .append_swarm_message(
                "sw-j1-a",
                "orchestrator",
                "orchestrator",
                SwarmMessageKind::Compact,
                "compacted summary",
                Some(&meta),
            )
            .unwrap();
        let m_handoff_1 = storage
            .append_swarm_message(
                "sw-j1-a",
                "worker-1",
                "orchestrator",
                SwarmMessageKind::Handoff,
                "handoff 1",
                Some(&meta),
            )
            .unwrap();
        let m_checkpoint_1 = storage
            .append_swarm_message(
                "sw-j1-b",
                "orchestrator",
                "session",
                SwarmMessageKind::Checkpoint,
                "checkpoint 1",
                Some(&meta),
            )
            .unwrap();
        let _m_other_job = storage
            .append_swarm_message(
                "sw-j2-a",
                "orchestrator",
                "session",
                SwarmMessageKind::Handoff,
                "other job handoff",
                None,
            )
            .unwrap();
        let m_handoff_2 = storage
            .append_swarm_message(
                "sw-j1-b",
                "evaluator",
                "session",
                SwarmMessageKind::Handoff,
                "handoff 2",
                None,
            )
            .unwrap();

        // Verify persistence of new kinds and metadata.
        let all_a = storage.list_swarm_messages("sw-j1-a").unwrap();
        assert_eq!(all_a.len(), 3);
        assert_eq!(all_a[0].id, m_plan.id);
        assert_eq!(all_a[1].kind, SwarmMessageKind::Compact);
        assert_eq!(all_a[1].metadata, Some(meta.clone()));
        assert_eq!(all_a[2].kind, SwarmMessageKind::Handoff);

        // Empty kinds filter returns empty vec.
        assert!(
            storage
                .list_swarm_messages_by_kinds("sw-j1-a", &[])
                .unwrap()
                .is_empty()
        );

        let filtered = storage
            .list_swarm_messages_by_kinds(
                "sw-j1-a",
                &[SwarmMessageKind::Compact, SwarmMessageKind::Handoff],
            )
            .unwrap();
        assert_eq!(
            filtered.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![m_compact.id, m_handoff_1.id]
        );

        let cp_only = storage
            .list_swarm_messages_by_kinds("sw-j1-b", &[SwarmMessageKind::Checkpoint])
            .unwrap();
        assert_eq!(cp_only.len(), 1);
        assert_eq!(cp_only[0].id, m_checkpoint_1.id);
        assert_eq!(cp_only[0].kind, SwarmMessageKind::Checkpoint);

        // Latest handoffs/checkpoints across job-1 swarms only, newest first.
        let latest_2 = storage.list_latest_handoffs_for_job("job-1", 2).unwrap();
        assert_eq!(
            latest_2.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![m_handoff_2.id, m_checkpoint_1.id]
        );

        let latest_all = storage.list_latest_handoffs_for_job("job-1", 10).unwrap();
        assert_eq!(
            latest_all.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![m_handoff_2.id, m_checkpoint_1.id, m_handoff_1.id]
        );

        assert!(
            storage
                .list_latest_handoffs_for_job("job-1", 0)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn list_swarm_messages_filtered_supports_kind_layer_round_limit_and_legacy_fallback() {
        let tmp = TempDir::new().unwrap();
        let storage =
            Storage::open(&tmp.path().join("filtered.db"), &tmp.path().join("snaps")).unwrap();

        storage
            .create_swarm_run(&test_swarm_run("sw-f1", "job-f1"))
            .unwrap();
        storage
            .create_swarm_run(&test_swarm_run("sw-other", "job-other"))
            .unwrap();

        // Explicit layers + rounds
        let m_session = storage
            .append_swarm_message(
                "sw-f1",
                "user",
                "coordinator",
                SwarmMessageKind::Handoff,
                "session handoff",
                Some(&serde_json::json!({ "layer": "Session", "round": 0, "sessionTurn": 2 })),
            )
            .unwrap();
        let m_orch = storage
            .append_swarm_message(
                "sw-f1",
                "orchestrator",
                "all",
                SwarmMessageKind::Plan,
                "plan r0",
                Some(&serde_json::json!({ "layer": "ORCHESTRATOR", "round": 0 })),
            )
            .unwrap();
        let m_wave_r1 = storage
            .append_swarm_message(
                "sw-f1",
                "orchestrator",
                "wave-0",
                SwarmMessageKind::Compact,
                "wave compact r1",
                Some(&serde_json::json!({ "layer": "wave", "round": 1, "waveIndex": 0 })),
            )
            .unwrap();
        let m_worker_r1 = storage
            .append_swarm_message(
                "sw-f1",
                "worker-a",
                "orchestrator",
                SwarmMessageKind::Result,
                "worker result r1",
                Some(&serde_json::json!({ "layer": "Worker", "round": 1 })),
            )
            .unwrap();
        let m_eval_r2 = storage
            .append_swarm_message(
                "sw-f1",
                "evaluator",
                "orchestrator",
                SwarmMessageKind::Rework,
                "rework r2",
                Some(&serde_json::json!({ "layer": "evaluator", "round": 2 })),
            )
            .unwrap();

        // Legacy messages without metadata.layer
        let m_legacy_session = storage
            .append_swarm_message(
                "sw-f1",
                "system",
                "session",
                SwarmMessageKind::Checkpoint,
                "legacy session cp",
                None,
            )
            .unwrap();
        let m_legacy_wave = storage
            .append_swarm_message(
                "sw-f1",
                "coord",
                "coord",
                SwarmMessageKind::Progress,
                "legacy wave progress",
                Some(&serde_json::json!({ "waveIndex": 1, "round": 1 })),
            )
            .unwrap();
        let m_legacy_worker = storage
            .append_swarm_message(
                "sw-f1",
                "writer",
                "coord",
                SwarmMessageKind::ToolCall,
                "legacy worker tool call",
                None,
            )
            .unwrap();
        let m_legacy_eval = storage
            .append_swarm_message(
                "sw-f1",
                "qa",
                "coord",
                SwarmMessageKind::Evaluation,
                "legacy eval",
                None,
            )
            .unwrap();
        let m_legacy_orch = storage
            .append_swarm_message(
                "sw-f1",
                "system",
                "all",
                SwarmMessageKind::Dispatch,
                "legacy orch dispatch",
                None,
            )
            .unwrap();

        // Other swarm should never leak in.
        let _ = storage
            .append_swarm_message(
                "sw-other",
                "worker-x",
                "orchestrator",
                SwarmMessageKind::Result,
                "other swarm",
                Some(&serde_json::json!({ "layer": "worker", "round": 1 })),
            )
            .unwrap();

        // Filter by kind
        let by_kind = storage
            .list_swarm_messages_filtered(
                "sw-f1",
                &SwarmBoardFilter {
                    kind: Some(SwarmMessageKind::Compact),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(by_kind.iter().map(|m| m.id).collect::<Vec<_>>(), vec![m_wave_r1.id]);

        // Filter by layer (case-insensitive + legacy inference)
        let sessions = storage
            .list_swarm_messages_filtered(
                "sw-f1",
                &SwarmBoardFilter {
                    layer: Some("sEsSiOn".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            sessions.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![m_session.id, m_legacy_session.id]
        );

        let orchestrators = storage
            .list_swarm_messages_filtered(
                "sw-f1",
                &SwarmBoardFilter {
                    layer: Some("orchestrator".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            orchestrators.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![m_orch.id, m_legacy_orch.id]
        );

        let waves = storage
            .list_swarm_messages_filtered(
                "sw-f1",
                &SwarmBoardFilter {
                    layer: Some("wave".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            waves.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![m_wave_r1.id, m_legacy_wave.id]
        );

        let workers = storage
            .list_swarm_messages_filtered(
                "sw-f1",
                &SwarmBoardFilter {
                    layer: Some("worker".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            workers.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![m_worker_r1.id, m_legacy_worker.id]
        );

        let evaluators = storage
            .list_swarm_messages_filtered(
                "sw-f1",
                &SwarmBoardFilter {
                    layer: Some("evaluator".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            evaluators.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![m_eval_r2.id, m_legacy_eval.id]
        );

        // Filter by round
        let round_1 = storage
            .list_swarm_messages_filtered(
                "sw-f1",
                &SwarmBoardFilter {
                    round: Some(1),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            round_1.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![m_wave_r1.id, m_worker_r1.id, m_legacy_wave.id]
        );

        // Combined kind + layer + round
        let combined = storage
            .list_swarm_messages_filtered(
                "sw-f1",
                &SwarmBoardFilter {
                    layer: Some("worker".to_string()),
                    kind: Some(SwarmMessageKind::Result),
                    round: Some(1),
                    limit: Some(5),
                },
            )
            .unwrap();
        assert_eq!(
            combined.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![m_worker_r1.id]
        );

        // Limit returns most recent N matching messages in ascending id order
        let limited = storage
            .list_swarm_messages_filtered(
                "sw-f1",
                &SwarmBoardFilter {
                    limit: Some(3),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            limited.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![m_legacy_worker.id, m_legacy_eval.id, m_legacy_orch.id]
        );

        // Limit after round filter
        let round_1_last_2 = storage
            .list_swarm_messages_filtered(
                "sw-f1",
                &SwarmBoardFilter {
                    round: Some(1),
                    limit: Some(2),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            round_1_last_2.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![m_worker_r1.id, m_legacy_wave.id]
        );

        // Blank layer is ignored, default filter returns all 10 in ascending id order
        let all = storage
            .list_swarm_messages_filtered(
                "sw-f1",
                &SwarmBoardFilter {
                    layer: Some("   ".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(all.len(), 10);
        assert!(all.windows(2).all(|w| w[0].id < w[1].id));
    }
}
