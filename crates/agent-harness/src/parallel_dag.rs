//! Reusable event-driven Parallel DAG Executor with provider-aware concurrency,
//! write-scope conflict detection, workspace staging/atomic merge, and cooperative
//! immediate cancellation.
//!
//! Designed to be shared by both `SwarmOrchestrator` and `Harness::run_job`
//! (via `orchestrator__spawn_subagents`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agent_types::{HarnessConfig, SwarmPlanTask, ToolSpec};
use llm_gateway::{ProviderKind, WebProviderKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinSet;

pub const ORCHESTRATOR_SPAWN_SUBAGENTS_TOOL: &str = "orchestrator__spawn_subagents";

#[derive(Debug, Error)]
pub enum ParallelDagError {
    #[error("parallel DAG concurrency semaphore closed")]
    SemaphoreClosed,
    #[error("parallel DAG execution cancelled")]
    Cancelled,
    #[error("staging/merge IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("task `{agent_key}` failed: {message}")]
    TaskFailed { agent_key: String, message: String },
    #[error("invalid spawn_subagents arguments: {0}")]
    InvalidArgs(String),
}

/// Holds both the per-provider permit and the global parallelism permit for a running sub-agent.
/// Permits are released automatically on drop.
#[derive(Debug)]
pub struct ProviderConcurrencyPermit {
    _global_permit: OwnedSemaphorePermit,
    _provider_permit: OwnedSemaphorePermit,
}

/// Provider-aware bounded concurrency pool.
///
/// - `ProviderKind::WebAccount`: strictly 1 concurrent request per distinct tab/account key
///   (e.g. `web:chatgpt_web`, `web:gemini_web`, `web:claude_web` run in parallel across tabs
///   while requests targeting the same tab serialize).
/// - Cloud API providers (`OpenAiCompatible`, `Anthropic`, `Gemini`): bounded by
///   `max_concurrent_api_calls` per provider key.
/// - Local providers (`Ollama`, `LocalBridge`): bounded by `max_concurrent_local_calls` per key.
/// - Global cap: bounded by `max_parallel_subagents` across all active sub-agents.
#[derive(Clone)]
pub struct ProviderConcurrencyPool {
    max_parallel_subagents: usize,
    max_concurrent_api_calls: usize,
    max_concurrent_local_calls: usize,
    global_sem: Arc<Semaphore>,
    per_provider: Arc<Mutex<HashMap<(ProviderKind, String), Arc<Semaphore>>>>,
}

impl ProviderConcurrencyPool {
    pub fn new(
        max_parallel_subagents: usize,
        max_concurrent_api_calls: usize,
        max_concurrent_local_calls: usize,
    ) -> Self {
        let global_cap = max_parallel_subagents.max(1);
        Self {
            max_parallel_subagents: global_cap,
            max_concurrent_api_calls: max_concurrent_api_calls.max(1),
            max_concurrent_local_calls: max_concurrent_local_calls.max(1),
            global_sem: Arc::new(Semaphore::new(global_cap)),
            per_provider: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn from_harness_config(cfg: &HarnessConfig) -> Self {
        Self::new(
            cfg.max_parallel_subagents,
            cfg.max_concurrent_api_calls,
            cfg.max_concurrent_local_calls,
        )
    }

    pub fn max_parallel_subagents(&self) -> usize {
        self.max_parallel_subagents
    }

    pub fn limit_for_kind(&self, kind: ProviderKind) -> usize {
        match kind {
            ProviderKind::WebAccount => 1,
            ProviderKind::OpenAiCompatible | ProviderKind::Anthropic | ProviderKind::Gemini => {
                self.max_concurrent_api_calls
            }
            ProviderKind::Ollama | ProviderKind::LocalBridge => self.max_concurrent_local_calls,
        }
    }

    fn provider_semaphore(&self, kind: ProviderKind, key: &str) -> Arc<Semaphore> {
        let norm_key = key.trim().to_ascii_lowercase();
        let map_key = (kind, norm_key);
        let limit = self.limit_for_kind(kind);
        let mut guard = self
            .per_provider
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            guard
                .entry(map_key)
                .or_insert_with(|| Arc::new(Semaphore::new(limit))),
        )
    }

    /// Acquires the per-provider permit first (so a queued web tab does not hold a global slot),
    /// then acquires the global permit, aborting immediately if `cancel_rx` signals `true`.
    pub async fn acquire_cancellable(
        &self,
        kind: ProviderKind,
        key: &str,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<ProviderConcurrencyPermit, ParallelDagError> {
        if *cancel_rx.borrow() {
            return Err(ParallelDagError::Cancelled);
        }
        let prov_sem = self.provider_semaphore(kind, key);
        let provider_permit = tokio::select! {
            biased;
            _ = wait_for_cancel(cancel_rx) => return Err(ParallelDagError::Cancelled),
            res = prov_sem.acquire_owned() => res.map_err(|_| ParallelDagError::SemaphoreClosed)?,
        };
        let global_permit = tokio::select! {
            biased;
            _ = wait_for_cancel(cancel_rx) => return Err(ParallelDagError::Cancelled),
            res = Arc::clone(&self.global_sem).acquire_owned() => {
                res.map_err(|_| ParallelDagError::SemaphoreClosed)?
            }
        };
        Ok(ProviderConcurrencyPermit {
            _global_permit: global_permit,
            _provider_permit: provider_permit,
        })
    }

    /// Infers a `(ProviderKind, String)` concurrency key from a model string and optional route ID.
    pub fn concurrency_key_for_model(
        model: &str,
        route_id: Option<&str>,
    ) -> (ProviderKind, String) {
        let trimmed = model.trim();
        let route_trimmed = route_id.map(str::trim).filter(|s| !s.is_empty());

        if let Some(wk) = WebProviderKind::parse(trimmed)
            .or_else(|| route_trimmed.and_then(WebProviderKind::parse))
        {
            let key = match route_trimmed {
                Some(rid) if !rid.eq_ignore_ascii_case(wk.route_id()) => {
                    format!("web:{}:{}", wk.as_str(), rid.to_ascii_lowercase())
                }
                _ => format!("web:{}", wk.as_str()),
            };
            return (ProviderKind::WebAccount, key);
        }

        let lower = trimmed.to_ascii_lowercase();
        let kind = if lower.starts_with("claude") || lower.contains("anthropic") {
            ProviderKind::Anthropic
        } else if lower.starts_with("gemini") {
            ProviderKind::Gemini
        } else if lower.starts_with("ollama")
            || lower.contains("qwen")
            || lower.contains("llama")
            || lower.contains("mistral")
            || lower.contains("deepseek")
            || lower.contains("gemma")
            || lower.contains("phi")
        {
            ProviderKind::Ollama
        } else {
            ProviderKind::OpenAiCompatible
        };

        let key_suffix = route_trimmed.unwrap_or(if trimmed.is_empty() {
            "default"
        } else {
            trimmed
        });
        (
            kind,
            format!("{}:{}", kind.as_str(), key_suffix.to_ascii_lowercase()),
        )
    }
}

async fn wait_for_cancel(cancel_rx: &mut watch::Receiver<bool>) {
    if *cancel_rx.borrow() {
        return;
    }
    while cancel_rx.changed().await.is_ok() {
        if *cancel_rx.borrow() {
            return;
        }
    }
    // Sender dropped without cancelling -> never resolve as cancelled.
    std::future::pending::<()>().await;
}

/// Specification for a single node scheduled by `ParallelDagExecutor`.
#[derive(Debug, Clone)]
pub struct DagTaskSpec {
    pub agent_key: String,
    pub depends_on: Vec<String>,
    pub write_scope: Vec<String>,
    pub concurrency_hint: Option<String>,
    pub provider_kind: ProviderKind,
    pub provider_key: String,
    pub use_staging: bool,
}

impl DagTaskSpec {
    pub fn from_plan_task(
        task: &SwarmPlanTask,
        provider_kind: ProviderKind,
        provider_key: String,
    ) -> Self {
        let write_scope = if !task.write_scope.is_empty() {
            task.write_scope.clone()
        } else {
            task.expected_outputs.clone()
        };
        let use_staging = !matches!(
            task.concurrency_hint.as_deref(),
            Some("read_only") | Some("exclusive")
        ) && !write_scope.is_empty();
        Self {
            agent_key: task.agent_key.clone(),
            depends_on: task.depends_on.clone(),
            write_scope,
            concurrency_hint: task.concurrency_hint.clone(),
            provider_kind,
            provider_key,
            use_staging,
        }
    }
}

/// Context passed into each task runner closure by `ParallelDagExecutor`.
#[derive(Debug, Clone)]
pub struct DagTaskContext {
    pub agent_key: String,
    pub workspace: Option<PathBuf>,
    pub stage_dir: Option<PathBuf>,
    pub cancel_rx: watch::Receiver<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DagTaskStatus {
    Completed,
    Failed,
    Skipped,
}

#[derive(Debug, Clone)]
pub struct DagTaskOutcome<T> {
    pub agent_key: String,
    pub status: DagTaskStatus,
    pub output: Option<T>,
    pub merged_files: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DagExecutionReport<T> {
    pub outcomes: BTreeMap<String, DagTaskOutcome<T>>,
    pub implicit_conflict_edges: Vec<(String, String)>,
    pub merged_artifacts: Vec<String>,
    pub cancelled: bool,
}

/// Normalizes a declared write-scope path or glob for overlap comparison.
fn normalize_scope_token(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed
        .trim_start_matches("./")
        .trim_start_matches('/')
        .trim_end_matches('/');
    stripped.to_ascii_lowercase()
}

/// Returns `true` if two normalized write scopes could write to the same file or overlapping tree.
pub fn write_scopes_overlap(a: &str, b: &str) -> bool {
    let na = normalize_scope_token(a);
    let nb = normalize_scope_token(b);
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    if na == nb || na == "*" || nb == "*" {
        return true;
    }
    let prefix_a = na.split('*').next().unwrap_or("");
    let prefix_b = nb.split('*').next().unwrap_or("");
    let a_is_glob = na.contains('*');
    let b_is_glob = nb.contains('*');

    if a_is_glob && nb.starts_with(prefix_a) {
        return true;
    }
    if b_is_glob && na.starts_with(prefix_b) {
        return true;
    }
    // Directory prefix containment (e.g. `reports` vs `reports/q4.docx`)
    if nb.starts_with(&format!("{na}/")) || na.starts_with(&format!("{nb}/")) {
        return true;
    }
    false
}

fn tasks_conflict_on_write_scope(a: &DagTaskSpec, b: &DagTaskSpec) -> bool {
    let a_exclusive = a
        .concurrency_hint
        .as_deref()
        .is_some_and(|h| h.eq_ignore_ascii_case("exclusive"));
    let b_exclusive = b
        .concurrency_hint
        .as_deref()
        .is_some_and(|h| h.eq_ignore_ascii_case("exclusive"));
    if a_exclusive || b_exclusive {
        let a_reads_only = a
            .concurrency_hint
            .as_deref()
            .is_some_and(|h| h.eq_ignore_ascii_case("read_only"));
        let b_reads_only = b
            .concurrency_hint
            .as_deref()
            .is_some_and(|h| h.eq_ignore_ascii_case("read_only"));
        if !a_reads_only && !b_reads_only {
            return true;
        }
    }
    for sa in &a.write_scope {
        for sb in &b.write_scope {
            if write_scopes_overlap(sa, sb) {
                return true;
            }
        }
    }
    false
}

/// Checks whether `target` is already reachable from `start` via existing `depends_on` edges.
fn has_dependency_path(
    start: &str,
    target: &str,
    deps_map: &HashMap<String, Vec<String>>,
) -> bool {
    let mut visited = HashSet::new();
    let mut stack = vec![start.to_string()];
    while let Some(curr) = stack.pop() {
        if curr == target {
            return true;
        }
        if !visited.insert(curr.clone()) {
            continue;
        }
        if let Some(deps) = deps_map.get(&curr) {
            for d in deps {
                stack.push(d.clone());
            }
        }
    }
    false
}

/// Detects pairs of tasks with overlapping `write_scope` (or `exclusive` hint) that are not
/// already ordered by `depends_on`, and adds deterministic implicit serialization edges
/// `tasks[j].depends_on.push(tasks[i].agent_key)` (`i < j`).
pub fn detect_and_apply_write_scope_edges(tasks: &mut [DagTaskSpec]) -> Vec<(String, String)> {
    let mut deps_map: HashMap<String, Vec<String>> = tasks
        .iter()
        .map(|t| (t.agent_key.clone(), t.depends_on.clone()))
        .collect();
    let mut added_edges = Vec::new();

    for i in 0..tasks.len() {
        for j in (i + 1)..tasks.len() {
            if !tasks_conflict_on_write_scope(&tasks[i], &tasks[j]) {
                continue;
            }
            let key_i = tasks[i].agent_key.clone();
            let key_j = tasks[j].agent_key.clone();
            // Already ordered in either direction?
            if has_dependency_path(&key_j, &key_i, &deps_map)
                || has_dependency_path(&key_i, &key_j, &deps_map)
            {
                continue;
            }
            tasks[j].depends_on.push(key_i.clone());
            deps_map
                .entry(key_j.clone())
                .or_default()
                .push(key_i.clone());
            added_edges.push((key_i, key_j));
        }
    }
    added_edges
}

/// Manages per-subagent staging directories under `<workspace>/.subagents/<agent_key>/`
/// and atomic promotion into `<workspace>/` under a shared merge lock.
#[derive(Clone, Default)]
pub struct StageMergeManager {
    merge_lock: Arc<AsyncMutex<()>>,
}

impl StageMergeManager {
    pub fn new() -> Self {
        Self {
            merge_lock: Arc::new(AsyncMutex::new(())),
        }
    }

    pub fn sanitize_agent_key(agent_key: &str) -> String {
        let mut out = String::with_capacity(agent_key.len());
        for ch in agent_key.chars() {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                out.push(ch);
            } else {
                out.push('_');
            }
        }
        if out.is_empty() {
            "subagent".to_string()
        } else {
            out
        }
    }

    pub fn stage_dir_for(workspace: &Path, agent_key: &str) -> PathBuf {
        workspace
            .join(".subagents")
            .join(Self::sanitize_agent_key(agent_key))
    }

    pub fn prepare_stage_dir(
        &self,
        workspace: &Path,
        agent_key: &str,
    ) -> Result<PathBuf, ParallelDagError> {
        let dir = Self::stage_dir_for(workspace, agent_key);
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    /// Atomically merges all files staged in `<workspace>/.subagents/<agent_key>/` into
    /// `<workspace>/` under `merge_lock`, then cleans up the staging directory.
    pub async fn merge_stage_into_workspace(
        &self,
        workspace: &Path,
        agent_key: &str,
    ) -> Result<Vec<String>, ParallelDagError> {
        let _guard = self.merge_lock.lock().await;
        let ws = workspace.to_path_buf();
        let stage_dir = Self::stage_dir_for(&ws, agent_key);
        tokio::task::spawn_blocking(move || merge_stage_dir_sync(&ws, &stage_dir))
            .await
            .map_err(|e| ParallelDagError::Io(std::io::Error::other(e.to_string())))?
    }
}

fn merge_stage_dir_sync(workspace: &Path, stage_dir: &Path) -> Result<Vec<String>, ParallelDagError> {
    if !stage_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut staged_files = Vec::new();
    collect_files_recursive(stage_dir, stage_dir, &mut staged_files)?;
    staged_files.sort();

    let mut merged = Vec::with_capacity(staged_files.len());
    for rel in staged_files {
        let src = stage_dir.join(&rel);
        let dst = workspace.join(&rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        // Atomic same-volume rename; remove existing target first on Windows if needed,
        // falling back to write-to-temp + rename across volumes.
        if dst.exists() {
            let _ = fs::remove_file(&dst);
        }
        if fs::rename(&src, &dst).is_err() {
            let tmp_name = format!(
                ".{}.merging",
                dst.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("artifact")
            );
            let tmp = dst.with_file_name(tmp_name);
            fs::copy(&src, &tmp)?;
            fs::rename(&tmp, &dst)?;
            let _ = fs::remove_file(&src);
        }
        merged.push(rel.to_string_lossy().replace('\\', "/"));
    }

    let _ = fs::remove_dir_all(stage_dir);
    Ok(merged)
}

fn collect_files_recursive(
    root: &Path,
    current: &Path,
    out: &mut Vec<PathBuf>,
) -> Result<(), std::io::Error> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_files_recursive(root, &path, out)?;
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_path_buf());
        }
    }
    Ok(())
}

/// Event-driven ready-queue DAG executor with bounded provider-aware concurrency,
/// write-scope conflict serialization, workspace staging/merge, and immediate cancellation.
pub struct ParallelDagExecutor {
    pool: ProviderConcurrencyPool,
    stage_mgr: StageMergeManager,
    workspace: Option<PathBuf>,
}

impl ParallelDagExecutor {
    pub fn new(pool: ProviderConcurrencyPool) -> Self {
        Self {
            pool,
            stage_mgr: StageMergeManager::new(),
            workspace: None,
        }
    }

    pub fn from_harness_config(cfg: &HarnessConfig) -> Self {
        Self::new(ProviderConcurrencyPool::from_harness_config(cfg))
    }

    pub fn with_workspace(mut self, workspace: PathBuf) -> Self {
        self.workspace = Some(workspace);
        self
    }

    pub fn pool(&self) -> &ProviderConcurrencyPool {
        &self.pool
    }

    /// Executes `tasks` in topological dependency order using an event-driven ready-queue.
    ///
    /// As soon as a task finishes, any dependent whose `in_degree` reaches `0` is dispatched
    /// immediately without waiting for unrelated sibling tasks.
    pub async fn execute<T, F, Fut>(
        &self,
        mut tasks: Vec<DagTaskSpec>,
        mut cancel_rx: watch::Receiver<bool>,
        runner: F,
    ) -> DagExecutionReport<T>
    where
        T: Send + 'static,
        F: Fn(DagTaskContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, String>> + Send + 'static,
    {
        let implicit_conflict_edges = detect_and_apply_write_scope_edges(&mut tasks);

        let known_keys: HashSet<String> = tasks.iter().map(|t| t.agent_key.clone()).collect();
        let mut specs_by_key: HashMap<String, DagTaskSpec> = HashMap::with_capacity(tasks.len());
        let mut dependents: HashMap<String, Vec<String>> = HashMap::with_capacity(tasks.len());
        let mut in_degree: HashMap<String, usize> = HashMap::with_capacity(tasks.len());

        for task in tasks {
            let mut valid_deps = BTreeSet::new();
            for dep in &task.depends_on {
                if known_keys.contains(dep) && dep != &task.agent_key {
                    valid_deps.insert(dep.clone());
                }
            }
            in_degree.insert(task.agent_key.clone(), valid_deps.len());
            for dep in valid_deps {
                dependents
                    .entry(dep)
                    .or_default()
                    .push(task.agent_key.clone());
            }
            specs_by_key.insert(task.agent_key.clone(), task);
        }

        let mut ready_queue: VecDeque<String> = in_degree
            .iter()
            .filter_map(|(k, &deg)| (deg == 0).then(|| k.clone()))
            .collect();
        // Deterministic initial ordering
        let mut initial_ready: Vec<String> = ready_queue.drain(..).collect();
        initial_ready.sort();
        ready_queue.extend(initial_ready);

        // Break any remaining cycle safely by forcing the lowest-in-degree node into ready_queue.
        if ready_queue.is_empty() && !in_degree.is_empty() {
            if let Some((best_key, _)) = in_degree
                .iter()
                .min_by(|(ka, da), (kb, db)| da.cmp(db).then_with(|| ka.cmp(kb)))
            {
                let forced = best_key.clone();
                in_degree.insert(forced.clone(), 0);
                ready_queue.push_back(forced);
            }
        }

        let runner = Arc::new(runner);
        let mut outcomes: BTreeMap<String, DagTaskOutcome<T>> = BTreeMap::new();
        let mut merged_artifacts: Vec<String> = Vec::new();
        let mut in_flight: HashSet<String> = HashSet::new();
        let mut join_set: JoinSet<(String, Result<(T, Vec<String>), String>, bool)> = JoinSet::new();
        let mut cancelled = *cancel_rx.borrow();

        if cancelled {
            for key in specs_by_key.keys() {
                outcomes.insert(
                    key.clone(),
                    DagTaskOutcome {
                        agent_key: key.clone(),
                        status: DagTaskStatus::Skipped,
                        output: None,
                        merged_files: Vec::new(),
                        error: Some("Cancelled before execution".to_string()),
                    },
                );
            }
            return DagExecutionReport {
                outcomes,
                implicit_conflict_edges,
                merged_artifacts,
                cancelled: true,
            };
        }

        while !ready_queue.is_empty() || !join_set.is_empty() {
            // 1. Dispatch all currently ready tasks immediately.
            while let Some(key) = ready_queue.pop_front() {
                if outcomes.contains_key(&key) || in_flight.contains(&key) {
                    continue;
                }
                let Some(spec) = specs_by_key.get(&key).cloned() else {
                    continue;
                };
                in_flight.insert(key.clone());

                let pool = self.pool.clone();
                let stage_mgr = self.stage_mgr.clone();
                let workspace = self.workspace.clone();
                let runner_ref = Arc::clone(&runner);
                let mut task_cancel_rx = cancel_rx.clone();

                join_set.spawn(async move {
                    let _permit = match pool
                        .acquire_cancellable(
                            spec.provider_kind,
                            &spec.provider_key,
                            &mut task_cancel_rx,
                        )
                        .await
                    {
                        Ok(p) => p,
                        Err(ParallelDagError::Cancelled) => {
                            return (key, Err("Cancelled while waiting for concurrency slot".into()), true);
                        }
                        Err(e) => return (key, Err(e.to_string()), false),
                    };

                    let stage_dir = if spec.use_staging {
                        if let Some(ref ws) = workspace {
                            match stage_mgr.prepare_stage_dir(ws, &key) {
                                Ok(dir) => Some(dir),
                                Err(e) => return (key, Err(e.to_string()), false),
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    let task_ctx = DagTaskContext {
                        agent_key: key.clone(),
                        workspace: workspace.clone(),
                        stage_dir: stage_dir.clone(),
                        cancel_rx: task_cancel_rx.clone(),
                    };

                    let fut = (runner_ref)(task_ctx);
                    let run_res = tokio::select! {
                        biased;
                        _ = wait_for_cancel(&mut task_cancel_rx) => {
                            return (key, Err("Cancelled during execution".into()), true);
                        }
                        res = fut => res,
                    };

                    match run_res {
                        Ok(val) => {
                            let merged = if stage_dir.is_some()
                                && let Some(ref ws) = workspace
                            {
                                match stage_mgr.merge_stage_into_workspace(ws, &key).await {
                                    Ok(files) => files,
                                    Err(e) => return (key, Err(e.to_string()), false),
                                }
                            } else {
                                Vec::new()
                            };
                            (key, Ok((val, merged)), false)
                        }
                        Err(err) => (key, Err(err), false),
                    }
                });
            }

            if join_set.is_empty() {
                break;
            }

            // 2. Wait for either the next completed task OR an immediate cancellation signal.
            tokio::select! {
                biased;
                _ = wait_for_cancel(&mut cancel_rx) => {
                    cancelled = true;
                    join_set.abort_all();
                    while join_set.join_next().await.is_some() {}
                    for key in specs_by_key.keys() {
                        outcomes.entry(key.clone()).or_insert_with(|| DagTaskOutcome {
                            agent_key: key.clone(),
                            status: DagTaskStatus::Skipped,
                            output: None,
                            merged_files: Vec::new(),
                            error: Some("Cancelled".to_string()),
                        });
                    }
                    break;
                }
                joined = join_set.join_next() => {
                    let Some(join_res) = joined else {
                        break;
                    };
                    match join_res {
                        Ok((done_key, Ok((output, merged)), _)) => {
                            in_flight.remove(&done_key);
                            for m in &merged {
                                if !merged_artifacts.contains(m) {
                                    merged_artifacts.push(m.clone());
                                }
                            }
                            outcomes.insert(
                                done_key.clone(),
                                DagTaskOutcome {
                                    agent_key: done_key.clone(),
                                    status: DagTaskStatus::Completed,
                                    output: Some(output),
                                    merged_files: merged,
                                    error: None,
                                },
                            );
                            if let Some(deps) = dependents.get(&done_key) {
                                for child in deps {
                                    if outcomes.contains_key(child) {
                                        continue;
                                    }
                                    if let Some(deg) = in_degree.get_mut(child) {
                                        *deg = deg.saturating_sub(1);
                                        if *deg == 0 {
                                            ready_queue.push_back(child.clone());
                                        }
                                    }
                                }
                            }
                        }
                        Ok((done_key, Err(err_msg), was_cancelled)) => {
                            in_flight.remove(&done_key);
                            let status = if was_cancelled {
                                cancelled = true;
                                DagTaskStatus::Skipped
                            } else {
                                DagTaskStatus::Failed
                            };
                            outcomes.insert(
                                done_key.clone(),
                                DagTaskOutcome {
                                    agent_key: done_key.clone(),
                                    status,
                                    output: None,
                                    merged_files: Vec::new(),
                                    error: Some(err_msg),
                                },
                            );
                            // Mark all transitive dependents as Skipped immediately.
                            mark_transitive_dependents_skipped(
                                &done_key,
                                &dependents,
                                &mut outcomes,
                            );
                        }
                        Err(join_err) => {
                            if join_err.is_cancelled() {
                                cancelled = true;
                            }
                        }
                    }
                }
            }
        }

        // Ensure any remaining unreached nodes (e.g. disconnected cycle) are accounted for.
        for key in specs_by_key.keys() {
            outcomes.entry(key.clone()).or_insert_with(|| DagTaskOutcome {
                agent_key: key.clone(),
                status: DagTaskStatus::Skipped,
                output: None,
                merged_files: Vec::new(),
                error: Some("Skipped (unmet dependencies or cancelled)".to_string()),
            });
        }

        DagExecutionReport {
            outcomes,
            implicit_conflict_edges,
            merged_artifacts,
            cancelled,
        }
    }
}

fn mark_transitive_dependents_skipped<T>(
    failed_key: &str,
    dependents: &HashMap<String, Vec<String>>,
    outcomes: &mut BTreeMap<String, DagTaskOutcome<T>>,
) {
    let mut stack = vec![failed_key.to_string()];
    let mut visited = HashSet::new();
    while let Some(curr) = stack.pop() {
        if !visited.insert(curr.clone()) {
            continue;
        }
        if let Some(children) = dependents.get(&curr) {
            for child in children {
                outcomes
                    .entry(child.clone())
                    .or_insert_with(|| DagTaskOutcome {
                        agent_key: child.clone(),
                        status: DagTaskStatus::Skipped,
                        output: None,
                        merged_files: Vec::new(),
                        error: Some(format!(
                            "Skipped because upstream dependency `{failed_key}` failed"
                        )),
                    });
                stack.push(child.clone());
            }
        }
    }
}

/// Parsed payload for the `orchestrator__spawn_subagents` built-in tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpawnSubagentsRequest {
    pub goal: String,
    pub tasks: Vec<SwarmPlanTask>,
}

/// Returns the JSON Schema `ToolSpec` for `orchestrator__spawn_subagents` so `Harness::run_job`
/// can dynamically plan and spawn parallel sub-agent streams when a user task decomposes cleanly.
pub fn orchestrator_spawn_subagents_tool_spec() -> ToolSpec {
    ToolSpec {
        name: ORCHESTRATOR_SPAWN_SUBAGENTS_TOOL.to_string(),
        description: "Plan and spawn a DAG of specialized sub-agents that execute in parallel with provider-aware concurrency, write-scope conflict isolation, and result aggregation. Use when a task splits into 2+ independent or staged streams.".to_string(),
        input_schema: json!({
            "type": "object",
            "required": ["goal", "tasks"],
            "properties": {
                "goal": {
                    "type": "string",
                    "description": "Concise overall objective for the parallel sub-agent batch."
                },
                "tasks": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 8,
                    "description": "DAG of sub-agent tasks to execute.",
                    "items": {
                        "type": "object",
                        "required": ["agentKey", "name", "objective"],
                        "properties": {
                            "agentKey": {
                                "type": "string",
                                "description": "Unique lowercase slug identifier for this sub-agent (e.g. 'research-oil', 'draft-docx')."
                            },
                            "name": {
                                "type": "string",
                                "description": "Human-readable display name."
                            },
                            "objective": {
                                "type": "string",
                                "description": "Focused, self-contained task instructions for this sub-agent."
                            },
                            "dependsOn": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Optional list of upstream agentKey dependencies that must complete first."
                            },
                            "writeScope": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Declared relative workspace output paths or globs this sub-agent will write (overlapping scopes auto-serialize)."
                            },
                            "expectedOutputs": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Expected deliverable filenames produced by this sub-agent."
                            },
                            "servers": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Least-privilege list of MCP server names needed by this sub-agent."
                            },
                            "assignedSkills": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Optional Claude skill IDs assigned to this sub-agent."
                            },
                            "model": {
                                "type": "string",
                                "description": "Optional model ID, role ('vision', 'fast'), or web alias."
                            },
                            "concurrencyHint": {
                                "type": "string",
                                "enum": ["read_only", "isolated_write", "exclusive"],
                                "description": "Optional concurrency hint controlling staging and write serialization."
                            }
                        }
                    }
                }
            }
        }),
    }
}

