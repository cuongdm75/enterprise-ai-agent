use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agent_flows::{FlowStore, compile_graph};
use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::KnowledgeStore;
use agent_llm::ScriptedProvider;
use agent_mcp::McpSupervisor;
use agent_runtime::{
    AgentRuntime, KeychainSecretResolver, ProviderPurpose, build_provider, default_mcp_servers,
    load_config, ping_llm, purpose_for_flow, resolve_data_dir, resolve_mock_craft_mcp, save_config,
};
use agent_storage::{Storage, normalize_absolute_path};
use agent_types::{AppConfig, DataPaths, FlowDefinition, JobStatus, Role};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use craft_installer::{AppManifest, CraftInstaller};
use serde::Deserialize;

#[derive(Debug, Parser)]
#[command(name = "eaa", about = "Enterprise AI Agent CLI")]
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
    /// MailCraft inbox operations (Luồng 2)
    Mail {
        #[command(subcommand)]
        sub: MailCmd,
    },
    /// List all jobs
    Jobs,
    /// List all tasks on the Control Board
    Tasks,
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
    /// Manage Visual DAG Flows
    Flows {
        #[command(subcommand)]
        sub: FlowsCmd,
    },
    /// Inspect and test MCP servers (including Business MCPs)
    Mcp {
        #[command(subcommand)]
        sub: McpCmd,
    },
    /// Pause a running job
    Pause { job_id: String },
    /// Resume a paused job
    Resume { job_id: String },
    /// Cancel a job
    Cancel { job_id: String },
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
enum MailCmd {
    /// Poll MailCraft inbox, triage new emails and create Control Board tasks
    Check {
        #[arg(long, value_enum, default_value = "ollama")]
        llm: LlmMode,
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
    /// Install Craft Apps and seed Knowledge templates for one or more roles
    InstallRole {
        #[arg(required = true)]
        roles: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
enum FlowsCmd {
    /// List available Visual DAG Flows
    List,
    /// Validate and compile a Flow JSON/YAML file
    Validate { file: PathBuf },
    /// Run a saved or built-in Flow by ID
    Run {
        flow_id: String,
        #[arg(long)]
        input: Option<PathBuf>,
        #[arg(long)]
        prompt: Option<String>,
        #[arg(long, value_enum, default_value = "scripted")]
        llm: LlmMode,
    },
}

#[derive(Debug, Subcommand)]
enum McpCmd {
    /// List configured MCP servers
    List,
    /// Test connection and list tools for an MCP server
    Test { server: String },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum LlmMode {
    Scripted,
    Ollama,
}

impl LlmMode {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Scripted => "scripted",
            Self::Ollama => "ollama",
        }
    }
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
        Commands::Mail { sub } => match sub {
            MailCmd::Check { llm } => cmd_mail_check(&paths, llm).await,
        },
        Commands::Jobs => cmd_jobs(&paths),
        Commands::Tasks => cmd_tasks(&paths),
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
            AppsCmd::InstallRole { roles } => cmd_apps_install_role(&paths, &roles).await,
        },
        Commands::Flows { sub } => match sub {
            FlowsCmd::List => cmd_flows_list(&paths),
            FlowsCmd::Validate { file } => cmd_flows_validate(&paths, &file),
            FlowsCmd::Run {
                flow_id,
                input,
                prompt,
                llm,
            } => cmd_flows_run(&paths, &flow_id, input.as_deref(), prompt.as_deref(), llm).await,
        },
        Commands::Mcp { sub } => match sub {
            McpCmd::List => cmd_mcp_list(&paths),
            McpCmd::Test { server } => cmd_mcp_test(&paths, &server).await,
        },
        Commands::Pause { job_id } => cmd_pause(&paths, &job_id),
        Commands::Resume { job_id } => cmd_resume(&paths, &job_id).await,
        Commands::Cancel { job_id } => cmd_cancel(&paths, &job_id),
    }
}

fn cmd_init(paths: &DataPaths) -> Result<()> {
    paths.ensure_dirs()?;
    if !paths.config_path.exists() {
        let mut cfg = AppConfig::default();
        cfg.mcp.servers = default_mcp_servers(&paths.apps_dir);
        save_config(paths, &cfg)?;
    }
    let _ = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    println!(
        "Initialized Enterprise AI Agent data dir at: {}",
        paths.root.display()
    );
    println!("Config: {}", paths.config_path.display());
    Ok(())
}

