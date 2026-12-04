use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::KnowledgeStore;
use agent_llm::{
    ChatRequest, LlmProvider, OllamaProvider, ScriptedProvider, scripted_pdf_grid_word_responses,
};
use agent_mcp::McpSupervisor;
use agent_storage::{Storage, normalize_absolute_path};
use agent_types::{AppConfig, DataPaths, FlowDefinition, JobStatus, McpServerConfig, Message};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use craft_installer::{AppManifest, CraftInstaller};
use directories::ProjectDirs;
use serde::Deserialize;

#[derive(Debug, Parser)]
#[command(name = "eaa", about = "Enterprise AI Agent CLI (M1 Headless Core)")]
struct Cli {
    #[arg(long, global = true, help = "Override user-space data directory")]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Initialize user-space data directory and default config.toml
    Init,
    /// LLM utilities
    Llm {
        #[command(subcommand)]
        sub: LlmCmd,
    },
    /// Local Knowledge base (FTS5)
    Knowledge {
        #[command(subcommand)]
        sub: KnowledgeCmd,
    },
    /// Run a flow end-to-end
    Run {
        #[arg(long)]
        flow: PathBuf,
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        workspace: PathBuf,
        #[arg(long, value_enum, default_value = "ollama")]
        llm: LlmMode,
    },
    /// List all jobs
    Jobs,
    /// Show details and steps for a job
    Show { job_id: String },
    /// Approve a waiting job and resume execution
    Approve {
        job_id: String,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        flow: Option<PathBuf>,
        #[arg(long, value_enum, default_value = "ollama")]
        llm: LlmMode,
    },
    /// Reject a waiting job and rollback changes
    Reject {
        job_id: String,
        #[arg(long)]
        note: Option<String>,
    },
    /// Rollback all file changes made by a job
    Rollback { job_id: String },
    /// Run regression eval suite from a directory
    Eval {
        dir: PathBuf,
        #[arg(long, value_enum, default_value = "scripted")]
        llm: LlmMode,
    },
    /// Manage Craft Apps in user-space
    Apps {
        #[command(subcommand)]
        sub: AppsCmd,
    },
}

#[derive(Debug, Subcommand)]
enum LlmCmd {
    /// Ping configured LLM provider (Ollama Cloud or local)
    Ping,
}

#[derive(Debug, Subcommand)]
enum KnowledgeCmd {
    /// Index .md and .txt documents in a directory
    Index { dir: PathBuf },
    /// Search indexed knowledge with citations
    Search {
        query: String,
        #[arg(long, default_value_t = 3)]
        limit: usize,
    },
}