/// Validates and parses tool arguments for `orchestrator__spawn_subagents`.
pub fn parse_spawn_subagents_args(args: &Value) -> Result<SpawnSubagentsRequest, ParallelDagError> {
    let req: SpawnSubagentsRequest = serde_json::from_value(args.clone())
        .map_err(|e| ParallelDagError::InvalidArgs(e.to_string()))?;
    if req.goal.trim().is_empty() {
        return Err(ParallelDagError::InvalidArgs(
            "`goal` must not be empty".to_string(),
        ));
    }
    if req.tasks.is_empty() {
        return Err(ParallelDagError::InvalidArgs(
            "`tasks` must contain at least one sub-agent task".to_string(),
        ));
    }
    let mut seen = HashSet::new();
    for t in &req.tasks {
        let k = t.agent_key.trim();
        if k.is_empty() {
            return Err(ParallelDagError::InvalidArgs(
                "each task must have a non-empty `agentKey`".to_string(),
            ));
        }
        if !seen.insert(k.to_ascii_lowercase()) {
            return Err(ParallelDagError::InvalidArgs(format!(
                "duplicate `agentKey`: `{k}`"
            )));
        }
    }
    Ok(req)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    fn make_spec(
        key: &str,
        deps: &[&str],
        kind: ProviderKind,
        provider_key: &str,
    ) -> DagTaskSpec {
        DagTaskSpec {
            agent_key: key.to_string(),
            depends_on: deps.iter().map(|s| (*s).to_string()).collect(),
            write_scope: Vec::new(),
            concurrency_hint: None,
            provider_kind: kind,
            provider_key: provider_key.to_string(),
            use_staging: false,
        }
    }

    #[tokio::test]
    async fn ready_queue_dispatches_c_immediately_after_a_without_waiting_for_b() {
        let pool = ProviderConcurrencyPool::new(4, 4, 2);
        let exec = ParallelDagExecutor::new(pool);
        let (_tx, cancel_rx) = watch::channel(false);

        let tasks = vec![
            make_spec("a", &[], ProviderKind::OpenAiCompatible, "openai:primary"),
            make_spec("b", &[], ProviderKind::OpenAiCompatible, "openai:primary"),
            make_spec("c", &["a"], ProviderKind::OpenAiCompatible, "openai:primary"),
        ];

        let start = Instant::now();
        let c_start_ms = Arc::new(AtomicUsize::new(0));
        let c_start_clone = Arc::clone(&c_start_ms);

        let report = exec
            .execute(tasks, cancel_rx, move |ctx| {
                let c_start = Arc::clone(&c_start_clone);
                async move {
                    match ctx.agent_key.as_str() {
                        "a" => {
                            tokio::time::sleep(Duration::from_millis(40)).await;
                        }
                        "b" => {
                            tokio::time::sleep(Duration::from_millis(260)).await;
                        }
                        "c" => {
                            c_start.store(start.elapsed().as_millis() as usize, Ordering::SeqCst);
                            tokio::time::sleep(Duration::from_millis(40)).await;
                        }
                        _ => {}
                    }
                    Ok(ctx.agent_key)
                }
            })
            .await;

        assert!(!report.cancelled);
        assert_eq!(report.outcomes["a"].status, DagTaskStatus::Completed);
        assert_eq!(report.outcomes["b"].status, DagTaskStatus::Completed);
        assert_eq!(report.outcomes["c"].status, DagTaskStatus::Completed);
        let c_started_at = c_start_ms.load(Ordering::SeqCst);
        assert!(
            c_started_at < 200,
            "expected C to start right after A (~40ms), not wait for B (260ms); started at {c_started_at}ms"
        );
    }

    #[tokio::test]
    async fn web_account_serializes_same_tab_and_parallelizes_distinct_tabs() {
        let pool = ProviderConcurrencyPool::new(4, 4, 2);
        let exec = ParallelDagExecutor::new(pool);
        let (_tx, cancel_rx) = watch::channel(false);

        // 2 tasks on web:chatgpt_web (must serialize: max 1), 1 on web:gemini_web (parallel with chatgpt)
        let tasks = vec![
            make_spec("cg1", &[], ProviderKind::WebAccount, "web:chatgpt_web"),
            make_spec("cg2", &[], ProviderKind::WebAccount, "web:chatgpt_web"),
            make_spec("gem1", &[], ProviderKind::WebAccount, "web:gemini_web"),
        ];

        let chatgpt_in_flight = Arc::new(AtomicUsize::new(0));
        let chatgpt_max = Arc::new(AtomicUsize::new(0));
        let total_in_flight = Arc::new(AtomicUsize::new(0));
        let total_max = Arc::new(AtomicUsize::new(0));

        let cg_cur = Arc::clone(&chatgpt_in_flight);
        let cg_max = Arc::clone(&chatgpt_max);
        let tot_cur = Arc::clone(&total_in_flight);
        let tot_max = Arc::clone(&total_max);

        let report = exec
            .execute(tasks, cancel_rx, move |ctx| {
                let cg_cur = Arc::clone(&cg_cur);
                let cg_max = Arc::clone(&cg_max);
                let tot_cur = Arc::clone(&tot_cur);
                let tot_max = Arc::clone(&tot_max);
                async move {
                    let t = tot_cur.fetch_add(1, Ordering::SeqCst) + 1;
                    tot_max.fetch_max(t, Ordering::SeqCst);

                    if ctx.agent_key.starts_with("cg") {
                        let c = cg_cur.fetch_add(1, Ordering::SeqCst) + 1;
                        cg_max.fetch_max(c, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        cg_cur.fetch_sub(1, Ordering::SeqCst);
                    } else {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                    }

                    tot_cur.fetch_sub(1, Ordering::SeqCst);
                    Ok(ctx.agent_key)
                }
            })
            .await;

        assert!(!report.cancelled);
        assert_eq!(
            chatgpt_max.load(Ordering::SeqCst),
            1,
            "same-tab WebAccount tasks must serialize"
        );
        assert_eq!(
            total_max.load(Ordering::SeqCst),
            2,
            "distinct WebAccount tabs (chatgpt + gemini) must execute in parallel"
        );
    }

    #[tokio::test]
    async fn api_concurrency_cap_enforces_max_in_flight() {
        let pool = ProviderConcurrencyPool::new(8, 3, 2);
        let exec = ParallelDagExecutor::new(pool);
        let (_tx, cancel_rx) = watch::channel(false);

        let tasks: Vec<DagTaskSpec> = (0..6)
            .map(|i| {
                make_spec(
                    &format!("api-{i}"),
                    &[],
                    ProviderKind::OpenAiCompatible,
                    "openai:primary",
                )
            })
            .collect();

        let cur = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));
        let cur_c = Arc::clone(&cur);
        let max_c = Arc::clone(&max_seen);

        let report = exec
            .execute(tasks, cancel_rx, move |ctx| {
                let cur = Arc::clone(&cur_c);
                let max_seen = Arc::clone(&max_c);
                async move {
                    let now = cur.fetch_add(1, Ordering::SeqCst) + 1;
                    max_seen.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    cur.fetch_sub(1, Ordering::SeqCst);
                    Ok(ctx.agent_key)
                }
            })
            .await;

        assert_eq!(report.outcomes.len(), 6);
        assert!(
            report
                .outcomes
                .values()
                .all(|o| o.status == DagTaskStatus::Completed)
        );
        let observed_max = max_seen.load(Ordering::SeqCst);
        assert!(
            observed_max <= 3 && observed_max >= 2,
            "expected bounded API parallelism in [2..=3], observed {observed_max}"
        );
    }

    #[tokio::test]
    async fn overlapping_write_scope_serializes_and_disjoint_scopes_merge_from_staging() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let ws = tmp.path().to_path_buf();

        let pool = ProviderConcurrencyPool::new(4, 4, 2);
        let exec = ParallelDagExecutor::new(pool).with_workspace(ws.clone());
        let (_tx, cancel_rx) = watch::channel(false);

        let mut w1 = make_spec("w1", &[], ProviderKind::OpenAiCompatible, "openai:primary");
        w1.write_scope = vec!["shared/report.md".to_string()];
        w1.use_staging = true;

        let mut w2 = make_spec("w2", &[], ProviderKind::OpenAiCompatible, "openai:primary");
        w2.write_scope = vec!["shared/report.md".to_string()];
        w2.use_staging = true;

        let mut d3 = make_spec("d3", &[], ProviderKind::OpenAiCompatible, "openai:primary");
        d3.write_scope = vec!["isolated/data.csv".to_string()];
        d3.use_staging = true;

        let overlap_in_flight = Arc::new(AtomicUsize::new(0));
        let overlap_max = Arc::new(AtomicUsize::new(0));
        let ov_cur = Arc::clone(&overlap_in_flight);
        let ov_max = Arc::clone(&overlap_max);

        let report = exec
            .execute(vec![w1, w2, d3], cancel_rx, move |ctx| {
                let ov_cur = Arc::clone(&ov_cur);
                let ov_max = Arc::clone(&ov_max);
                async move {
                    let stage = ctx.stage_dir.expect("stage_dir enabled");
                    if ctx.agent_key == "w1" || ctx.agent_key == "w2" {
                        let c = ov_cur.fetch_add(1, Ordering::SeqCst) + 1;
                        ov_max.fetch_max(c, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        let target = stage.join("shared").join("report.md");
                        fs::create_dir_all(target.parent().expect("parent")).expect("mkdir");
                        fs::write(&target, format!("written by {}", ctx.agent_key))
                            .expect("write");
                        ov_cur.fetch_sub(1, Ordering::SeqCst);
                    } else {
                        let target = stage.join("isolated").join("data.csv");
                        fs::create_dir_all(target.parent().expect("parent")).expect("mkdir");
                        fs::write(&target, "a,b\n1,2\n").expect("write");
                    }
                    Ok(ctx.agent_key)
                }
            })
            .await;

        assert_eq!(
            report.implicit_conflict_edges,
            vec![("w1".to_string(), "w2".to_string())]
        );
        assert_eq!(
            overlap_max.load(Ordering::SeqCst),
            1,
            "overlapping write_scope tasks must serialize"
        );
        assert_eq!(
            fs::read_to_string(ws.join("shared/report.md")).expect("merged report"),
            "written by w2"
        );
        assert_eq!(
            fs::read_to_string(ws.join("isolated/data.csv")).expect("merged csv"),
            "a,b\n1,2\n"
        );
        assert!(report.merged_artifacts.contains(&"shared/report.md".to_string()));
        assert!(report.merged_artifacts.contains(&"isolated/data.csv".to_string()));
    }

    #[tokio::test]
    async fn immediate_cancellation_aborts_in_flight_and_skips_dependents() {
        let pool = ProviderConcurrencyPool::new(4, 4, 2);
        let exec = ParallelDagExecutor::new(pool);
        let (cancel_tx, cancel_rx) = watch::channel(false);

        let tasks = vec![
            make_spec("slow", &[], ProviderKind::OpenAiCompatible, "openai:primary"),
            make_spec("dep", &["slow"], ProviderKind::OpenAiCompatible, "openai:primary"),
        ];

        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let _ = cancel_tx.send(true);
        });

        let started = Instant::now();
        let report = exec
            .execute(tasks, cancel_rx, |ctx| async move {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(ctx.agent_key)
            })
            .await;
        let elapsed = started.elapsed();

        let max_cancel_elapsed = if cfg!(debug_assertions) {
            Duration::from_millis(1000)
        } else {
            Duration::from_millis(250)
        };
        assert!(report.cancelled);
        assert!(
            elapsed < max_cancel_elapsed,
            "cancellation must abort in-flight tasks quickly (<{max_cancel_elapsed:?}), took {elapsed:?}"
        );
        assert_eq!(report.outcomes["slow"].status, DagTaskStatus::Skipped);
        assert_eq!(report.outcomes["dep"].status, DagTaskStatus::Skipped);
    }

    #[test]
    fn spawn_subagents_tool_spec_and_arg_parser_work() {
        let spec = orchestrator_spawn_subagents_tool_spec();
        assert_eq!(spec.name, ORCHESTRATOR_SPAWN_SUBAGENTS_TOOL);

        let args = json!({
            "goal": "Analyze oil and gold in parallel",
            "tasks": [
                {
                    "agentKey": "oil-analyst",
                    "name": "Oil Analyst",
                    "objective": "Gather Brent & WTI prices",
                    "writeScope": ["oil.md"],
                    "concurrencyHint": "isolated_write"
                },
                {
                    "agentKey": "gold-analyst",
                    "name": "Gold Analyst",
                    "objective": "Gather XAU/SJC prices",
                    "writeScope": ["gold.md"]
                }
            ]
        });
        let parsed = parse_spawn_subagents_args(&args).expect("valid args");
        assert_eq!(parsed.tasks.len(), 2);
        assert_eq!(parsed.tasks[0].write_scope, vec!["oil.md".to_string()]);
        assert_eq!(
            parsed.tasks[0].concurrency_hint.as_deref(),
            Some("isolated_write")
        );

        let dup_args = json!({
            "goal": "Dup test",
            "tasks": [
                { "agentKey": "a", "name": "A", "objective": "1" },
                { "agentKey": "A", "name": "A2", "objective": "2" }
            ]
        });
        assert!(parse_spawn_subagents_args(&dup_args).is_err());
    }
}