async fn cmd_llm_ping(paths: &DataPaths) -> Result<()> {
    let cfg = load_config(paths)?;
    let res = ping_llm(&cfg).await?;
    println!("Model: {}", res.model);
    println!("Reply: {}", res.reply);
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

async fn cmd_run(
    paths: &DataPaths,
    flow_path: &Path,
    input_path: &Path,
    workspace: &Path,
    llm_mode: LlmMode,
) -> Result<()> {
    paths.ensure_dirs()?;
    fs::create_dir_all(workspace)?;
    let cfg = load_config(paths)?;
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let kb = KnowledgeStore::new(storage.clone())?;

    let flow_raw = fs::read_to_string(flow_path)
        .with_context(|| format!("failed to read flow {}", flow_path.display()))?;
    let flow: FlowDefinition = toml::from_str(&flow_raw)?;

    let ws_canon = normalize_absolute_path(workspace)?;
    let input_canon = normalize_absolute_path(input_path)?;

    let ws_str = ws_canon.to_string_lossy().to_string();
    let input_str = input_canon.to_string_lossy().to_string();
    let user_prompt = format!(
        "Execute flow `{}` on input file `{}` and save outputs in workspace `{}`.",
        flow.name,
        input_canon.display(),
        ws_canon.display()
    );
    let llm = build_provider(
        &cfg,
        purpose_for_flow(&flow, Some(&input_str), &ws_str, &user_prompt),
        Some(llm_mode.as_str()),
    )?;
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

async fn cmd_mail_check(paths: &DataPaths, llm_mode: LlmMode) -> Result<()> {
    let rt = AgentRuntime::open(Some(paths.root.clone()))?;
    let job_ids = rt.check_inbox_with_llm(Some(llm_mode.as_str())).await?;
    if job_ids.is_empty() {
        println!("No new mail messages.");
        rt.mcp_arc().shutdown_all().await;
        return Ok(());
    }
    for jid in job_ids {
        let res = rt.run(&jid).await?;
        println!("{} | {} | {}", res.id, res.status.as_str(), res.title);
    }
    rt.mcp_arc().shutdown_all().await;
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

fn cmd_tasks(paths: &DataPaths) -> Result<()> {
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let tasks = storage.list_all_tasks()?;
    if tasks.is_empty() {
        println!("No tasks found.");
        return Ok(());
    }
    for t in tasks {
        println!(
            "{} | {:10} | {:8} | {} | {}",
            t.id,
            t.status,
            t.priority.as_deref().unwrap_or("normal"),
            t.assignee,
            t.title
        );
    }
    Ok(())
}

fn cmd_show(paths: &DataPaths, job_id: &str) -> Result<()> {
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let job = storage.get_job(job_id)?;
    let steps = storage.list_steps(job_id)?;
    let approvals = storage.list_approvals(job_id)?;
    let tasks = storage.list_tasks(job_id)?;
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
    if !tasks.is_empty() {
        println!("\nTasks:");
        for t in tasks {
            println!("  {} [{}] {} -> {}", t.id, t.status, t.assignee, t.title);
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
    let cfg = load_config(paths)?;
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let kb = KnowledgeStore::new(storage.clone())?;
    let flow = match flow_path {
        Some(p) => Some(toml::from_str::<FlowDefinition>(&fs::read_to_string(p)?)?),
        None => storage
            .get_job(job_id)?
            .flow_id
            .as_deref()
            .and_then(agent_runtime::get_flow),
    };

    let llm = build_provider(&cfg, ProviderPurpose::ResumeFinish, Some(llm_mode.as_str()))?;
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
    let cfg = load_config(paths)?;
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let kb = KnowledgeStore::new(storage.clone())?;
    let llm = Arc::new(ScriptedProvider::new(Vec::new()));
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
    let cfg = load_config(paths)?;
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let kb = KnowledgeStore::new(storage.clone())?;
    let llm = Arc::new(ScriptedProvider::new(Vec::new()));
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
    let base_cfg = load_config(base_paths)?;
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
        let mock_cmd = resolve_mock_craft_mcp();
        for s in &flow.servers {
            if s != "board" && !cfg.mcp.servers.contains_key(s) {
                cfg.mcp.servers.insert(
                    s.clone(),
                    agent_types::McpServerConfig::stdio(
                        mock_cmd.clone(),
                        vec!["--app".to_string(), s.clone()],
                    ),
                );
            }
        }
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
        let ws_str = ws_canon.to_string_lossy().to_string();
        let input_str = input_canon.to_string_lossy().to_string();
        let user_prompt = format!(
            "Eval case {}: Execute flow `{}` on input file `{}` and save outputs inside workspace `{}`.",
            c.id,
            flow.name,
            input_canon.display(),
            ws_canon.display()
        );
        let llm = build_provider(
            &cfg,
            purpose_for_flow(&flow, Some(&input_str), &ws_str, &user_prompt),
            Some(llm_mode.as_str()),
        )?;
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

async fn cmd_apps_install_role(paths: &DataPaths, raw_roles: &[String]) -> Result<()> {
    let mut parsed_roles: Vec<Role> = Vec::new();
    for r in raw_roles {
        let normalized = r.trim().to_ascii_lowercase();
        let role: Role = serde_json::from_str(&format!("\"{normalized}\"")).with_context(|| {
            format!("unknown role `{r}` (expected: office, engineer, designer, manager)")
        })?;
        if !parsed_roles.contains(&role) {
            parsed_roles.push(role);
        }
    }

    let rt = AgentRuntime::open(Some(paths.root.clone()))?;
    let apps = rt.install_role_apps(&parsed_roles).await?;
    let chunks = rt.seed_role_knowledge(&parsed_roles)?;

    println!(
        "{:<12} | {:<14} | {:<14} | Source",
        "App", "Display Name", "Status"
    );
    println!("{:-<12}-+-{:-<14}-+-{:-<14}-+-{:-<16}", "", "", "", "");
    for a in apps
        .iter()
        .filter(|a| a.status != "NotInstalled" && a.status != "NotAvailable")
    {
        println!(
            "{:<12} | {:<14} | {:<14} | {}",
            a.name, a.display_name, a.status, a.source
        );
    }
    println!("Seeded {chunks} knowledge chunk(s) for roles: {raw_roles:?}");
    Ok(())
}

fn cmd_flows_list(paths: &DataPaths) -> Result<()> {
    let store = FlowStore::new(paths.flows_dir.clone());
    for g in store.list_flows()? {
        println!(
            "{:24} | nodes={} | edges={} | {}",
            g.id,
            g.nodes.len(),
            g.edges.len(),
            g.name
        );
    }
    Ok(())
}

fn cmd_flows_validate(paths: &DataPaths, file: &Path) -> Result<()> {
    let store = FlowStore::new(paths.flows_dir.clone());
    let raw = fs::read_to_string(file)?;
    let graph = store.import_flow(&raw, None)?;
    let compiled = compile_graph(&graph)?;
    println!(
        "Valid DAG `{}` ({}): {} steps, servers={:?}",
        compiled.id,
        compiled.name,
        compiled.steps.len(),
        compiled.servers
    );
    Ok(())
}

async fn cmd_flows_run(
    paths: &DataPaths,
    flow_id: &str,
    input: Option<&Path>,
    prompt: Option<&str>,
    llm_mode: LlmMode,
) -> Result<()> {
    let rt = AgentRuntime::open(Some(paths.root.clone()))?;
    let job_id = rt.start_custom_flow(flow_id, input, prompt, Some(llm_mode.as_str()))?;
    let res = rt.run(&job_id).await?;
    rt.mcp_arc().shutdown_all().await;
    println!("Job ID: {}", res.id);
    println!("Status: {}", res.status.as_str());
    println!("Steps: {}", res.step_count);
    Ok(())
}

fn cmd_mcp_list(paths: &DataPaths) -> Result<()> {
    let cfg = load_config(paths)?;
    for (name, srv) in &cfg.mcp.servers {
        println!(
            "{:16} | {:?} | business={} | enabled={} | {:?}",
            name,
            srv.transport,
            srv.is_business,
            srv.enabled,
            srv.url.as_deref().unwrap_or(&srv.command)
        );
    }
    Ok(())
}

async fn cmd_mcp_test(paths: &DataPaths, server: &str) -> Result<()> {
    let cfg = load_config(paths)?;
    let resolver = Arc::new(KeychainSecretResolver::default());
    let sup = McpSupervisor::with_secret_resolver(
        cfg.mcp.servers,
        Duration::from_secs(cfg.harness.mcp_call_timeout_secs),
        cfg.harness.max_active_tools,
        resolver,
    );
    let tools = sup.discover_server_tools(server).await?;
    println!("Discovered {} tools on `{server}`:", tools.len());
    for t in tools {
        println!("  - {server}__{}: {}", t.name, t.description);
    }
    sup.shutdown_all().await;
    Ok(())
}

fn cmd_pause(paths: &DataPaths, job_id: &str) -> Result<()> {
    let rt = AgentRuntime::open(Some(paths.root.clone()))?;
    let job = rt.pause(job_id)?;
    println!("Job {} -> {}", job.id, job.status.as_str());
    Ok(())
}

async fn cmd_resume(paths: &DataPaths, job_id: &str) -> Result<()> {
    let rt = AgentRuntime::open(Some(paths.root.clone()))?;
    let job = rt.resume(job_id).await?;
    rt.mcp_arc().shutdown_all().await;
    println!("Job {} -> {}", job.id, job.status.as_str());
    Ok(())
}

fn cmd_cancel(paths: &DataPaths, job_id: &str) -> Result<()> {
    let rt = AgentRuntime::open(Some(paths.root.clone()))?;
    let job = rt.cancel(job_id)?;
    println!("Job {} -> {}", job.id, job.status.as_str());
    Ok(())
}