#[derive(Debug, Subcommand)]
enum AppsCmd {
    /// Install a Craft App from a local or remote manifest
    Install {
        #[arg(long)]
        manifest: PathBuf,
        app: String,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum LlmMode {
    Scripted,
    Ollama,
}

#[derive(Debug, Deserialize)]
struct EvalCase {
    id: String,
    name: String,
    flow: String,
    input_content: String,
    expected_files: Vec<String>,
    expected_substrings: Vec<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();
    let data_root = resolve_data_dir(cli.data_dir)?;
    let paths = DataPaths::from_root(data_root);

    match cli.command {
        Commands::Init => cmd_init(&paths),
        Commands::Llm { sub } => match sub {
            LlmCmd::Ping => cmd_llm_ping(&paths).await,
        },
        Commands::Knowledge { sub } => match sub {
            KnowledgeCmd::Index { dir } => cmd_kb_index(&paths, &dir),
            KnowledgeCmd::Search { query, limit } => cmd_kb_search(&paths, &query, limit),
        },
        Commands::Run {
            flow,
            input,
            workspace,
            llm,
        } => cmd_run(&paths, &flow, &input, &workspace, llm).await,
        Commands::Jobs => cmd_jobs(&paths),
        Commands::Show { job_id } => cmd_show(&paths, &job_id),
        Commands::Approve {
            job_id,
            note,
            flow,
            llm,
        } => cmd_approve(&paths, &job_id, note, flow.as_deref(), llm).await,
        Commands::Reject { job_id, note } => cmd_reject(&paths, &job_id, note),
        Commands::Rollback { job_id } => cmd_rollback(&paths, &job_id),
        Commands::Eval { dir, llm } => cmd_eval(&paths, &dir, llm).await,
        Commands::Apps { sub } => match sub {
            AppsCmd::Install { manifest, app } => cmd_apps_install(&paths, &manifest, &app).await,
        },
    }
}

fn resolve_data_dir(override_dir: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(d) = override_dir {
        return Ok(d);
    }
    let proj = ProjectDirs::from("", "", "EnterpriseAIAgent")
        .context("failed to determine user-space ProjectDirs")?;
    Ok(proj.data_local_dir().to_path_buf())
}

fn load_or_default_config(paths: &DataPaths) -> Result<AppConfig> {
    if paths.config_path.exists() {
        let raw = fs::read_to_string(&paths.config_path)?;
        let cfg: AppConfig = toml::from_str(&raw).context("failed to parse config.toml")?;
        return Ok(cfg);
    }
    let mut cfg = AppConfig::default();
    cfg.mcp.servers = default_mcp_servers(&paths.apps_dir);
    Ok(cfg)
}

fn default_mcp_servers(apps_dir: &Path) -> BTreeMap<String, McpServerConfig> {
    let installer = CraftInstaller::new(apps_dir.to_path_buf());
    let mock_cmd = resolve_mock_craft_mcp();
    let mut map = BTreeMap::new();
    for app in ["pdf", "grid", "word", "mail"] {
        if let Ok(Some(installed)) = installer.resolve_mcp_command(app) {
            map.insert(app.to_string(), installed);
        } else {
            map.insert(
                app.to_string(),
                McpServerConfig {
                    command: mock_cmd.clone(),
                    args: vec!["--app".to_string(), app.to_string()],
                    env: BTreeMap::new(),
                },
            );
        }
    }
    map
}

fn resolve_mock_craft_mcp() -> String {
    let exe_name = if cfg!(windows) {
        "mock-craft-mcp.exe"
    } else {
        "mock-craft-mcp"
    };
    if let Ok(cur) = std::env::current_exe()
        && let Some(dir) = cur.parent()
    {
        let sibling = dir.join(exe_name);
        if sibling.exists() {
            return sibling.to_string_lossy().to_string();
        }
    }
    "mock-craft-mcp".to_string()
}

fn cmd_init(paths: &DataPaths) -> Result<()> {
    paths.ensure_dirs()?;
    if !paths.config_path.exists() {
        let mut cfg = AppConfig::default();
        cfg.mcp.servers = default_mcp_servers(&paths.apps_dir);
        let raw = toml::to_string_pretty(&cfg)?;
        fs::write(&paths.config_path, raw)?;
    }
    let _ = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    println!("Initialized Enterprise AI Agent data dir at: {}", paths.root.display());
    println!("Config: {}", paths.config_path.display());
    Ok(())
}

async fn cmd_llm_ping(paths: &DataPaths) -> Result<()> {
    let cfg = load_or_default_config(paths)?;
    let provider = OllamaProvider::from_env(&cfg.llm)?;
    let resp = provider
        .chat(ChatRequest {
            messages: vec![Message::user("Reply with: pong")],
            tools: Vec::new(),
        })
        .await?;
    println!("Model: {}", provider.model_name());
    println!("Reply: {}", resp.content.trim());
    Ok(())
}

fn cmd_kb_index(paths: &DataPaths, dir: &Path) -> Result<()> {
    paths.ensure_dirs()?;
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let kb = KnowledgeStore::new(storage)?;
    let count = kb.index_dir(dir)?;
    println!("Indexed {count} knowledge sections from {}", dir.display());
    Ok(())
}

fn cmd_kb_search(paths: &DataPaths, query: &str, limit: usize) -> Result<()> {
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let kb = KnowledgeStore::new(storage)?;
    let hits = kb.search(query, limit)?;
    if hits.is_empty() {
        println!("No matching knowledge entries.");
        return Ok(());
    }
    for (idx, h) in hits.iter().enumerate() {
        println!("[{}] {}", idx + 1, h.citation());
        println!("    {}", h.content.lines().next().unwrap_or(""));
    }
    Ok(())
}

fn build_llm_provider(
    mode: LlmMode,
    cfg: &AppConfig,
    input_path: Option<&Path>,
    workspace: Option<&Path>,
) -> Result<Arc<dyn LlmProvider>> {
    match mode {
        LlmMode::Scripted => {
            let inp = input_path
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            let ws = workspace
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            Ok(Arc::new(ScriptedProvider::new(
                scripted_pdf_grid_word_responses(&inp, &ws),
            )))
        }
        LlmMode::Ollama => Ok(Arc::new(OllamaProvider::from_env(&cfg.llm)?)),
    }
}

async fn cmd_run(
    paths: &DataPaths,
    flow_path: &Path,
    input_path: &Path,
    workspace: &Path,
    llm_mode: LlmMode,
) -> Result<()> {
    paths.ensure_dirs()?;
    fs::create_dir_all(workspace)?;
    let cfg = load_or_default_config(paths)?;
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let kb = KnowledgeStore::new(storage.clone())?;

    let flow_raw = fs::read_to_string(flow_path)
        .with_context(|| format!("failed to read flow {}", flow_path.display()))?;
    let flow: FlowDefinition = toml::from_str(&flow_raw)?;

    let ws_canon = normalize_absolute_path(workspace)?;
    let input_canon = normalize_absolute_path(input_path)?;

    let llm = build_llm_provider(llm_mode, &cfg, Some(&input_canon), Some(&ws_canon))?;
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(cfg.harness.mcp_call_timeout_secs),
        cfg.harness.max_active_tools,
    ));

    let harness = Harness::new(storage, kb, Arc::clone(&mcp), llm, paths.clone(), &cfg);
    let job = harness.create_job(CreateJobRequest {
        title: flow.name.clone(),
        source: "cli".to_string(),
        flow: Some(flow.clone()),
        workspace: ws_canon.to_string_lossy().to_string(),
        input_path: Some(input_canon.to_string_lossy().to_string()),
        tainted: flow.tainted_input,
        servers: flow.servers.clone(),
        user_prompt: format!(
            "Execute flow `{}` on input file `{}` and save outputs in workspace `{}`.",
            flow.name,
            input_canon.display(),
            ws_canon.display()
        ),
    })?;

    let res = harness.run_job(&job.id, Some(&flow)).await?;
    mcp.shutdown_all().await;

    println!("Job ID: {}", res.id);
    println!("Status: {}", res.status.as_str());
    println!("Steps: {}", res.step_count);
    if let Some(err) = res.last_error {
        println!("Error: {err}");
    }
    Ok(())
}

fn cmd_jobs(paths: &DataPaths) -> Result<()> {
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let jobs = storage.list_jobs()?;
    if jobs.is_empty() {
        println!("No jobs found.");
        return Ok(());
    }
    for j in jobs {
        println!(
            "{} | {:16} | steps={} | {}",
            j.id,
            j.status.as_str(),
            j.step_count,
            j.title
        );
    }
    Ok(())
}

fn cmd_show(paths: &DataPaths, job_id: &str) -> Result<()> {
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let job = storage.get_job(job_id)?;
    let steps = storage.list_steps(job_id)?;
    let approvals = storage.list_approvals(job_id)?;
    let snaps = storage.list_snapshots(job_id)?;

    println!("Job: {} ({})", job.id, job.title);
    println!("Status: {} | Tainted: {}", job.status.as_str(), job.tainted);
    println!("Workspace: {}", job.workspace);
    println!("Tokens: in={} out={}", job.token_in, job.token_out);
    if let Some(err) = job.last_error {
        println!("Last Error: {err}");
    }
    println!("\nSteps ({}):", steps.len());
    for s in steps {
        println!(
            "  #{} [{}] {:?} -> {} ({}ms)",
            s.step_no, s.status, s.tool_name, s.phase, s.latency_ms
        );
    }
    if !approvals.is_empty() {
        println!("\nApprovals:");
        for a in approvals {
            println!("  {} [{}] {}", a.id, a.decision.as_str(), a.summary);
        }
    }
    println!("\nSnapshots: {}", snaps.len());
    Ok(())
}

async fn cmd_approve(
    paths: &DataPaths,
    job_id: &str,
    note: Option<String>,
    flow_path: Option<&Path>,
    llm_mode: LlmMode,
) -> Result<()> {
    let cfg = load_or_default_config(paths)?;
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let kb = KnowledgeStore::new(storage.clone())?;
    let flow = flow_path
        .map(|p| -> Result<FlowDefinition> { Ok(toml::from_str(&fs::read_to_string(p)?)?) })
        .transpose()?;

    let llm = build_llm_provider(llm_mode, &cfg, None, None)?;
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(cfg.harness.mcp_call_timeout_secs),
        cfg.harness.max_active_tools,
    ));

    let harness = Harness::new(storage, kb, Arc::clone(&mcp), llm, paths.clone(), &cfg);
    let res = harness.approve_job(job_id, note, flow.as_ref()).await?;
    mcp.shutdown_all().await;
    println!("Job {} -> {}", res.id, res.status.as_str());
    Ok(())
}

fn cmd_reject(paths: &DataPaths, job_id: &str, note: Option<String>) -> Result<()> {
    let cfg = load_or_default_config(paths)?;
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let kb = KnowledgeStore::new(storage.clone())?;
    let llm: Arc<dyn LlmProvider> = Arc::new(ScriptedProvider::new(Vec::new()));
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(cfg.harness.mcp_call_timeout_secs),
        cfg.harness.max_active_tools,
    ));
    let harness = Harness::new(storage, kb, mcp, llm, paths.clone(), &cfg);
    let res = harness.reject_job(job_id, note)?;
    println!("Job {} -> {}", res.id, res.status.as_str());
    Ok(())
}

fn cmd_rollback(paths: &DataPaths, job_id: &str) -> Result<()> {
    let cfg = load_or_default_config(paths)?;
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let kb = KnowledgeStore::new(storage.clone())?;
    let llm: Arc<dyn LlmProvider> = Arc::new(ScriptedProvider::new(Vec::new()));
    let mcp = Arc::new(McpSupervisor::new(
        cfg.mcp.servers.clone(),
        Duration::from_secs(cfg.harness.mcp_call_timeout_secs),
        cfg.harness.max_active_tools,
    ));
    let harness = Harness::new(storage, kb, mcp, llm, paths.clone(), &cfg);
    let restored = harness.rollback_job(job_id)?;
    println!(
        "Rolled back job {job_id} ({} files restored/cleaned).",
        restored.len()
    );
    Ok(())
}

async fn cmd_eval(base_paths: &DataPaths, dir: &Path, llm_mode: LlmMode) -> Result<()> {
    let base_cfg = load_or_default_config(base_paths)?;
    let mut cases = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("toml") {
            let raw = fs::read_to_string(&p)?;
            let c: EvalCase = toml::from_str(&raw)
                .with_context(|| format!("failed to parse eval case {}", p.display()))?;
            cases.push(c);
        }
    }
    cases.sort_by(|a, b| a.id.cmp(&b.id));
    if cases.is_empty() {
        bail!("no .toml eval cases found in {}", dir.display());
    }

    let mut passed = 0usize;
    let total = cases.len();
    for c in &cases {
        let tmp = tempfile::TempDir::new()?;
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs()?;
        let ws = tmp.path().join("ws");
        fs::create_dir_all(&ws)?;
        let ws_canon = normalize_absolute_path(&ws)?;
        let input_file = tmp.path().join("input.pdf.txt");
        fs::write(&input_file, &c.input_content)?;
        let input_canon = normalize_absolute_path(&input_file)?;

        let flow_path = Path::new(&c.flow);
        let flow: FlowDefinition = toml::from_str(&fs::read_to_string(flow_path)?)?;

        let mut cfg = base_cfg.clone();
        cfg.mcp.servers = default_mcp_servers(&paths.apps_dir);
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
        let kb = KnowledgeStore::new(storage.clone())?;
        let kb_dir = Path::new("samples/kb");
        if kb_dir.exists() {
            let _ = kb.index_dir(kb_dir)?;
        }

        let mcp = Arc::new(McpSupervisor::new(
            cfg.mcp.servers.clone(),
            Duration::from_secs(cfg.harness.mcp_call_timeout_secs),
            cfg.harness.max_active_tools,
        ));
        let llm = build_llm_provider(llm_mode, &cfg, Some(&input_canon), Some(&ws_canon))?;
        let harness = Harness::new(storage, kb, Arc::clone(&mcp), llm, paths, &cfg);
        let job = harness.create_job(CreateJobRequest {
            title: c.name.clone(),
            source: "eval".to_string(),
            flow: Some(flow.clone()),
            workspace: ws_canon.to_string_lossy().to_string(),
            input_path: Some(input_canon.to_string_lossy().to_string()),
            tainted: false,
            servers: flow.servers.clone(),
            user_prompt: format!(
                "Eval case {}: Execute flow `{}` on input file `{}` and save outputs inside workspace `{}`.",
                c.id,
                flow.name,
                input_canon.display(),
                ws_canon.display()
            ),
        })?;
        let res = harness.run_job(&job.id, Some(&flow)).await?;
        mcp.shutdown_all().await;

        let mut ok = res.status == JobStatus::Completed;
        let mut combined = String::new();
        for f in &c.expected_files {
            let fp = ws_canon.join(f);
            if !fp.exists() {
                ok = false;
            } else if let Ok(txt) = fs::read_to_string(&fp) {
                combined.push_str(&txt);
            }
        }
        for sub in &c.expected_substrings {
            if !combined.contains(sub) {
                ok = false;
            }
        }
        if ok {
            passed += 1;
            println!("[PASS] {} - {}", c.id, c.name);
        } else {
            println!(
                "[FAIL] {} - {} (status={})",
                c.id,
                c.name,
                res.status.as_str()
            );
        }
    }

    println!("Eval summary: {passed}/{total} passed");
    if passed != total {
        bail!("{passed}/{total} eval cases passed");
    }
    Ok(())
}

async fn cmd_apps_install(paths: &DataPaths, manifest_path: &Path, app: &str) -> Result<()> {
    paths.ensure_dirs()?;
    let manifest = AppManifest::from_file(manifest_path)?;
    let installer = CraftInstaller::new(paths.apps_dir.clone());
    let installed = installer.install_from_manifest(&manifest, app).await?;
    println!(
        "Installed {} v{} -> {}",
        installed.app,
        installed.version,
        installed.binary_path.display()
    );
    Ok(())
}
