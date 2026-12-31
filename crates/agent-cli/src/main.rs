use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agent_flows::{FlowStore, compile_graph};
use agent_harness::{CreateJobRequest, Harness};
use agent_knowledge::KnowledgeStore;
use agent_llm::ScriptedProvider;
use agent_mcp::{McpCapabilityCache, McpSupervisor};
use agent_runtime::{
    AgentRuntime, KeychainSecretResolver, NoopEventSink, ProviderPurpose, RuntimeOpenOptions,
    SkillStore, build_gateway, build_provider, default_agent_rules, default_mcp_servers,
    load_agent_rules, load_config, match_skills_for_prompt, ping_llm, purpose_for_flow,
    resolve_data_dir, resolve_mock_craft_mcp, save_config,
};
use agent_storage::{Storage, normalize_absolute_path};
use agent_types::{
    AppConfig, DataPaths, FlowDefinition, JobStatus, Role, StartSwarmInput, SwarmBoardFilter,
    SwarmBoardLayer, SwarmMessage, SwarmMessageKind,
};
use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use serde::Deserialize;

#[derive(Debug, Parser)]
#[command(name = "eaa", version, about = "Enterprise AI Agent CLI")]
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
        #[arg(long, default_value_t = 1, help = "Maximum concurrent eval cases")]
        jobs: usize,
    },
    /// Run standardized offline BFCL/StableToolBench-style local tool-calling benchmark
    EvalLocal {
        #[arg(long, value_enum, default_value = "offline")]
        mode: EvalLocalMode,
        #[arg(long, default_value = "default", help = "Benchmark suite name (default, bfcl, stable-toolbench, craft-office, craft-cad-pdf, adversarial, all)")]
        suite: String,
        #[arg(long, help = "Optional gateway route or provider override (never required in offline mode)")]
        provider: Option<String>,
        #[arg(long, help = "Output structured JSON report")]
        json: bool,
        #[arg(long, help = "Write JSON report to a file path")]
        output: Option<PathBuf>,
        #[arg(long, help = "Export strict ACEF v2.0 AgentEvalSubmission JSON into this directory")]
        acef_out: Option<PathBuf>,
        #[arg(long, help = "Copy generated workspace artifacts under <dir>/<run_id>/ for ACEF verification")]
        artifacts_out: Option<PathBuf>,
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
    /// Manage Claude-compatible Enterprise Skills
    Skills {
        #[command(subcommand)]
        sub: SkillsCmd,
    },
    /// Run and inspect Multi-Agent Swarms
    Swarm {
        #[command(subcommand)]
        sub: SwarmCmd,
    },
    /// Send a Copilot Chat request (supports multi-session --session / --project and --auto-defaults)
    Chat {
        prompt: String,
        #[arg(long)]
        input: Option<PathBuf>,
        #[arg(long, value_enum, default_value = "ollama")]
        llm: LlmMode,
        #[arg(
            long,
            default_value_t = false,
            help = "Exit 0 instead of 2 when job stops waiting for approval/input"
        )]
        allow_pending: bool,
        #[arg(long, help = "Continue an existing design project by ID or slug")]
        project: Option<String>,
        #[arg(long, help = "Continue an existing conversation/job session ID")]
        session: Option<String>,
        #[arg(
            long,
            default_value_t = false,
            help = "Auto-resolve clarification prompts using smart safe defaults"
        )]
        auto_defaults: bool,
    },
    /// Answer a pending structured clarification prompt and resume the job
    Reply {
        job_id: String,
        #[arg(long, default_value_t = false, help = "Use safe defaults for unanswered questions")]
        defaults: bool,
        #[arg(long, help = "JSON object mapping question id -> answer")]
        answers: Option<String>,
        #[arg(long, help = "Free-text reply or note")]
        text: Option<String>,
        #[arg(long, value_enum, default_value = "ollama")]
        llm: LlmMode,
        #[arg(long, default_value_t = false)]
        allow_pending: bool,
    },
    /// Inspect, diff, and roll back persistent design projects
    Project {
        #[command(subcommand)]
        sub: ProjectCmd,
    },
    /// Discover MCP tools from configured servers and build tools_index.bin
    SyncTools {
        #[arg(long = "server")]
        servers: Vec<String>,
        #[arg(long, help = "Path to apps.toml / config.toml declaring MCP servers")]
        config: Option<PathBuf>,
        #[arg(long, help = "Path to tool_overrides.toml metadata patch file")]
        overrides: Option<PathBuf>,
        #[arg(long, help = "Custom output path for tools_index.bin")]
        output: Option<PathBuf>,
    },
    /// Inspect hybrid tool routing scores, matched terms, and domain overlap warnings
    DiagnoseRouting {
        prompt: String,
        #[arg(long, default_value_t = 15)]
        top_k: usize,
        #[arg(long)]
        domain: Option<String>,
        #[arg(long)]
        index: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Export QA-filtered, anonymized JSONL training traces from local Storage
    ExportTrainingData {
        #[arg(long, help = "Output JSONL path (default: <data_dir>/training_data.jsonl)")]
        output: Option<PathBuf>,
        #[arg(long, default_value_t = 75, help = "Minimum swarm evaluation score")]
        min_score: u32,
        #[arg(
            long,
            num_args = 0..=1,
            default_missing_value = "true",
            default_value_t = true,
            help = "Include standalone completed jobs"
        )]
        include_jobs: bool,
        #[arg(
            long,
            num_args = 0..=1,
            default_missing_value = "true",
            default_value_t = true,
            help = "Include completed swarm runs meeting min-score"
        )]
        include_swarms: bool,
        #[arg(long, help = "Maximum number of records to export")]
        limit: Option<usize>,
        #[arg(long, help = "Analyze and report without creating or modifying output file")]
        dry_run: bool,
        #[arg(long, help = "Output structured JSON report")]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum LlmCmd {
    /// Ping configured LLM provider (Ollama Cloud, Gateway, or local)
    Ping,
    /// Inspect configured LLM gateway routes, fallback order, and pricing
    Routes {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum KnowledgeCmd {
    /// Index supported documents (PDF/Office/MD/TXT/CSV) in a directory
    Index {
        dir: PathBuf,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long, default_value = "SOP")]
        tag: String,
    },
    /// Ingest a single file into the Knowledge Base
    AddFile {
        file: PathBuf,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long, default_value = "SOP")]
        tag: String,
    },
    /// Add a manual note, Markdown entry, or Q&A item to the Knowledge Base
    AddNote {
        #[arg(long, default_value = "default")]
        workspace: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        content: Option<String>,
        #[arg(long)]
        content_file: Option<PathBuf>,
        #[arg(long, default_value = "NOTE")]
        tag: String,
        #[arg(long, default_value = "manual_note")]
        source_kind: String,
    },
    /// List indexed knowledge documents
    List {
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        source_type: Option<String>,
        #[arg(long)]
        query: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long)]
        json: bool,
    },
    /// Show chunks stored for a document
    Chunks {
        doc_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Search indexed knowledge with Hybrid RRF (FTS5 + Vector) and citations
    Search {
        query: String,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        source_type: Option<String>,
        #[arg(long, default_value_t = 5)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Delete a document and its chunks/vectors from the Knowledge Base
    DeleteDoc { doc_id: String },
    /// Show Knowledge Base health and consistency diagnostics
    Health {
        #[arg(long)]
        json: bool,
    },
    /// Repair Knowledge Base index (remove orphan vectors, rebuild missing vectors & FTS5, reconcile chunk counts)
    Repair {
        #[arg(long)]
        json: bool,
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
    /// List known Craft Apps, installed versions, and update status
    List,
    /// Install a Craft App (defaults to latest release from effective manifest)
    Install {
        #[arg(long, help = "Optional manifest URL/file or local executable path")]
        manifest: Option<String>,
        app: String,
    },
    /// Check all Craft Apps for newer releases
    CheckUpdates,
    /// Update one Craft App or all installed Craft Apps to the latest release
    Update {
        #[arg(help = "Optional app name (e.g. word); omit to update all installed apps")]
        app: Option<String>,
    },
    /// Install Craft Apps and seed Knowledge templates for one or more roles
    InstallRole {
        #[arg(required = true)]
        roles: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
enum ProjectCmd {
    /// Create a new persistent design project
    Create {
        slug: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value = "cad.draft")]
        domain: String,
    },
    /// List persistent design projects
    List,
    /// Show project metadata and active revision
    Show { id: String },
    /// List revisions for a project
    Revisions { id: String },
    /// Diff two revisions of a project
    Diff { id: String, rev_a: i64, rev_b: i64 },
    /// Non-destructively revert a project to an earlier revision (creates forward-revert rev)
    Rollback { id: String, rev: i64 },
}

#[derive(Debug, Subcommand)]
enum FlowsCmd {
    /// List available Visual DAG Flows
    List,
    /// Validate and compile a Flow JSON/YAML/TOML file
    Validate { file: PathBuf },
    /// Run a saved or built-in Flow by ID
    Run {
        flow_id: String,
        #[arg(long)]
        input: Option<PathBuf>,
        #[arg(long)]
        prompt: Option<String>,
        #[arg(long, help = "Override workspace directory for this flow run")]
        workspace: Option<PathBuf>,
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
    /// Sync MCP tools into tools_index.bin for dynamic hybrid routing
    SyncTools {
        #[arg(long = "server")]
        servers: Vec<String>,
        #[arg(long, help = "Path to apps.toml / config.toml declaring MCP servers")]
        config: Option<PathBuf>,
        #[arg(long, help = "Path to tool_overrides.toml metadata patch file")]
        overrides: Option<PathBuf>,
        #[arg(long, help = "Custom output path for tools_index.bin")]
        output: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum SkillsCmd {
    /// List installed Claude-compatible skills
    List,
    /// Show details and full Markdown content of a skill
    Show { id: String },
    /// Import a skill from a Markdown file (.md / SKILL.md)
    Add { file: PathBuf },
    /// Delete a skill by ID
    Delete { id: String },
}

#[derive(Debug, Subcommand)]
enum SwarmCmd {
    /// Run a multi-agent Swarm task end-to-end
    Run {
        prompt: String,
        #[arg(long)]
        input: Option<PathBuf>,
        #[arg(long, default_value_t = 10)]
        max_rework: u32,
        #[arg(long = "skill")]
        skills: Vec<String>,
        #[arg(long)]
        auto_apply_skills: bool,
        #[arg(long, value_enum, default_value = "scripted")]
        llm: LlmMode,
    },
    /// List recorded Swarm runs
    List,
    /// Show detailed status, agents, messages, and skill proposals for a Swarm run
    Show {
        swarm_id: String,
        #[arg(long)]
        layer: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        round: Option<i64>,
    },
    /// Inspect multi-layer Swarm board summary (Session → Round → Wave → Worker) and filtered messages
    Board {
        swarm_id: String,
        #[arg(long)]
        layer: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        round: Option<i64>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
enum EvalLocalMode {
    #[value(alias = "scripted")]
    Offline,
    Gateway,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum LlmMode {
    Scripted,
    Ollama,
    Openai,
    #[value(alias = "claude")]
    Anthropic,
    #[value(alias = "google")]
    Gemini,
    #[value(alias = "local_bridge")]
    LocalBridge,
    Gateway,
}

impl LlmMode {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Scripted => "scripted",
            Self::Ollama => "ollama",
            Self::Openai => "openai",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::LocalBridge => "local_bridge",
            Self::Gateway => "gateway",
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
        .with_writer(std::io::stderr)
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
            LlmCmd::Routes { json } => cmd_llm_routes(&paths, json),
        },
        Commands::Knowledge { sub } => match sub {
            KnowledgeCmd::Index {
                dir,
                workspace,
                tag,
            } => cmd_kb_index(&paths, &dir, workspace.as_deref(), &tag).await,
            KnowledgeCmd::AddFile {
                file,
                workspace,
                tag,
            } => cmd_kb_add_file(&paths, &file, workspace.as_deref(), &tag).await,
            KnowledgeCmd::AddNote {
                workspace,
                title,
                content,
                content_file,
                tag,
                source_kind,
            } => cmd_kb_add_note(
                &paths,
                &workspace,
                &title,
                content.as_deref(),
                content_file.as_deref(),
                &tag,
                &source_kind,
            ),
            KnowledgeCmd::List {
                workspace,
                status,
                tag,
                source_type,
                query,
                limit,
                offset,
                json,
            } => cmd_kb_list(
                &paths,
                workspace,
                status,
                tag,
                source_type,
                query,
                limit,
                offset,
                json,
            ),
            KnowledgeCmd::Chunks { doc_id, json } => cmd_kb_chunks(&paths, &doc_id, json),
            KnowledgeCmd::Search {
                query,
                workspace,
                tag,
                source_type,
                limit,
                json,
            } => cmd_kb_search(
                &paths,
                &query,
                workspace.as_deref(),
                tag.as_deref(),
                source_type.as_deref(),
                limit,
                json,
            ),
            KnowledgeCmd::DeleteDoc { doc_id } => cmd_kb_delete_doc(&paths, &doc_id),
            KnowledgeCmd::Health { json } => cmd_kb_health(&paths, json),
            KnowledgeCmd::Repair { json } => cmd_kb_repair(&paths, json),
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
        Commands::Eval { dir, llm, jobs } => cmd_eval(&paths, &dir, llm, jobs).await,
        Commands::EvalLocal {
            mode,
            suite,
            provider,
            json,
            output,
            acef_out,
            artifacts_out,
        } => {
            cmd_eval_local(
                &paths,
                mode,
                &suite,
                provider.as_deref(),
                json,
                output.as_deref(),
                acef_out.as_deref(),
                artifacts_out.as_deref(),
            )
            .await
        }
        Commands::Apps { sub } => match sub {
            AppsCmd::List => cmd_apps_list(&paths).await,
            AppsCmd::Install { manifest, app } => {
                cmd_apps_install(&paths, manifest.as_deref(), &app).await
            }
            AppsCmd::CheckUpdates => cmd_apps_check_updates(&paths).await,
            AppsCmd::Update { app } => cmd_apps_update(&paths, app.as_deref()).await,
            AppsCmd::InstallRole { roles } => cmd_apps_install_role(&paths, &roles).await,
        },
        Commands::Flows { sub } => match sub {
            FlowsCmd::List => cmd_flows_list(&paths),
            FlowsCmd::Validate { file } => cmd_flows_validate(&paths, &file),
            FlowsCmd::Run {
                flow_id,
                input,
                prompt,
                workspace,
                llm,
            } => {
                cmd_flows_run(
                    &paths,
                    &flow_id,
                    input.as_deref(),
                    prompt.as_deref(),
                    workspace.as_deref(),
                    llm,
                )
                .await
            }
        },
        Commands::Mcp { sub } => match sub {
            McpCmd::List => cmd_mcp_list(&paths),
            McpCmd::Test { server } => cmd_mcp_test(&paths, &server).await,
            McpCmd::SyncTools {
                servers,
                config,
                overrides,
                output,
            } => {
                cmd_sync_tools(
                    &paths,
                    &servers,
                    config.as_deref(),
                    overrides.as_deref(),
                    output.as_deref(),
                )
                .await
            }
        },
        Commands::Pause { job_id } => cmd_pause(&paths, &job_id),
        Commands::Resume { job_id } => cmd_resume(&paths, &job_id).await,
        Commands::Cancel { job_id } => cmd_cancel(&paths, &job_id),
        Commands::Skills { sub } => match sub {
            SkillsCmd::List => cmd_skills_list(&paths),
            SkillsCmd::Show { id } => cmd_skills_show(&paths, &id),
            SkillsCmd::Add { file } => cmd_skills_add(&paths, &file),
            SkillsCmd::Delete { id } => cmd_skills_delete(&paths, &id),
        },
        Commands::Swarm { sub } => match sub {
            SwarmCmd::Run {
                prompt,
                input,
                max_rework,
                skills,
                auto_apply_skills,
                llm,
            } => {
                cmd_swarm_run(
                    &paths,
                    prompt,
                    input.as_deref(),
                    max_rework,
                    skills,
                    auto_apply_skills,
                    llm,
                )
                .await
            }
            SwarmCmd::List => cmd_swarm_list(&paths),
            SwarmCmd::Show {
                swarm_id,
                layer,
                kind,
                round,
            } => cmd_swarm_show(
                &paths,
                &swarm_id,
                layer.as_deref(),
                kind.as_deref(),
                round,
            ),
            SwarmCmd::Board {
                swarm_id,
                layer,
                kind,
                round,
                limit,
                json,
            } => cmd_swarm_board(
                &paths,
                &swarm_id,
                layer.as_deref(),
                kind.as_deref(),
                round,
                limit,
                json,
            ),
        },
        Commands::Chat {
            prompt,
            input,
            llm,
            allow_pending,
            project,
            session,
            auto_defaults,
        } => {
            let code = cmd_chat(
                &paths,
                &prompt,
                input.as_deref(),
                llm,
                allow_pending,
                project.as_deref(),
                session.as_deref(),
                auto_defaults,
            )
            .await?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Commands::Reply {
            job_id,
            defaults,
            answers,
            text,
            llm,
            allow_pending,
        } => {
            let code = cmd_reply(
                &paths,
                &job_id,
                defaults,
                answers.as_deref(),
                text.as_deref(),
                llm,
                allow_pending,
            )
            .await?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Commands::Project { sub } => match sub {
            ProjectCmd::Create { slug, name, domain } => {
                cmd_project_create(&paths, &slug, name.as_deref(), &domain)
            }
            ProjectCmd::List => cmd_project_list(&paths),
            ProjectCmd::Show { id } => cmd_project_show(&paths, &id),
            ProjectCmd::Revisions { id } => cmd_project_revisions(&paths, &id),
            ProjectCmd::Diff { id, rev_a, rev_b } => cmd_project_diff(&paths, &id, rev_a, rev_b),
            ProjectCmd::Rollback { id, rev } => cmd_project_rollback(&paths, &id, rev),
        },
        Commands::SyncTools {
            servers,
            config,
            overrides,
            output,
        } => {
            cmd_sync_tools(
                &paths,
                &servers,
                config.as_deref(),
                overrides.as_deref(),
                output.as_deref(),
            )
            .await
        }
        Commands::DiagnoseRouting {
            prompt,
            top_k,
            domain,
            index,
            json,
        } => cmd_diagnose_routing(&paths, &prompt, top_k, domain.as_deref(), index.as_deref(), json),
        Commands::ExportTrainingData {
            output,
            min_score,
            include_jobs,
            include_swarms,
            limit,
            dry_run,
            json,
        } => cmd_export_training_data(
            &paths,
            output,
            min_score,
            include_jobs,
            include_swarms,
            limit,
            dry_run,
            json,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn cmd_export_training_data(
    paths: &DataPaths,
    output: Option<PathBuf>,
    min_score: u32,
    include_jobs: bool,
    include_swarms: bool,
    limit: Option<usize>,
    dry_run: bool,
    json_output: bool,
) -> Result<()> {
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let output_path = output.unwrap_or_else(|| paths.root.join("training_data.jsonl"));
    let report = agent_runtime::export_training_data_from_storage(
        &storage,
        agent_runtime::TrainingExportOptions {
            output_path,
            min_score,
            include_jobs,
            include_swarms,
            limit,
            dry_run,
        },
    )?;

    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        let mode = if report.dry_run { " (dry-run)" } else { "" };
        println!(
            "Exported {} training record(s){} -> {}",
            report.exported_records, mode, report.output_path
        );
        println!(
            "Skipped: failed_qa={}, placeholder_leak={}, no_tool_calls={} | redactions_applied={}",
            report.skipped_failed_qa,
            report.skipped_placeholder_leak,
            report.skipped_no_tool_calls,
            report.redactions_applied
        );
    }
    Ok(())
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

#[derive(Debug, serde::Serialize)]
struct LlmRoutesReport {
    gateway_enabled: bool,
    primary_route: Option<String>,
    fallback_routes: Vec<String>,
    fallback_on_context_length: bool,
    routes: Vec<llm_gateway::RouteSummary>,
}

fn cmd_llm_routes(paths: &DataPaths, json: bool) -> Result<()> {
    let cfg = load_config(paths)?;
    let gateway = build_gateway(&cfg)?;
    let routes = gateway.describe_routes();
    let primary_route = routes.iter().find(|r| r.is_primary).map(|r| r.id.clone());
    let fallback_routes: Vec<String> = routes
        .iter()
        .filter(|r| !r.is_primary && r.enabled)
        .map(|r| r.id.clone())
        .collect();

    if json {
        let report = LlmRoutesReport {
            gateway_enabled: cfg.gateway.enabled,
            primary_route,
            fallback_routes,
            fallback_on_context_length: cfg.gateway.fallback_on_context_length,
            routes,
        };
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }

    println!(
        "Gateway enabled: {} | Fallback on context length: {}",
        cfg.gateway.enabled, cfg.gateway.fallback_on_context_length
    );
    println!(
        "Primary route:   {}",
        primary_route.as_deref().unwrap_or("(none)")
    );
    println!(
        "Fallback routes: {}",
        if fallback_routes.is_empty() {
            "(none)".to_string()
        } else {
            fallback_routes.join(" -> ")
        }
    );
    println!("\nRoutes ({}):", routes.len());
    for r in &routes {
        let role = if r.is_primary {
            "primary"
        } else if r.enabled {
            "fallback"
        } else {
            "disabled"
        };
        let cache = r
            .cache_read_per_million_usd
            .map(|c| format!(", cache=${c:.3}/1M"))
            .unwrap_or_default();
        println!(
            "  - {} [{}] provider={} model={} pricing=(in=${:.3}/1M, out=${:.3}/1M{})",
            r.id,
            role,
            r.kind,
            r.model,
            r.input_per_million_usd,
            r.output_per_million_usd,
            cache
        );
    }
    Ok(())
}

fn open_kb_runtime(paths: &DataPaths) -> Result<std::sync::Arc<AgentRuntime>> {
    paths.ensure_dirs()?;
    AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions {
            background_warmup: false,
            load_tool_indices: false,
            open_knowledge: true,
            recover_orphaned_active_jobs: false,
        },
    )
}

async fn cmd_kb_index(
    paths: &DataPaths,
    dir: &Path,
    workspace: Option<&str>,
    tag: &str,
) -> Result<()> {
    let rt = open_kb_runtime(paths)?;
    let count = rt.knowledge_index_with_worker(dir, workspace, tag).await?;
    println!("Indexed {count} knowledge chunks from {}", dir.display());
    Ok(())
}

async fn cmd_kb_add_file(
    paths: &DataPaths,
    file: &Path,
    workspace: Option<&str>,
    tag: &str,
) -> Result<()> {
    let rt = open_kb_runtime(paths)?;
    let res = rt.kb_add_file(file, workspace, Some(tag)).await?;
    println!("{}", serde_json::to_string_pretty(&res)?);
    Ok(())
}

fn cmd_kb_add_note(
    paths: &DataPaths,
    workspace: &str,
    title: &str,
    content: Option<&str>,
    content_file: Option<&Path>,
    tag: &str,
    source_kind: &str,
) -> Result<()> {
    let body = match (content, content_file) {
        (Some(text), _) => text.to_string(),
        (None, Some(path)) => fs::read_to_string(path)
            .with_context(|| format!("failed to read content file {}", path.display()))?,
        (None, None) => bail!("Provide either --content or --content-file"),
    };
    let rt = open_kb_runtime(paths)?;
    let doc = rt.kb_add_manual_note(agent_knowledge::ManualKnowledgeInput {
        workspace_id: workspace.to_string(),
        title: title.to_string(),
        content: body,
        tag: tag.to_string(),
        source_kind: source_kind.to_string(),
    })?;
    println!("{}", serde_json::to_string_pretty(&doc)?);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_kb_list(
    paths: &DataPaths,
    workspace: Option<String>,
    status: Option<String>,
    tag: Option<String>,
    source_type: Option<String>,
    query: Option<String>,
    limit: usize,
    offset: usize,
    json_out: bool,
) -> Result<()> {
    let rt = open_kb_runtime(paths)?;
    let page = rt.kb_list_documents(&agent_knowledge::DocumentListFilter {
        workspace_id: workspace,
        status,
        tag,
        source_type,
        query,
        limit,
        offset,
    })?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&page)?);
        return Ok(());
    }
    if page.items.is_empty() {
        println!("No matching knowledge documents.");
        return Ok(());
    }
    println!("Documents ({} of {}):", page.items.len(), page.total);
    for d in &page.items {
        println!(
            "  - {} | ws={} | status={} | tag={} | chunks={} | {}",
            d.id, d.workspace_id, d.index_status, d.tag, d.chunk_count, d.file_name
        );
    }
    Ok(())
}

fn cmd_kb_chunks(paths: &DataPaths, doc_id: &str, json_out: bool) -> Result<()> {
    let rt = open_kb_runtime(paths)?;
    let chunks = rt.kb_get_document_chunks(doc_id)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&chunks)?);
        return Ok(());
    }
    if chunks.is_empty() {
        println!("No chunks found for document `{doc_id}`.");
        return Ok(());
    }
    for c in &chunks {
        println!(
            "[#{} id={} tokens={}] {}",
            c.chunk_index, c.id, c.token_estimate, c.structural_path
        );
        println!("    {}", c.content.lines().next().unwrap_or(""));
    }
    Ok(())
}

fn cmd_kb_search(
    paths: &DataPaths,
    query: &str,
    workspace: Option<&str>,
    tag: Option<&str>,
    source_type: Option<&str>,
    limit: usize,
    json_out: bool,
) -> Result<()> {
    let rt = open_kb_runtime(paths)?;
    let hits = rt.retrieve_rag_citations_filtered(query, workspace, limit, tag, source_type)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&hits)?);
        return Ok(());
    }
    if hits.is_empty() {
        println!("No matching knowledge entries.");
        return Ok(());
    }
    for (idx, h) in hits.iter().enumerate() {
        println!(
            "[{}] {} (rrf={:.4}, fts={:?}, vec={:?})",
            idx + 1,
            h.citation(),
            h.rrf_score,
            h.fts_rank,
            h.vec_rank
        );
        println!("    {}", h.content.lines().next().unwrap_or(""));
    }
    Ok(())
}

fn cmd_kb_delete_doc(paths: &DataPaths, doc_id: &str) -> Result<()> {
    let rt = open_kb_runtime(paths)?;
    let deleted = rt.kb_delete_document(doc_id)?;
    if deleted {
        println!("Deleted document `{doc_id}`.");
    } else {
        println!("Document `{doc_id}` not found.");
    }
    Ok(())
}

fn cmd_kb_health(paths: &DataPaths, json_out: bool) -> Result<()> {
    let rt = open_kb_runtime(paths)?;
    let health = rt.kb_get_health()?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&health)?);
    } else {
        println!(
            "Healthy: {} | Workspaces: {} | Docs: {} (indexed={}, failed={}, pending_cli={}) | Chunks: {} | Vec: {} (orphans={}) | FTS: {} | Embedder: {} ({}d)",
            health.healthy,
            health.total_workspaces,
            health.total_documents,
            health.indexed_documents,
            health.failed_documents,
            health.pending_cli_documents,
            health.total_chunks,
            health.total_vec_rows,
            health.orphan_vec_rows,
            health.total_fts_rows,
            health.embedder_id,
            health.embedder_dim
        );
    }
    Ok(())
}

fn cmd_kb_repair(paths: &DataPaths, json_out: bool) -> Result<()> {
    paths.ensure_dirs()?;
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let kb = KnowledgeStore::new(storage)?;
    let report = kb.repair_kb_index()?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "Repaired KB index | orphan_vecs_removed={} | missing_vecs_rebuilt={} | fts_rebuilt={} | doc_counts_reconciled={}",
            report.orphan_vecs_removed,
            report.missing_vecs_rebuilt,
            report.fts_rebuilt,
            report.doc_counts_reconciled
        );
    }
    Ok(())
}

async fn execute_flow_in_workspace(
    paths: &DataPaths,
    flow: &FlowDefinition,
    input_path: Option<&Path>,
    workspace: &Path,
    prompt_override: Option<&str>,
    llm_mode: LlmMode,
    source: &str,
) -> Result<agent_types::Job> {
    paths.ensure_dirs()?;
    fs::create_dir_all(workspace)?;
    let cfg = load_config(paths)?;
    let storage = Storage::open(&paths.db_path, &paths.snapshots_dir)?;
    let kb = KnowledgeStore::new(storage.clone())?;

    let ws_canon = normalize_absolute_path(workspace)?;
    let input_canon = input_path
        .map(normalize_absolute_path)
        .transpose()?;

    let ws_str = ws_canon.to_string_lossy().to_string();
    let input_str = input_canon
        .as_ref()
        .map(|p| p.to_string_lossy().to_string());
    let user_prompt = prompt_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if let Some(ref inp) = input_canon {
                format!(
                    "Execute flow `{}` on input file `{}` and save outputs in workspace `{}`.",
                    flow.name,
                    inp.display(),
                    ws_canon.display()
                )
            } else {
                format!(
                    "Execute flow `{}` ({}) in workspace `{}`.",
                    flow.name,
                    flow.description,
                    ws_canon.display()
                )
            }
        });
    let llm = build_provider(
        &cfg,
        purpose_for_flow(flow, input_str.as_deref(), &ws_str, &user_prompt),
        Some(llm_mode.as_str()),
    )?;
    let cap_cache = Arc::new(McpCapabilityCache::load_or_new(
        paths.root.join("cache").join("mcp_capabilities.json"),
    ));
    let mcp = Arc::new(
        McpSupervisor::new(
            cfg.mcp.servers.clone(),
            Duration::from_secs(cfg.harness.mcp_call_timeout_secs),
            cfg.harness.max_active_tools,
        )
        .with_capability_cache(cap_cache),
    );

    let rules = load_agent_rules(&paths.root).unwrap_or_else(|_| default_agent_rules());
    let skills = SkillStore::new(paths.skills_dir.clone())
        .list_skills()
        .map(|all| match_skills_for_prompt(&user_prompt, &all, &[], 3))
        .unwrap_or_default();
    let mut harness = Harness::new(storage, kb, Arc::clone(&mcp), llm, paths.clone(), &cfg)
        .with_user_rules(rules)
        .with_active_skills(skills);
    if let Some(reg) = load_optional_tool_registry(paths) {
        harness = harness.with_tool_registry(reg);
    }
    if let Some(sub) = load_optional_subtool_index(paths) {
        harness = harness.with_subtool_index(sub);
    }
    let job = harness.create_job(CreateJobRequest {
        title: flow.name.clone(),
        source: source.to_string(),
        flow: Some(flow.clone()),
        workspace: ws_str,
        input_path: input_str,
        tainted: flow.tainted_input,
        servers: flow.servers.clone(),
        user_prompt,
    })?;

    let res = harness.run_job(&job.id, Some(flow)).await?;
    mcp.shutdown_all().await;
    Ok(res)
}

async fn cmd_run(
    paths: &DataPaths,
    flow_path: &Path,
    input_path: &Path,
    workspace: &Path,
    llm_mode: LlmMode,
) -> Result<()> {
    let flow_raw = fs::read_to_string(flow_path)
        .with_context(|| format!("failed to read flow {}", flow_path.display()))?;
    let flow: FlowDefinition = toml::from_str(flow_raw.strip_prefix('\u{feff}').unwrap_or(&flow_raw))?;
    let res =
        execute_flow_in_workspace(paths, &flow, Some(input_path), workspace, None, llm_mode, "cli")
            .await?;

    println!("Job ID: {}", res.id);
    println!("Status: {}", res.status.as_str());
    println!("Steps: {}", res.step_count);
    if let Some(err) = res.last_error {
        println!("Error: {err}");
    }
    Ok(())
}

async fn cmd_mail_check(paths: &DataPaths, llm_mode: LlmMode) -> Result<()> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions {
            background_warmup: false,
            load_tool_indices: true,
            open_knowledge: true,
            recover_orphaned_active_jobs: false,
        },
    )?;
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
        let total_tokens = j.token_in + j.token_out;
        println!(
            "{} | {:16} | steps={} | tokens={total_tokens} (in={}, out={}) | {}",
            j.id,
            j.status.as_str(),
            j.step_count,
            j.token_in,
            j.token_out,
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
    let total_tokens = job.token_in + job.token_out;
    let compactions =
        agent_runtime::runtime::read_compaction_count_from_trace(&paths.traces_dir, job_id);
    if compactions > 0 {
        println!(
            "Tokens: total={total_tokens} (in={}, out={}) | compactions={compactions}",
            job.token_in, job.token_out
        );
    } else {
        println!(
            "Tokens: total={total_tokens} (in={}, out={})",
            job.token_in, job.token_out
        );
    }
    if let Some(run) = storage.get_swarm_run_by_job(job_id)? {
        let agents = storage.list_swarm_agents(&run.id)?;
        if agents.len() > 1 {
            println!("Agent Tokens ({}):", agents.len());
            for a in agents {
                let a_total = a.token_in + a.token_out;
                println!(
                    "  - {} ({}, {}): total={a_total} (in={}, out={})",
                    a.name,
                    a.agent_key,
                    a.role.as_str(),
                    a.token_in,
                    a.token_out
                );
            }
        }
    }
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
    let cap_cache = Arc::new(McpCapabilityCache::load_or_new(
        paths.root.join("cache").join("mcp_capabilities.json"),
    ));
    let mcp = Arc::new(
        McpSupervisor::new(
            cfg.mcp.servers.clone(),
            Duration::from_secs(cfg.harness.mcp_call_timeout_secs),
            cfg.harness.max_active_tools,
        )
        .with_capability_cache(cap_cache),
    );

    let rules = load_agent_rules(&paths.root).unwrap_or_else(|_| default_agent_rules());
    let job_snapshot = storage.get_job(job_id)?;
    let skills = SkillStore::new(paths.skills_dir.clone())
        .list_skills()
        .map(|all| match_skills_for_prompt(&job_snapshot.title, &all, &[], 3))
        .unwrap_or_default();
    let mut harness = Harness::new(storage, kb, Arc::clone(&mcp), llm, paths.clone(), &cfg)
        .with_user_rules(rules)
        .with_active_skills(skills);
    if let Some(reg) = load_optional_tool_registry(paths) {
        harness = harness.with_tool_registry(reg);
    }
    if let Some(sub) = load_optional_subtool_index(paths) {
        harness = harness.with_subtool_index(sub);
    }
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
    let cap_cache = Arc::new(McpCapabilityCache::load_or_new(
        paths.root.join("cache").join("mcp_capabilities.json"),
    ));
    let mcp = Arc::new(
        McpSupervisor::new(
            cfg.mcp.servers.clone(),
            Duration::from_secs(cfg.harness.mcp_call_timeout_secs),
            cfg.harness.max_active_tools,
        )
        .with_capability_cache(cap_cache),
    );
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
    let cap_cache = Arc::new(McpCapabilityCache::load_or_new(
        paths.root.join("cache").join("mcp_capabilities.json"),
    ));
    let mcp = Arc::new(
        McpSupervisor::new(
            cfg.mcp.servers.clone(),
            Duration::from_secs(cfg.harness.mcp_call_timeout_secs),
            cfg.harness.max_active_tools,
        )
        .with_capability_cache(cap_cache),
    );
    let harness = Harness::new(storage, kb, mcp, llm, paths.clone(), &cfg);
    let restored = harness.rollback_job(job_id)?;
    println!(
        "Rolled back job {job_id} ({} files restored/cleaned).",
        restored.len()
    );
    Ok(())
}

async fn cmd_eval(base_paths: &DataPaths, dir: &Path, llm_mode: LlmMode, jobs: usize) -> Result<()> {
    let base_cfg = Arc::new(load_config(base_paths)?);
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

    let total = cases.len();
    let max_jobs = jobs.max(1);
    let sem = Arc::new(tokio::sync::Semaphore::new(max_jobs));
    let mut join_set = tokio::task::JoinSet::new();

    for (idx, c) in cases.into_iter().enumerate() {
        let base_cfg = Arc::clone(&base_cfg);
        let sem = Arc::clone(&sem);
        join_set.spawn(async move {
            let _permit = sem
                .acquire_owned()
                .await
                .map_err(|e| anyhow::anyhow!("eval semaphore closed: {e}"))?;
            let tmp = tempfile::TempDir::new()?;
            let paths = DataPaths::from_root(tmp.path().join("data"));
            paths.ensure_dirs()?;
            let ws = tmp.path().join("ws");
            fs::create_dir_all(&ws)?;
            let ws_canon = normalize_absolute_path(&ws)?;
            let flow_path = Path::new(&c.flow);
            let flow: FlowDefinition = toml::from_str(&fs::read_to_string(flow_path)?)?;

            let input_name = match flow.id.as_str() {
                "cad-qto" => "input.dwg.txt",
                "media-brief-review" => "input.md",
                _ => "input.pdf.txt",
            };
            let input_file = tmp.path().join(input_name);
            fs::write(&input_file, &c.input_content)?;
            let input_canon = normalize_absolute_path(&input_file)?;

            let mut cfg = (*base_cfg).clone();
            if matches!(llm_mode, LlmMode::Scripted) {
                cfg.mcp.servers.clear();
            } else {
                cfg.mcp.servers = default_mcp_servers(&paths.apps_dir);
            }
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
            let kb_dir = if Path::new("samples/kb").exists() {
                PathBuf::from("samples/kb")
            } else {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("..")
                    .join("..")
                    .join("samples")
                    .join("kb")
            };
            if kb_dir.exists() {
                let _ = kb.index_dir(&kb_dir)?;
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
            let rules = load_agent_rules(&paths.root).unwrap_or_else(|_| default_agent_rules());
            let skills = SkillStore::new(paths.skills_dir.clone())
                .list_skills()
                .map(|all| match_skills_for_prompt(&user_prompt, &all, &[], 3))
                .unwrap_or_default();
            let harness = Harness::new(storage, kb, Arc::clone(&mcp), llm, paths, &cfg)
                .with_user_rules(rules)
                .with_active_skills(skills);
            let job = harness.create_job(CreateJobRequest {
                title: c.name.clone(),
                source: "eval".to_string(),
                flow: Some(flow.clone()),
                workspace: ws_canon.to_string_lossy().to_string(),
                input_path: Some(input_canon.to_string_lossy().to_string()),
                tainted: false,
                servers: flow.servers.clone(),
                user_prompt,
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
            Ok::<(usize, String, String, bool, String), anyhow::Error>((
                idx,
                c.id,
                c.name,
                ok,
                res.status.as_str().to_string(),
            ))
        });
    }

    let mut results = Vec::with_capacity(total);
    while let Some(joined) = join_set.join_next().await {
        let item = joined.map_err(|e| anyhow::anyhow!("eval task join error: {e}"))??;
        results.push(item);
    }
    results.sort_by_key(|(idx, _, _, _, _)| *idx);

    let mut passed = 0usize;
    for (_, id, name, ok, status_str) in results {
        if ok {
            passed += 1;
            println!("[PASS] {id} - {name}");
        } else {
            println!("[FAIL] {id} - {name} (status={status_str})");
        }
    }

    println!("Eval summary: {passed}/{total} passed");
    if passed != total {
        bail!("{passed}/{total} eval cases passed");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn cmd_eval_local(
    paths: &DataPaths,
    mode: EvalLocalMode,
    suite: &str,
    provider: Option<&str>,
    json_output: bool,
    output_path: Option<&Path>,
    acef_out: Option<&Path>,
    artifacts_out: Option<&Path>,
) -> Result<()> {
    let resolved_provider = provider
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let bench_mode = match (mode, resolved_provider) {
        (EvalLocalMode::Gateway, _) => eval_suite::BenchmarkMode::Gateway,
        (EvalLocalMode::Offline, Some(route))
            if !route.eq_ignore_ascii_case("offline") && !route.eq_ignore_ascii_case("scripted") =>
        {
            eval_suite::BenchmarkMode::Gateway
        }
        (EvalLocalMode::Offline, _) => eval_suite::BenchmarkMode::Offline,
    };

    let config = eval_suite::LocalBenchmarkConfig {
        mode: bench_mode,
        suite: suite.to_string(),
        provider_route: resolved_provider
            .filter(|r| !r.eq_ignore_ascii_case("offline") && !r.eq_ignore_ascii_case("scripted"))
            .map(str::to_string),
        data_dir: Some(paths.root.clone()),
        prefer_mock_mcp_process: true,
    };

    let acef_export = acef_out.map(|dir| eval_suite::local_benchmark::AcefExportConfig {
        acef_out_dir: dir.to_path_buf(),
        artifacts_out_dir: artifacts_out.map(Path::to_path_buf),
    });

    let (report, acef_summary) =
        eval_suite::local_benchmark::run_local_benchmark_with_acef(config, acef_export)
            .await
            .map_err(|e| anyhow::anyhow!("eval-local failed: {e}"))?;

    let rendered_json = serde_json::to_string_pretty(&report)?;
    if let Some(out_file) = output_path {
        if let Some(parent) = out_file.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).with_context(|| {
                format!(
                    "failed to create parent directory for benchmark output {}",
                    out_file.display()
                )
            })?;
        }
        fs::write(out_file, &rendered_json).with_context(|| {
            format!(
                "failed to write benchmark JSON report to {}",
                out_file.display()
            )
        })?;
    }

    if json_output {
        println!("{rendered_json}");
    } else {
        print!("{}", eval_suite::format_benchmark_table(&report));
        if let Some(out_file) = output_path {
            println!("\nSaved JSON report to: {}", out_file.display());
        }
        if let Some(summary) = acef_summary {
            println!(
                "Exported {} ACEF v2.0 run(s) ({} artifact(s)) to: {}",
                summary.exported_runs,
                summary.exported_artifacts,
                summary.runs_file.display()
            );
        }
    }

    Ok(())
}

async fn cmd_apps_list(paths: &DataPaths) -> Result<()> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions::cli_fast(),
    )?;
    let apps = rt.list_apps().await?;
    println!(
        "{:<16} | {:<16} | {:<12} | {:<10} | {:<10} | Source",
        "App", "Display Name", "Status", "Version", "Latest"
    );
    println!(
        "{:-<16}-+-{:-<16}-+-{:-<12}-+-{:-<10}-+-{:-<10}-+-{:-<24}",
        "", "", "", "", "", ""
    );
    for a in apps {
        let ver = a.version.as_deref().unwrap_or("-");
        let latest = a.latest_version.as_deref().unwrap_or("-");
        let src = match (a.release_source.as_deref(), a.repo.as_deref()) {
            (Some(rs), Some(repo)) if !repo.is_empty() => format!("{} ({rs}: {repo})", a.source),
            (Some(rs), _) => format!("{} ({rs})", a.source),
            (None, Some(repo)) if !repo.is_empty() => format!("{} ({repo})", a.source),
            _ => a.source.clone(),
        };
        println!(
            "{:<16} | {:<16} | {:<12} | {:<10} | {:<10} | {}",
            a.name, a.display_name, a.status, ver, latest, src
        );
    }
    Ok(())
}

async fn cmd_apps_install(paths: &DataPaths, manifest: Option<&str>, app: &str) -> Result<()> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions::cli_fast(),
    )?;
    let dto = rt.install_app(app, manifest).await?;
    let ver = dto.version.as_deref().unwrap_or("-");
    let src = dto.release_source.as_deref().unwrap_or(&dto.source);
    if let Some(ref repo) = dto.repo {
        println!(
            "Installed {} ({}) v{} [source={src}, repo={repo}]",
            dto.display_name, dto.name, ver
        );
    } else {
        println!(
            "Installed {} ({}) v{} [source={src}]",
            dto.display_name, dto.name, ver
        );
    }
    Ok(())
}

async fn cmd_apps_check_updates(paths: &DataPaths) -> Result<()> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions::cli_fast(),
    )?;
    let summary = rt.check_app_updates().await?;
    println!(
        "Checked {} apps at {} (up-to-date={}, available={}, failed={})",
        summary.checked,
        summary.checked_at,
        summary.up_to_date,
        summary.available.len(),
        summary.failed.len()
    );
    for item in &summary.available {
        println!(
            "  [UPDATE] {} ({}): {} -> {} ({}: {})",
            item.display_name,
            item.app,
            item.from_version.as_deref().unwrap_or("-"),
            item.to_version,
            item.source,
            item.repo
        );
    }
    for err in &summary.failed {
        println!("  [ERROR]  {}: {}", err.app, err.error);
    }
    Ok(())
}

async fn cmd_apps_update(paths: &DataPaths, app: Option<&str>) -> Result<()> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions::cli_fast(),
    )?;
    if let Some(app_name) = app {
        let dto = rt.update_app(app_name).await?;
        let ver = dto.version.as_deref().unwrap_or("-");
        let src = dto.release_source.as_deref().unwrap_or(&dto.source);
        if let Some(ref repo) = dto.repo {
            println!(
                "Updated {} ({}) to v{} [source={src}, repo={repo}]",
                dto.display_name, dto.name, ver
            );
        } else {
            println!(
                "Updated {} ({}) to v{} [source={src}]",
                dto.display_name, dto.name, ver
            );
        }
        return Ok(());
    }

    let summary = rt.auto_update_installed_apps().await?;
    println!(
        "Checked {} apps: updated={}, up-to-date={}, failed={}",
        summary.checked,
        summary.updated.len(),
        summary.up_to_date,
        summary.failed.len()
    );
    for item in &summary.updated {
        println!(
            "  [UPDATED] {} ({}): {} -> {} ({}: {})",
            item.display_name,
            item.app,
            item.from_version.as_deref().unwrap_or("-"),
            item.to_version,
            item.source,
            item.repo
        );
    }
    for err in &summary.failed {
        println!("  [ERROR]   {}: {}", err.app, err.error);
    }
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

    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions {
            background_warmup: false,
            load_tool_indices: false,
            open_knowledge: true,
            recover_orphaned_active_jobs: false,
        },
    )?;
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

fn validate_flow_definition(def: &FlowDefinition) -> Result<()> {
    if def.id.trim().is_empty() || def.name.trim().is_empty() {
        bail!("flow id and name must not be empty");
    }
    if def.steps.is_empty() {
        bail!("flow `{}` must contain at least one step", def.id);
    }
    let mut seen_steps = std::collections::HashSet::new();
    for step in &def.steps {
        if step.id.trim().is_empty() {
            bail!("flow `{}` contains a step with an empty id", def.id);
        }
        if !seen_steps.insert(step.id.as_str()) {
            bail!("flow `{}` contains duplicate step id `{}`", def.id, step.id);
        }
    }
    Ok(())
}

fn validate_flow_file(store: &FlowStore, file: &Path) -> Result<(FlowDefinition, bool)> {
    let raw = fs::read_to_string(file)
        .with_context(|| format!("failed to read flow file {}", file.display()))?;
    let is_toml = file
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("toml"));
    if is_toml {
        let raw_clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        let def: FlowDefinition = toml::from_str(raw_clean)
            .with_context(|| format!("failed to parse TOML flow {}", file.display()))?;
        validate_flow_definition(&def)?;
        Ok((def, true))
    } else {
        let graph = store.import_flow(&raw, None)?;
        let compiled = compile_graph(&graph)?;
        Ok((compiled, false))
    }
}

fn cmd_flows_validate(paths: &DataPaths, file: &Path) -> Result<()> {
    let store = FlowStore::new(paths.flows_dir.clone());
    let (compiled, is_toml) = validate_flow_file(&store, file)?;
    let kind = if is_toml { "flow" } else { "DAG" };
    println!(
        "Valid {kind} `{}` ({}): {} steps, servers={:?}",
        compiled.id,
        compiled.name,
        compiled.steps.len(),
        compiled.servers
    );
    Ok(())
}

fn resolve_flow_definition_for_cli(paths: &DataPaths, flow_id: &str) -> Result<FlowDefinition> {
    let store = FlowStore::new(paths.flows_dir.clone());
    if let Some(compiled) = store.get_compiled(flow_id)? {
        return Ok(compiled);
    }
    agent_runtime::get_flow(flow_id).ok_or_else(|| anyhow::anyhow!("flow `{flow_id}` not found"))
}

async fn cmd_flows_run(
    paths: &DataPaths,
    flow_id: &str,
    input: Option<&Path>,
    prompt: Option<&str>,
    workspace: Option<&Path>,
    llm_mode: LlmMode,
) -> Result<()> {
    let res = if let Some(ws) = workspace {
        let flow = resolve_flow_definition_for_cli(paths, flow_id)?;
        execute_flow_in_workspace(paths, &flow, input, ws, prompt, llm_mode, "flow").await?
    } else {
        let rt = AgentRuntime::open_with_options(
            Some(paths.root.clone()),
            RuntimeOpenOptions {
                background_warmup: false,
                load_tool_indices: true,
                open_knowledge: true,
                recover_orphaned_active_jobs: false,
            },
        )?;
        let job_id = rt.start_custom_flow(flow_id, input, prompt, Some(llm_mode.as_str()))?;
        let res = rt.run(&job_id).await?;
        rt.mcp_arc().shutdown_all().await;
        res
    };
    println!("Job ID: {}", res.id);
    println!("Status: {}", res.status.as_str());
    println!("Steps: {}", res.step_count);
    if let Some(err) = res.last_error {
        println!("Error: {err}");
    }
    if res.status == JobStatus::WaitingApproval {
        println!("Pending approval — run: eaa approve {}", res.id);
    }
    Ok(())
}

fn chat_exit_code_for_status(status: JobStatus, allow_pending: bool) -> i32 {
    match status {
        JobStatus::Completed => 0,
        JobStatus::Failed => 1,
        JobStatus::WaitingApproval | JobStatus::AwaitingInput => {
            if allow_pending {
                0
            } else {
                2
            }
        }
        JobStatus::Cancelled | JobStatus::RolledBack => 3,
        _ => 1,
    }
}

fn print_pending_clarification(rt: &AgentRuntime, job_id: &str) {
    if let Ok(Some(clar)) = rt.get_pending_clarification(job_id) {
        println!("\nClarification required (round {}): {}", clar.round_no, clar.reason);
        if let Ok(questions) = clar.parse_questions() {
            for (idx, q) in questions.iter().enumerate() {
                let def_str = q
                    .default
                    .as_ref()
                    .map(|d| format!(" [default: {d}]"))
                    .unwrap_or_default();
                println!("  {}. [{}] {}{def_str}", idx + 1, q.id, q.prompt);
                for opt in &q.options {
                    println!("     - {} ({})", opt.value, opt.label);
                }
            }
        }
    }
    println!("\nReply: eaa reply {job_id} --defaults | --answers '<json>'");
}

#[allow(clippy::too_many_arguments)]
async fn cmd_chat(
    paths: &DataPaths,
    prompt: &str,
    input: Option<&Path>,
    llm_mode: LlmMode,
    allow_pending: bool,
    project: Option<&str>,
    session: Option<&str>,
    auto_defaults: bool,
) -> Result<i32> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions {
            background_warmup: false,
            load_tool_indices: true,
            open_knowledge: true,
            recover_orphaned_active_jobs: false,
        },
    )?;
    let (job_id, _guard) =
        rt.chat_send_with_project(prompt, session, project, input, Some(llm_mode.as_str()))?;
    drop(_guard);
    let mut res = rt.run(&job_id).await?;
    if auto_defaults && res.status == JobStatus::AwaitingInput {
        let _ = rt.submit_clarification(&res.id, None, true, None)?;
        res = rt.run(&res.id).await?;
    }
    rt.mcp_arc().shutdown_all().await;
    let detail = rt.job_detail(&res.id)?;
    println!("Job ID:    {}", res.id);
    println!("Status:    {}", res.status.as_str());
    println!("Workspace: {}", res.workspace);
    println!(
        "Tokens:    {} (in={}, out={})",
        detail.total_tokens, res.token_in, res.token_out
    );
    let msgs: Vec<agent_types::Message> =
        serde_json::from_str(&res.messages_json).unwrap_or_default();
    if let Some(last) = msgs
        .iter()
        .rev()
        .find(|m| m.role == agent_types::MessageRole::Assistant && !m.content.trim().is_empty())
    {
        println!("\n{}", last.content);
    }
    if res.status == JobStatus::WaitingApproval {
        println!("\nPending approval — run: eaa approve {}", res.id);
    } else if res.status == JobStatus::AwaitingInput {
        print_pending_clarification(&rt, &res.id);
    }
    Ok(chat_exit_code_for_status(res.status, allow_pending))
}

async fn cmd_reply(
    paths: &DataPaths,
    job_id: &str,
    defaults: bool,
    answers_raw: Option<&str>,
    text: Option<&str>,
    _llm_mode: LlmMode,
    allow_pending: bool,
) -> Result<i32> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions {
            background_warmup: false,
            load_tool_indices: true,
            open_knowledge: true,
            recover_orphaned_active_jobs: false,
        },
    )?;
    let parsed_answers: Option<serde_json::Value> = match answers_raw {
        Some(raw) => Some(serde_json::from_str(raw)?),
        None => None,
    };
    let _ = rt.submit_clarification(job_id, parsed_answers, defaults, text)?;
    let res = rt.run(job_id).await?;
    rt.mcp_arc().shutdown_all().await;
    println!("Job ID:    {}", res.id);
    println!("Status:    {}", res.status.as_str());
    println!("Workspace: {}", res.workspace);
    if res.status == JobStatus::AwaitingInput {
        print_pending_clarification(&rt, &res.id);
    }
    Ok(chat_exit_code_for_status(res.status, allow_pending))
}

fn cmd_project_create(
    paths: &DataPaths,
    slug: &str,
    name: Option<&str>,
    domain: &str,
) -> Result<()> {
    let rt = AgentRuntime::open_with_options(Some(paths.root.clone()), RuntimeOpenOptions::cli_fast())?;
    let p = rt.create_or_attach_design_project(
        Some(slug),
        name.unwrap_or(slug),
        domain,
        None,
        Some("{}"),
    )?;
    println!("Created project: {} (slug={}, domain={}, root={})", p.id, p.slug, p.domain, p.root_path);
    Ok(())
}

fn cmd_project_list(paths: &DataPaths) -> Result<()> {
    let rt = AgentRuntime::open_with_options(Some(paths.root.clone()), RuntimeOpenOptions::cli_fast())?;
    let projects = rt.list_design_projects()?;
    if projects.is_empty() {
        println!("No design projects.");
        return Ok(());
    }
    for p in projects {
        println!(
            "{} | {} | {} | phase={} | root={}",
            p.id,
            p.slug,
            p.domain,
            p.phase.as_str(),
            p.root_path
        );
    }
    Ok(())
}

fn cmd_project_show(paths: &DataPaths, id: &str) -> Result<()> {
    let rt = AgentRuntime::open_with_options(Some(paths.root.clone()), RuntimeOpenOptions::cli_fast())?;
    let p = rt
        .get_design_project(id)?
        .ok_or_else(|| anyhow::anyhow!("Design project not found: `{id}`"))?;
    println!("{}", serde_json::to_string_pretty(&p)?);
    Ok(())
}

fn cmd_project_revisions(paths: &DataPaths, id: &str) -> Result<()> {
    let rt = AgentRuntime::open_with_options(Some(paths.root.clone()), RuntimeOpenOptions::cli_fast())?;
    let revs = rt.list_project_revisions(id)?;
    if revs.is_empty() {
        println!("No revisions for project `{id}`.");
        return Ok(());
    }
    for r in revs {
        println!(
            "v{:03} | {} | phase={} | {}",
            r.rev_no,
            r.label,
            r.phase.as_str(),
            r.instruction
        );
    }
    Ok(())
}

fn cmd_project_diff(paths: &DataPaths, id: &str, rev_a: i64, rev_b: i64) -> Result<()> {
    let rt = AgentRuntime::open_with_options(Some(paths.root.clone()), RuntimeOpenOptions::cli_fast())?;
    let diff = rt.diff_project_revisions(id, rev_a, rev_b)?;
    println!("{}", serde_json::to_string_pretty(&diff)?);
    Ok(())
}

fn cmd_project_rollback(paths: &DataPaths, id: &str, rev: i64) -> Result<()> {
    let rt = AgentRuntime::open_with_options(Some(paths.root.clone()), RuntimeOpenOptions::cli_fast())?;
    let reverted = rt.rollback_project_revision(id, rev, None, None)?;
    println!(
        "Reverted project `{id}` to v{rev} -> created forward revision v{:03} ({})",
        reverted.rev_no, reverted.label
    );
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

async fn cmd_sync_tools(
    paths: &DataPaths,
    servers: &[String],
    config: Option<&Path>,
    overrides: Option<&Path>,
    output: Option<&Path>,
) -> Result<()> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions::cli_fast(),
    )?;
    let filter = if servers.is_empty() {
        None
    } else {
        Some(servers)
    };
    let report = rt
        .sync_tools_with_options(filter, config, overrides, output)
        .await?;
    rt.mcp_arc().shutdown_all().await;

    if report.servers_synced.is_empty() {
        println!("Synced servers: (none)");
    } else {
        let details: Vec<String> = report
            .server_counts
            .iter()
            .map(|(srv, count)| format!("{srv} ({count})"))
            .collect();
        println!(
            "Synced servers ({}): {}",
            report.servers_synced.len(),
            details.join(", ")
        );
    }
    for (srv, err) in &report.failed_servers {
        println!("Failed server `{srv}`: {err}");
    }
    println!("Tool count: {}", report.total_tools);
    println!("Overrides applied: {}", report.overrides_applied);
    println!(
        "Embedding dim: {} (embedder: {})",
        report.embedding_dim, report.embedder_id
    );
    println!(
        "Index file: {} ({} bytes)",
        report.index_path.display(),
        report.index_size_bytes
    );
    println!("Subtools count: {}", report.subtool_count);
    if let Some(ref sub_path) = report.subtools_index_path {
        let sub_size = std::fs::metadata(sub_path).map(|m| m.len()).unwrap_or(0);
        println!(
            "Subtools index file: {} ({} bytes)",
            sub_path.display(),
            sub_size
        );
    }
    Ok(())
}

fn format_diagnose_routing_output(
    paths: &DataPaths,
    prompt: &str,
    top_k: usize,
    domain: Option<&str>,
    index: Option<&Path>,
    json: bool,
) -> Result<String> {
    let index_path = index
        .map(Path::to_path_buf)
        .unwrap_or_else(|| paths.tools_index_path.clone());
    if !index_path.is_file() {
        bail!(
            "tool index not found at {}. Run `eaa sync-tools` (or `eaa sync-tools --config <apps.toml>`) first.",
            index_path.display()
        );
    }

    let registry = mcp_router::ToolRegistry::load_bincode(&index_path).with_context(|| {
        format!(
            "failed to load tool index at {} (try re-running `eaa sync-tools`)",
            index_path.display()
        )
    })?;

    let parsed_domain = match domain {
        Some(raw) => {
            let parsed = mcp_router::AppDomain::parse_alias(raw).ok_or_else(|| {
                anyhow::anyhow!(
                    "unknown app domain `{raw}` (expected e.g. word, excel/grid, powerpoint/deck, autocad/cad, pdf, fig, photo, vector, film, effect, solid, mail, note)"
                )
            })?;
            Some(parsed)
        }
        None => None,
    };

    let retriever = mcp_router::HybridRetriever::with_default_embedder(Arc::new(registry));
    let mut report = mcp_router::diagnose_routing(&retriever, prompt, parsed_domain, top_k)?;

    let hybrid_report = if paths.db_path.is_file() {
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).with_context(|| {
            format!(
                "failed to open state database at {} for hybrid routing telemetry",
                paths.db_path.display()
            )
        })?;
        build_hybrid_routing_report(&storage)?
    } else {
        mcp_router::HybridRoutingReport::from_rows(Vec::new(), Vec::new())
    };
    report = report.with_hybrid_report(hybrid_report);

    let subtools_dir = index
        .map(|p| p.with_file_name("subtools"))
        .unwrap_or_else(|| paths.subtools_dir());
    let subtools_path = index
        .map(|p| p.with_file_name("subtools_index.bin"))
        .unwrap_or_else(|| paths.subtools_index_path());
    let subtool_report = load_diagnose_subtool_index(&subtools_dir, &subtools_path)?
        .map(|sub_index| mcp_router::diagnose_subtools(&sub_index, prompt, parsed_domain, top_k));

    if json {
        let mut val = serde_json::to_value(&report)?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert(
                "subtools".to_string(),
                serde_json::to_value(&subtool_report)?,
            );
        }
        Ok(format!("{}\n", serde_json::to_string_pretty(&val)?))
    } else {
        let mut out = mcp_router::format_diagnostic_table(&report);
        if let Some(ref sub_report) = subtool_report {
            out.push('\n');
            out.push_str(&mcp_router::format_subtool_diagnostic_table(sub_report));
        } else {
            out.push_str(&format!(
                "\nTier-2 Subtools: (index not found at {} or {}; run `eaa sync-tools` to build it)\n",
                subtools_dir.display(),
                subtools_path.display()
            ));
        }
        Ok(out)
    }
}

fn load_diagnose_subtool_index(
    subtools_dir: &Path,
    subtools_path: &Path,
) -> Result<Option<mcp_router::SubtoolIndex>> {
    if subtools_dir.join("manifest.bin").is_file() {
        match mcp_router::SubtoolIndex::load_sharded(subtools_dir) {
            Ok(idx) => return Ok(Some(idx)),
            Err(err) if subtools_path.is_file() => {
                eprintln!(
                    "Warning: failed to load sharded subtools at {}: {err}; falling back to {}",
                    subtools_dir.display(),
                    subtools_path.display()
                );
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "failed to load sharded subtool index at {} (try re-running `eaa sync-tools`)",
                        subtools_dir.display()
                    )
                });
            }
        }
    }
    if subtools_path.is_file() {
        let idx = mcp_router::SubtoolIndex::load_bincode(subtools_path).with_context(|| {
            format!(
                "failed to load subtool index at {} (try re-running `eaa sync-tools`)",
                subtools_path.display()
            )
        })?;
        return Ok(Some(idx));
    }
    Ok(None)
}

fn build_hybrid_routing_report(storage: &Storage) -> Result<mcp_router::HybridRoutingReport> {
    let installed_apps = storage.list_installed_apps(None)?;
    let app_commands = storage.list_app_commands(None)?;
    let app_mcp_tools = storage.list_app_mcp_tools(None)?;
    let telemetry_aggs = storage.aggregate_routing_telemetry(None, None)?;

    let mut cli_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for cmd in app_commands {
        *cli_counts.entry(cmd.app_name).or_insert(0) += 1;
    }

    let mut mcp_counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for tool in app_mcp_tools {
        *mcp_counts.entry(tool.app_name).or_insert(0) += 1;
    }

    let apps: Vec<mcp_router::AppStatusDiagnostic> = installed_apps
        .into_iter()
        .map(|app| {
            let cli_commands = cli_counts.get(&app.app_name).copied().unwrap_or(0);
            let mcp_tools = mcp_counts.get(&app.app_name).copied().unwrap_or(0);
            mcp_router::AppStatusDiagnostic {
                app_name: app.app_name,
                domain_scope: app.domain,
                status: app.status.as_str().to_string(),
                batch_transport: app.batch_transport,
                cli_commands,
                mcp_tools,
            }
        })
        .collect();

    #[derive(Default)]
    struct DomainAccum {
        cli_calls: u64,
        mcp_calls: u64,
        fallback_calls: u64,
        total_calls: u64,
        weighted_latency_ms: f64,
        est_tokens_saved: u64,
    }

    let mut by_domain: std::collections::BTreeMap<String, DomainAccum> =
        std::collections::BTreeMap::new();
    for agg in telemetry_aggs {
        let calls = u64::try_from(agg.total_calls.max(0)).unwrap_or(0);
        let fallback = u64::try_from(agg.fallback_calls.max(0)).unwrap_or(0);
        let tokens_saved = u64::try_from(agg.total_est_tokens_saved.max(0)).unwrap_or(0);
        let entry = by_domain.entry(agg.domain_scope).or_default();
        let mode = agg.execution_mode.trim().to_ascii_lowercase();
        if mode.starts_with("cli") || mode == "hybrid" {
            entry.cli_calls = entry.cli_calls.saturating_add(calls);
        } else {
            entry.mcp_calls = entry.mcp_calls.saturating_add(calls);
        }
        entry.fallback_calls = entry.fallback_calls.saturating_add(fallback);
        entry.total_calls = entry.total_calls.saturating_add(calls);
        entry.weighted_latency_ms += agg.avg_latency_ms * (calls as f64);
        entry.est_tokens_saved = entry.est_tokens_saved.saturating_add(tokens_saved);
    }

    let domains: Vec<mcp_router::DomainRoutingTelemetryRow> = by_domain
        .into_iter()
        .map(|(domain_scope, acc)| {
            let exec_total = acc.cli_calls.saturating_add(acc.mcp_calls);
            let cli_ratio = if exec_total == 0 {
                0.0
            } else {
                acc.cli_calls as f64 / exec_total as f64
            };
            let avg_latency_ms = if acc.total_calls == 0 {
                0.0
            } else {
                acc.weighted_latency_ms / (acc.total_calls as f64)
            };
            mcp_router::DomainRoutingTelemetryRow {
                domain_scope,
                cli_calls: acc.cli_calls,
                mcp_calls: acc.mcp_calls,
                fallback_calls: acc.fallback_calls,
                cli_ratio,
                avg_latency_ms,
                est_tokens_saved: acc.est_tokens_saved,
            }
        })
        .collect();

    Ok(mcp_router::HybridRoutingReport::from_rows(apps, domains))
}

fn cmd_diagnose_routing(
    paths: &DataPaths,
    prompt: &str,
    top_k: usize,
    domain: Option<&str>,
    index: Option<&Path>,
    json: bool,
) -> Result<()> {
    let rendered = format_diagnose_routing_output(paths, prompt, top_k, domain, index, json)?;
    print!("{rendered}");
    Ok(())
}

fn load_optional_tool_registry(paths: &DataPaths) -> Option<Arc<RwLock<mcp_router::ToolRegistry>>> {
    if !paths.tools_index_path.is_file() {
        return None;
    }
    match mcp_router::ToolRegistry::load_bincode(&paths.tools_index_path) {
        Ok(reg) if !reg.is_empty() => Some(Arc::new(RwLock::new(reg))),
        Ok(_) => None,
        Err(err) => {
            eprintln!(
                "Warning: failed to load {}: {err}",
                paths.tools_index_path.display()
            );
            None
        }
    }
}

fn load_optional_subtool_index(paths: &DataPaths) -> Option<Arc<RwLock<mcp_router::SubtoolIndex>>> {
    let subtools_dir = paths.subtools_dir();
    if subtools_dir.join("manifest.bin").is_file() {
        match mcp_router::SubtoolIndex::load_sharded(&subtools_dir) {
            Ok(idx) if !idx.is_empty() => return Some(Arc::new(RwLock::new(idx))),
            Ok(_) => {}
            Err(err) => {
                eprintln!(
                    "Warning: failed to load sharded subtools {}: {err}",
                    subtools_dir.display()
                );
            }
        }
    }
    let subtools_path = paths.subtools_index_path();
    if !subtools_path.is_file() {
        return None;
    }
    match mcp_router::SubtoolIndex::load_bincode(&subtools_path) {
        Ok(idx) if !idx.is_empty() => Some(Arc::new(RwLock::new(idx))),
        Ok(_) => None,
        Err(err) => {
            eprintln!(
                "Warning: failed to load {}: {err}",
                subtools_path.display()
            );
            None
        }
    }
}

fn cmd_pause(paths: &DataPaths, job_id: &str) -> Result<()> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions::cli_fast(),
    )?;
    let job = rt.pause(job_id)?;
    println!("Job {} -> {}", job.id, job.status.as_str());
    Ok(())
}

async fn cmd_resume(paths: &DataPaths, job_id: &str) -> Result<()> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions {
            background_warmup: false,
            load_tool_indices: true,
            open_knowledge: true,
            recover_orphaned_active_jobs: false,
        },
    )?;
    let job = rt.resume(job_id).await?;
    rt.mcp_arc().shutdown_all().await;
    println!("Job {} -> {}", job.id, job.status.as_str());
    Ok(())
}

fn cmd_cancel(paths: &DataPaths, job_id: &str) -> Result<()> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions::cli_fast(),
    )?;
    let job = rt.cancel(job_id)?;
    println!("Job {} -> {}", job.id, job.status.as_str());
    Ok(())
}

fn cmd_skills_list(paths: &DataPaths) -> Result<()> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions::cli_fast(),
    )?;
    let skills = rt.list_skills()?;
    if skills.is_empty() {
        println!("No skills found.");
        return Ok(());
    }
    for s in skills {
        let fm = &s.frontmatter;
        let state = if fm.enabled { "enabled" } else { "disabled" };
        println!(
            "{:28} | v{:<7} | {:8} | {:9} | {}",
            s.id, fm.version, state, s.source, fm.description
        );
    }
    Ok(())
}

fn cmd_skills_show(paths: &DataPaths, id: &str) -> Result<()> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions::cli_fast(),
    )?;
    let s = rt.get_skill(id)?;
    println!("ID:          {}", s.id);
    println!("Name:        {}", s.frontmatter.name);
    println!("Version:     {}", s.frontmatter.version);
    println!("Enabled:     {}", s.frontmatter.enabled);
    println!("Source:      {}", s.source);
    println!("Path:        {}", s.file_path);
    println!("Tools:       {}", s.frontmatter.allowed_tools.join(", "));
    println!("Tags:        {}", s.frontmatter.tags.join(", "));
    println!("Description: {}", s.frontmatter.description);
    println!("\n{}", s.raw_markdown);
    Ok(())
}

fn cmd_skills_add(paths: &DataPaths, file: &Path) -> Result<()> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions::cli_fast(),
    )?;
    let doc = rt.import_skill_file(file)?;
    println!(
        "Imported skill `{}` (v{}) -> {}",
        doc.id, doc.frontmatter.version, doc.file_path
    );
    Ok(())
}

fn cmd_skills_delete(paths: &DataPaths, id: &str) -> Result<()> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions::cli_fast(),
    )?;
    rt.delete_skill(id)?;
    println!("Deleted skill `{id}`.");
    Ok(())
}

async fn cmd_swarm_run(
    paths: &DataPaths,
    prompt: String,
    input: Option<&Path>,
    max_rework: u32,
    skills: Vec<String>,
    auto_apply_skills: bool,
    llm_mode: LlmMode,
) -> Result<()> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions {
            background_warmup: false,
            load_tool_indices: true,
            open_knowledge: true,
            recover_orphaned_active_jobs: false,
        },
    )?;
    let (run, orchestrator) = rt.create_swarm_run(
        StartSwarmInput {
            prompt,
            conversation_id: None,
            input_path: input.map(|p| p.to_string_lossy().to_string()),
            max_rework_rounds: Some(max_rework),
            skill_hints: if skills.is_empty() {
                None
            } else {
                Some(skills.clone())
            },
            auto_apply_skill_improvements: Some(auto_apply_skills),
        },
        Arc::new(NoopEventSink),
        Some(llm_mode.as_str()),
    )?;

    let detail = llm_gateway::scope_job_id(
        run.job_id.clone(),
        orchestrator.execute_run(&run.id, &skills, auto_apply_skills),
    )
    .await;
    rt.persist_job_model_attribution(&run.job_id);
    let detail = detail?;
    rt.mcp_arc().shutdown_all().await;

    println!("Swarm ID:        {}", detail.run.id);
    println!("Job ID:          {}", detail.run.job_id);
    println!("Status:          {}", detail.run.status.as_str());
    println!("Selected Skills: {}", detail.run.selected_skills.join(", "));
    println!("Rework Rounds:   {}/{}", detail.run.rework_round, detail.run.max_rework_rounds);
    if let Some(score) = detail.run.evaluation_score {
        println!("Eval Score:      {score}/100");
    }
    let total_tokens = detail.run.token_in + detail.run.token_out;
    println!(
        "Total Tokens: {total_tokens} (in={}, out={})",
        detail.run.token_in, detail.run.token_out
    );
    println!("\nAgents ({}):", detail.agents.len());
    for a in &detail.agents {
        let a_total = a.token_in + a.token_out;
        println!(
            "  - {} ({}, {:?}) -> {} [attempt={}] [tokens={a_total} (in={}/out={})]",
            a.name,
            a.agent_key,
            a.role,
            a.status.as_str(),
            a.attempt,
            a.token_in,
            a.token_out
        );
    }
    if !detail.proposals.is_empty() {
        println!("\nSkill Proposals ({}):", detail.proposals.len());
        for p in &detail.proposals {
            println!("  - {} [{} | {}]: {}", p.id, p.skill_name, p.status, p.title);
        }
    }
    if let Some(ref output) = detail.run.final_output {
        println!("\nFinal Output:\n{output}");
    }
    Ok(())
}

fn cmd_swarm_list(paths: &DataPaths) -> Result<()> {
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions::cli_fast(),
    )?;
    let runs = rt.list_swarm_runs()?;
    if runs.is_empty() {
        println!("No swarm runs found.");
        return Ok(());
    }
    for r in runs {
        let score = r
            .evaluation_score
            .map(|s| format!("{s}/100"))
            .unwrap_or_else(|| "-".to_string());
        let total_tokens = r.token_in + r.token_out;
        println!(
            "{} | {:16} | rework={}/{} | score={:<6} | tokens={total_tokens} | {}",
            r.id,
            r.status.as_str(),
            r.rework_round,
            r.max_rework_rounds,
            score,
            r.goal
        );
    }
    Ok(())
}

fn parse_swarm_message_kind(raw: Option<&str>) -> Result<Option<SwarmMessageKind>> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    SwarmMessageKind::parse(&trimmed.to_ascii_lowercase())
        .map(Some)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Unknown swarm message kind '{trimmed}'. Expected one of: plan, skill_selected, \
                 dispatch, progress, tool_call, result, review, evaluation, rework, \
                 skill_proposal, handoff, compact, checkpoint, done, error."
            )
        })
}

fn swarm_msg_layer(msg: &SwarmMessage) -> String {
    if let Some(explicit) = msg
        .metadata
        .as_ref()
        .and_then(|m| m.get("layer"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return explicit.to_ascii_lowercase();
    }
    let from_lower = msg.from_agent.to_ascii_lowercase();
    let to_lower = msg.to_agent.to_ascii_lowercase();
    let meta = msg.metadata.as_ref();
    if from_lower.contains("session")
        || to_lower.contains("session")
        || meta
            .and_then(|m| m.get("sessionTurn"))
            .and_then(serde_json::Value::as_i64)
            .is_some()
    {
        return SwarmBoardLayer::Session.as_str().to_string();
    }
    if from_lower.contains("evaluator")
        || matches!(
            msg.kind,
            SwarmMessageKind::Evaluation | SwarmMessageKind::Review | SwarmMessageKind::Rework
        )
    {
        return SwarmBoardLayer::Evaluator.as_str().to_string();
    }
    if from_lower.contains("wave")
        || to_lower.contains("wave")
        || meta
            .and_then(|m| m.get("waveIndex"))
            .and_then(serde_json::Value::as_i64)
            .is_some()
    {
        return SwarmBoardLayer::Wave.as_str().to_string();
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
        return SwarmBoardLayer::Orchestrator.as_str().to_string();
    }
    if matches!(
        msg.kind,
        SwarmMessageKind::ToolCall | SwarmMessageKind::Progress | SwarmMessageKind::Result
    ) {
        return SwarmBoardLayer::Worker.as_str().to_string();
    }
    SwarmBoardLayer::Orchestrator.as_str().to_string()
}

fn format_swarm_msg_line(m: &SwarmMessage) -> String {
    let layer = swarm_msg_layer(m);
    let mut tags = vec![layer, m.kind.as_str().to_string()];
    if let Some(meta) = m.metadata.as_ref() {
        if let Some(t) = meta.get("sessionTurn").and_then(serde_json::Value::as_i64) {
            tags.push(format!("t={t}"));
        }
        if let Some(r) = meta.get("round").and_then(serde_json::Value::as_i64) {
            tags.push(format!("r={r}"));
        }
        if let Some(w) = meta.get("waveIndex").and_then(serde_json::Value::as_i64) {
            tags.push(format!("w={w}"));
        }
    }
    let first_line = m.content.lines().next().unwrap_or("");
    format!(
        "  #{} [{}] {} -> {}: {}",
        m.id,
        tags.join(" | "),
        m.from_agent,
        m.to_agent,
        first_line
    )
}

#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SwarmBoardSummary {
    total_messages: usize,
    layers: std::collections::BTreeMap<String, usize>,
    rounds: Vec<i64>,
    waves: Vec<i64>,
    session_turns: Vec<i64>,
    handoffs: usize,
    compacts: usize,
    checkpoints: usize,
    reworks: usize,
    errors: usize,
}

fn compute_swarm_board_summary(messages: &[SwarmMessage]) -> SwarmBoardSummary {
    let mut summary = SwarmBoardSummary {
        total_messages: messages.len(),
        ..Default::default()
    };
    let mut rounds = std::collections::BTreeSet::new();
    let mut waves = std::collections::BTreeSet::new();
    let mut turns = std::collections::BTreeSet::new();

    for m in messages {
        let layer = swarm_msg_layer(m);
        *summary.layers.entry(layer).or_insert(0) += 1;
        if let Some(meta) = m.metadata.as_ref() {
            if let Some(r) = meta.get("round").and_then(serde_json::Value::as_i64) {
                rounds.insert(r);
            }
            if let Some(w) = meta.get("waveIndex").and_then(serde_json::Value::as_i64) {
                waves.insert(w);
            }
            if let Some(t) = meta.get("sessionTurn").and_then(serde_json::Value::as_i64) {
                turns.insert(t);
            }
        }
        match m.kind {
            SwarmMessageKind::Handoff => summary.handoffs += 1,
            SwarmMessageKind::Compact => summary.compacts += 1,
            SwarmMessageKind::Checkpoint => summary.checkpoints += 1,
            SwarmMessageKind::Rework => summary.reworks += 1,
            SwarmMessageKind::Error => summary.errors += 1,
            _ => {}
        }
    }

    summary.rounds = rounds.into_iter().collect();
    summary.waves = waves.into_iter().collect();
    summary.session_turns = turns.into_iter().collect();
    summary
}

fn cmd_swarm_show(
    paths: &DataPaths,
    swarm_id: &str,
    layer: Option<&str>,
    kind: Option<&str>,
    round: Option<i64>,
) -> Result<()> {
    let parsed_kind = parse_swarm_message_kind(kind)?;
    let has_filter = layer.is_some_and(|s| !s.trim().is_empty())
        || parsed_kind.is_some()
        || round.is_some();
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions::cli_fast(),
    )?;
    let d = rt.get_swarm_detail(swarm_id)?;
    let messages = if has_filter {
        rt.storage().list_swarm_messages_filtered(
            swarm_id,
            &SwarmBoardFilter {
                layer: layer.map(str::to_string),
                kind: parsed_kind,
                round,
                limit: None,
            },
        )?
    } else {
        d.messages.clone()
    };

    println!("Swarm ID:        {}", d.run.id);
    println!("Job ID:          {}", d.run.job_id);
    println!("Status:          {}", d.run.status.as_str());
    println!("Goal:            {}", d.run.goal);
    println!("Selected Skills: {}", d.run.selected_skills.join(", "));
    println!(
        "Rework Rounds:   {}/{}",
        d.run.rework_round, d.run.max_rework_rounds
    );
    if let Some(score) = d.run.evaluation_score {
        println!("Eval Score:      {score}/100");
    }
    if let Some(ref summary) = d.run.evaluation_summary {
        println!("Eval Summary:    {summary}");
    }
    let total_tokens = d.run.token_in + d.run.token_out;
    println!(
        "Total Tokens: {total_tokens} (in={}, out={})",
        d.run.token_in, d.run.token_out
    );

    println!("\nAgents ({}):", d.agents.len());
    for a in &d.agents {
        let a_total = a.token_in + a.token_out;
        println!(
            "  - {} ({}, {:?}) [{}] attempt={} skills={:?} [tokens={a_total} (in={}/out={})]",
            a.name,
            a.agent_key,
            a.role,
            a.status.as_str(),
            a.attempt,
            a.assigned_skills,
            a.token_in,
            a.token_out
        );
        if let Some(ref err) = a.error {
            println!("    error: {err}");
        }
    }

    if has_filter {
        println!(
            "\nMessages ({} matching / {} total):",
            messages.len(),
            d.messages.len()
        );
    } else {
        println!("\nMessages ({}):", messages.len());
    }
    for m in &messages {
        println!("{}", format_swarm_msg_line(m));
    }

    if !d.proposals.is_empty() {
        println!("\nSkill Proposals ({}):", d.proposals.len());
        for p in &d.proposals {
            println!("  - {} [{} | {}]: {}", p.id, p.skill_name, p.status, p.title);
        }
    }
    Ok(())
}

fn cmd_swarm_board(
    paths: &DataPaths,
    swarm_id: &str,
    layer: Option<&str>,
    kind: Option<&str>,
    round: Option<i64>,
    limit: Option<usize>,
    json: bool,
) -> Result<()> {
    let parsed_kind = parse_swarm_message_kind(kind)?;
    let filter = SwarmBoardFilter {
        layer: layer.map(str::to_string),
        kind: parsed_kind,
        round,
        limit,
    };
    let rt = AgentRuntime::open_with_options(
        Some(paths.root.clone()),
        RuntimeOpenOptions::cli_fast(),
    )?;
    let run = rt.storage().get_swarm_run(swarm_id)?;
    let all_messages = rt.storage().list_swarm_messages(swarm_id)?;
    let summary = compute_swarm_board_summary(&all_messages);
    let filtered = rt
        .storage()
        .list_swarm_messages_filtered(swarm_id, &filter)?;

    if json {
        let payload = serde_json::json!({
            "swarmId": run.id,
            "jobId": run.job_id,
            "status": run.status.as_str(),
            "reworkRound": run.rework_round,
            "maxReworkRounds": run.max_rework_rounds,
            "evaluationScore": run.evaluation_score,
            "summary": summary,
            "filter": filter,
            "messages": filtered,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    let session_count = summary.layers.get("session").copied().unwrap_or(0);
    let orch_count = summary.layers.get("orchestrator").copied().unwrap_or(0);
    let wave_count = summary.layers.get("wave").copied().unwrap_or(0);
    let worker_count = summary.layers.get("worker").copied().unwrap_or(0);
    let eval_count = summary.layers.get("evaluator").copied().unwrap_or(0);
    let latest_round = summary
        .rounds
        .last()
        .map(|r| r.to_string())
        .unwrap_or_else(|| "-".to_string());
    let latest_wave = summary
        .waves
        .last()
        .map(|w| w.to_string())
        .unwrap_or_else(|| "-".to_string());

    println!("Swarm Board:     {}", run.id);
    println!("Job ID:          {}", run.job_id);
    println!("Status:          {}", run.status.as_str());
    println!(
        "Rework Rounds:   {}/{}",
        run.rework_round, run.max_rework_rounds
    );
    if let Some(score) = run.evaluation_score {
        println!("Eval Score:      {score}/100");
    }
    println!(
        "Hierarchy:       Session ({session_count}) -> Round ({} | latest={latest_round}) -> Wave ({} | latest={latest_wave}) -> Worker ({worker_count})",
        summary.rounds.len(),
        summary.waves.len()
    );
    println!(
        "Layers:          session={session_count} orchestrator={orch_count} wave={wave_count} worker={worker_count} evaluator={eval_count}"
    );
    println!(
        "Signals:         handoff={} compact={} checkpoint={} rework={} error={}",
        summary.handoffs, summary.compacts, summary.checkpoints, summary.reworks, summary.errors
    );
    println!(
        "\nMessages ({} matching / {} total):",
        filtered.len(),
        all_messages.len()
    );
    for m in &filtered {
        println!("{}", format_swarm_msg_line(m));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_sync_tools_top_level_and_mcp_subcommands() {
        let top_all = Cli::try_parse_from(["eaa", "sync-tools"]).unwrap();
        match top_all.command {
            Commands::SyncTools {
                servers,
                config,
                overrides,
                output,
            } => {
                assert!(servers.is_empty());
                assert!(config.is_none());
                assert!(overrides.is_none());
                assert!(output.is_none());
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let top_filtered = Cli::try_parse_from([
            "eaa",
            "sync-tools",
            "--server",
            "cad",
            "--server",
            "grid",
            "--config",
            "samples/apps.example.toml",
            "--overrides",
            "samples/tool_overrides.example.toml",
            "--output",
            "custom_index.bin",
        ])
        .unwrap();
        match top_filtered.command {
            Commands::SyncTools {
                servers,
                config,
                overrides,
                output,
            } => {
                assert_eq!(servers, vec!["cad".to_string(), "grid".to_string()]);
                assert_eq!(config, Some(PathBuf::from("samples/apps.example.toml")));
                assert_eq!(
                    overrides,
                    Some(PathBuf::from("samples/tool_overrides.example.toml"))
                );
                assert_eq!(output, Some(PathBuf::from("custom_index.bin")));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let mcp_sub = Cli::try_parse_from([
            "eaa",
            "mcp",
            "sync-tools",
            "--server",
            "word",
            "--config",
            "apps.toml",
            "--overrides",
            "overrides.toml",
            "--output",
            "out.bin",
        ])
        .unwrap();
        match mcp_sub.command {
            Commands::Mcp {
                sub:
                    McpCmd::SyncTools {
                        servers,
                        config,
                        overrides,
                        output,
                    },
            } => {
                assert_eq!(servers, vec!["word".to_string()]);
                assert_eq!(config, Some(PathBuf::from("apps.toml")));
                assert_eq!(overrides, Some(PathBuf::from("overrides.toml")));
                assert_eq!(output, Some(PathBuf::from("out.bin")));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn cli_parses_diagnose_routing_with_defaults_and_flags() {
        let default_diag =
            Cli::try_parse_from(["eaa", "diagnose-routing", "chèn bảng vào báo cáo Word"]).unwrap();
        match default_diag.command {
            Commands::DiagnoseRouting {
                prompt,
                top_k,
                domain,
                index,
                json,
            } => {
                assert_eq!(prompt, "chèn bảng vào báo cáo Word");
                assert_eq!(top_k, 15);
                assert!(domain.is_none());
                assert!(index.is_none());
                assert!(!json);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let full_diag = Cli::try_parse_from([
            "eaa",
            "diagnose-routing",
            "ghi bảng tính doanh thu",
            "--top-k",
            "10",
            "--domain",
            "grid",
            "--index",
            "tmp/tools_index.bin",
            "--json",
        ])
        .unwrap();
        match full_diag.command {
            Commands::DiagnoseRouting {
                prompt,
                top_k,
                domain,
                index,
                json,
            } => {
                assert_eq!(prompt, "ghi bảng tính doanh thu");
                assert_eq!(top_k, 10);
                assert_eq!(domain.as_deref(), Some("grid"));
                assert_eq!(index, Some(PathBuf::from("tmp/tools_index.bin")));
                assert!(json);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn cli_parses_llm_routes_and_gateway_llm_modes() {
        let routes_json = Cli::try_parse_from(["eaa", "llm", "routes", "--json"]).unwrap();
        match routes_json.command {
            Commands::Llm {
                sub: LlmCmd::Routes { json },
            } => assert!(json),
            other => panic!("unexpected command: {other:?}"),
        }

        for (flag, expected) in [
            ("openai", "openai"),
            ("anthropic", "anthropic"),
            ("gemini", "gemini"),
            ("local-bridge", "local_bridge"),
            ("local_bridge", "local_bridge"),
            ("gateway", "gateway"),
        ] {
            let parsed =
                Cli::try_parse_from(["eaa", "chat", "hello", "--llm", flag]).unwrap();
            match parsed.command {
                Commands::Chat { llm, .. } => assert_eq!(llm.as_str(), expected),
                other => panic!("unexpected command: {other:?}"),
            }
        }
    }

    #[test]
    fn chat_exit_code_standardization() {
        assert_eq!(chat_exit_code_for_status(JobStatus::Completed, false), 0);
        assert_eq!(chat_exit_code_for_status(JobStatus::Failed, false), 1);
        assert_eq!(chat_exit_code_for_status(JobStatus::WaitingApproval, false), 2);
        assert_eq!(chat_exit_code_for_status(JobStatus::WaitingApproval, true), 0);
        assert_eq!(chat_exit_code_for_status(JobStatus::AwaitingInput, false), 2);
        assert_eq!(chat_exit_code_for_status(JobStatus::AwaitingInput, true), 0);
        assert_eq!(chat_exit_code_for_status(JobStatus::Cancelled, false), 3);
        assert_eq!(chat_exit_code_for_status(JobStatus::RolledBack, false), 3);

        let parsed = Cli::try_parse_from([
            "eaa",
            "chat",
            "hi",
            "--allow-pending",
            "--project",
            "nha-8x24",
            "--session",
            "conv-1",
            "--auto-defaults",
        ])
        .unwrap();
        match parsed.command {
            Commands::Chat {
                allow_pending,
                project,
                session,
                auto_defaults,
                ..
            } => {
                assert!(allow_pending);
                assert_eq!(project.as_deref(), Some("nha-8x24"));
                assert_eq!(session.as_deref(), Some("conv-1"));
                assert!(auto_defaults);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        match Cli::try_parse_from(["eaa", "reply", "job-1", "--defaults", "--answers", "{}"])
            .unwrap()
            .command
        {
            Commands::Reply {
                job_id,
                defaults,
                answers,
                ..
            } => {
                assert_eq!(job_id, "job-1");
                assert!(defaults);
                assert_eq!(answers.as_deref(), Some("{}"));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        match Cli::try_parse_from(["eaa", "project", "rollback", "nha-8x24", "2"])
            .unwrap()
            .command
        {
            Commands::Project {
                sub: ProjectCmd::Rollback { id, rev },
            } => {
                assert_eq!(id, "nha-8x24");
                assert_eq!(rev, 2);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        match Cli::try_parse_from([
            "eaa",
            "project",
            "create",
            "verify-8x24",
            "--name",
            "Nhà 8x24",
            "--domain",
            "cad.draft",
        ])
        .unwrap()
        .command
        {
            Commands::Project {
                sub: ProjectCmd::Create { slug, name, domain },
            } => {
                assert_eq!(slug, "verify-8x24");
                assert_eq!(name.as_deref(), Some("Nhà 8x24"));
                assert_eq!(domain, "cad.draft");
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn diagnose_routing_output_includes_tier2_subtools_table_and_json() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let embedder = mcp_router::default_embedder();
        let reg = mcp_router::ToolRegistry::bundled_craft_registry_for_servers(
            &["photo"],
            embedder.as_ref(),
        )
        .unwrap();
        reg.save_bincode(&paths.tools_index_path).unwrap();

        let subtools = mcp_router::bundled_craft_subtools_for_servers(&["photo"]).unwrap();
        subtools.save_bincode(&paths.subtools_index_path()).unwrap();

        let text = format_diagnose_routing_output(
            &paths,
            "gaussian blur portrait",
            5,
            Some("photo"),
            None,
            false,
        )
        .unwrap();
        assert!(text.contains("Subtools Query:"));
        assert!(text.contains("Latency:") && text.contains("us"));
        assert!(text.contains("photo__command_run"));

        let json_out = format_diagnose_routing_output(
            &paths,
            "gaussian blur portrait",
            5,
            Some("photo"),
            None,
            true,
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        assert!(parsed["rows"].is_array());
        assert!(parsed["subtools"]["rows"].is_array());
        assert!(!parsed["subtools"]["rows"].as_array().unwrap().is_empty());
        assert!(parsed["subtools"]["latency_us"].as_u64().is_some());
    }

    #[test]
    fn diagnose_routing_custom_index_prefers_sibling_sharded_subtools_dir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let data_paths = DataPaths::from_root(tmp.path().join("data"));
        let custom_dir = tmp.path().join("custom");
        fs::create_dir_all(&custom_dir).unwrap();
        let custom_index = custom_dir.join("tools_index.bin");

        let embedder = mcp_router::default_embedder();
        let reg = mcp_router::ToolRegistry::bundled_craft_registry_for_servers(
            &["word", "photo"],
            embedder.as_ref(),
        )
        .unwrap();
        reg.save_bincode(&custom_index).unwrap();

        // Put `word` in monolithic subtools_index.bin and `photo` in sibling subtools/ shards.
        // diagnose-routing --index <custom_index> must prefer sibling subtools/ (photo).
        let word_sub = mcp_router::bundled_craft_subtools_for_servers(&["word"]).unwrap();
        word_sub
            .save_bincode(&custom_index.with_file_name("subtools_index.bin"))
            .unwrap();
        let photo_sub = mcp_router::bundled_craft_subtools_for_servers(&["photo"]).unwrap();
        photo_sub
            .save_sharded(&custom_index.with_file_name("subtools"))
            .unwrap();

        let json_out = format_diagnose_routing_output(
            &data_paths,
            "gaussian blur portrait",
            5,
            Some("photo"),
            Some(&custom_index),
            true,
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        let rows = parsed["subtools"]["rows"].as_array().unwrap();
        assert!(
            !rows.is_empty(),
            "expected photo hits from sibling subtools/ directory"
        );
        assert_eq!(rows[0]["server_id"], "photo");
        assert_eq!(parsed["subtools"]["index_total_subtools"], 961);

        // Removing sibling subtools/ falls back to subtools_index.bin (`word`).
        fs::remove_dir_all(custom_index.with_file_name("subtools")).unwrap();
        let fallback_json = format_diagnose_routing_output(
            &data_paths,
            "page margins",
            5,
            Some("word"),
            Some(&custom_index),
            true,
        )
        .unwrap();
        let fallback_parsed: serde_json::Value = serde_json::from_str(&fallback_json).unwrap();
        assert_eq!(fallback_parsed["subtools"]["index_total_subtools"], 686);
        assert_eq!(
            fallback_parsed["subtools"]["rows"][0]["server_id"],
            "word"
        );
    }

    #[test]
    fn cli_parses_swarm_board_and_filtered_show() {
        let board = Cli::try_parse_from([
            "eaa", "swarm", "board", "sw-123", "--layer", "worker", "--kind", "handoff",
            "--round", "2", "--limit", "10", "--json",
        ])
        .unwrap();
        match board.command {
            Commands::Swarm {
                sub:
                    SwarmCmd::Board {
                        swarm_id,
                        layer,
                        kind,
                        round,
                        limit,
                        json,
                    },
            } => {
                assert_eq!(swarm_id, "sw-123");
                assert_eq!(layer.as_deref(), Some("worker"));
                assert_eq!(kind.as_deref(), Some("handoff"));
                assert_eq!(round, Some(2));
                assert_eq!(limit, Some(10));
                assert!(json);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let show = Cli::try_parse_from([
            "eaa", "swarm", "show", "sw-123", "--layer", "wave", "--kind", "compact", "--round",
            "1",
        ])
        .unwrap();
        match show.command {
            Commands::Swarm {
                sub:
                    SwarmCmd::Show {
                        swarm_id,
                        layer,
                        kind,
                        round,
                    },
            } => {
                assert_eq!(swarm_id, "sw-123");
                assert_eq!(layer.as_deref(), Some("wave"));
                assert_eq!(kind.as_deref(), Some("compact"));
                assert_eq!(round, Some(1));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        assert!(parse_swarm_message_kind(Some("invalid_kind")).is_err());
        assert_eq!(
            parse_swarm_message_kind(Some("CHECKPOINT")).unwrap(),
            Some(SwarmMessageKind::Checkpoint)
        );
    }

    #[test]
    fn load_optional_subtool_index_prefers_sharded_dir_over_bincode() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();

        let word_sub = mcp_router::bundled_craft_subtools_for_servers(&["word"]).unwrap();
        word_sub.save_bincode(&paths.subtools_index_path()).unwrap();

        let photo_sub = mcp_router::bundled_craft_subtools_for_servers(&["photo"]).unwrap();
        photo_sub.save_sharded(&paths.subtools_dir()).unwrap();

        let loaded = load_optional_subtool_index(&paths).expect("should load subtools");
        let guard = loaded.read().unwrap();
        assert_eq!(guard.len(), 961);
        assert!(guard.shard_for_domain(mcp_router::AppDomain::Photo).is_some());
    }

    #[test]
    fn diagnose_routing_output_includes_hybrid_report_from_storage() {
        use agent_storage::{
            CommandIndexEntry, InstalledApp, InstalledAppStatus, McpToolEntry, NewRoutingTelemetry,
        };

        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();

        let embedder = mcp_router::default_embedder();
        let reg = mcp_router::ToolRegistry::bundled_craft_registry_for_servers(
            &["word"],
            embedder.as_ref(),
        )
        .unwrap();
        reg.save_bincode(&paths.tools_index_path).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let mut word_app = InstalledApp::new("word", "office.document", "hash-word-1");
        word_app.batch_transport = "stdin".to_string();
        word_app.status = InstalledAppStatus::Active;
        storage.upsert_installed_app(&word_app).unwrap();

        let mut grid_app = InstalledApp::new("grid", "office.spreadsheet", "hash-grid-0");
        grid_app.status = InstalledAppStatus::Dormant;
        storage.upsert_installed_app(&grid_app).unwrap();

        let cmd_entry: CommandIndexEntry = serde_json::from_value(serde_json::json!({
            "id": "word:convert",
            "app_name": "word",
            "domain_scope": "office.document",
            "action_group": "convert",
            "command_name": "convert",
            "execution_mode": "cli_direct",
            "summary": "Convert DOCX to PDF",
            "schema_json": null,
            "batch_schema_json": null,
            "updated_at": "2026-12-15T00:00:00Z"
        }))
        .unwrap();
        storage.replace_app_commands("word", &[cmd_entry]).unwrap();

        let mcp_entry: McpToolEntry = serde_json::from_value(serde_json::json!({
            "full_name": "word__read_doc",
            "app_name": "word",
            "tool_name": "read_doc",
            "domain_scope": "office.document",
            "action_group": "inspect",
            "execution_mode": "mcp_stateful",
            "read_only": true,
            "schema_json": null,
            "updated_at": "2026-12-15T00:00:00Z"
        }))
        .unwrap();
        storage.replace_app_mcp_tools("word", &[mcp_entry]).unwrap();

        storage
            .insert_routing_telemetry(&NewRoutingTelemetry {
                ts: None,
                domain_scope: "office.document".to_string(),
                app_name: Some("word".to_string()),
                routing_tier: "tier1_deterministic".to_string(),
                execution_mode: "cli_batch".to_string(),
                used_fallback: false,
                latency_ms: 40,
                est_tokens_saved: 1200,
                success: true,
                error_summary: None,
            })
            .unwrap();
        storage
            .insert_routing_telemetry(&NewRoutingTelemetry {
                ts: None,
                domain_scope: "office.document".to_string(),
                app_name: Some("word".to_string()),
                routing_tier: "tier2_intent_complexity".to_string(),
                execution_mode: "mcp_stateful".to_string(),
                used_fallback: false,
                latency_ms: 100,
                est_tokens_saved: 0,
                success: true,
                error_summary: None,
            })
            .unwrap();

        let text = format_diagnose_routing_output(
            &paths,
            "convert report docx to pdf",
            5,
            Some("word"),
            None,
            false,
        )
        .unwrap();
        assert!(text.contains("Hybrid Routing Diagnostics"));
        assert!(text.contains("office.document"));
        assert!(text.contains("dormant"));
        assert!(text.contains("1200"));

        let json_out = format_diagnose_routing_output(
            &paths,
            "convert report docx to pdf",
            5,
            Some("word"),
            None,
            true,
        )
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        let hybrid = &parsed["hybrid_report"];
        assert_eq!(hybrid["total_cli_calls"], 1);
        assert_eq!(hybrid["total_mcp_calls"], 1);
        assert_eq!(hybrid["total_est_tokens_saved"], 1200);
        assert_eq!(hybrid["apps"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn cli_parses_eval_local_defaults_and_flags() {
        let default_cmd = Cli::try_parse_from(["eaa", "eval-local"]).unwrap();
        match default_cmd.command {
            Commands::EvalLocal {
                mode,
                suite,
                provider,
                json,
                output,
                acef_out,
                artifacts_out,
            } => {
                assert_eq!(mode, EvalLocalMode::Offline);
                assert_eq!(suite, "default");
                assert!(provider.is_none());
                assert!(!json);
                assert!(output.is_none());
                assert!(acef_out.is_none());
                assert!(artifacts_out.is_none());
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let scripted_alias =
            Cli::try_parse_from(["eaa", "eval-local", "--mode", "scripted", "--json"]).unwrap();
        match scripted_alias.command {
            Commands::EvalLocal { mode, json, .. } => {
                assert_eq!(mode, EvalLocalMode::Offline);
                assert!(json);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let full_cmd = Cli::try_parse_from([
            "eaa",
            "eval-local",
            "--mode",
            "gateway",
            "--suite",
            "bfcl",
            "--provider",
            "openai",
            "--json",
            "--output",
            "reports/bench.json",
            "--acef-out",
            "eval-runs",
            "--artifacts-out",
            "eval-artifacts",
        ])
        .unwrap();
        match full_cmd.command {
            Commands::EvalLocal {
                mode,
                suite,
                provider,
                json,
                output,
                acef_out,
                artifacts_out,
            } => {
                assert_eq!(mode, EvalLocalMode::Gateway);
                assert_eq!(suite, "bfcl");
                assert_eq!(provider.as_deref(), Some("openai"));
                assert!(json);
                assert_eq!(output, Some(PathBuf::from("reports/bench.json")));
                assert_eq!(acef_out, Some(PathBuf::from("eval-runs")));
                assert_eq!(artifacts_out, Some(PathBuf::from("eval-artifacts")));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn cli_parses_export_training_data_defaults_and_flags() {
        let default_cmd = Cli::try_parse_from(["eaa", "export-training-data"]).unwrap();
        match default_cmd.command {
            Commands::ExportTrainingData {
                output,
                min_score,
                include_jobs,
                include_swarms,
                limit,
                dry_run,
                json,
            } => {
                assert!(output.is_none());
                assert_eq!(min_score, 75);
                assert!(include_jobs);
                assert!(include_swarms);
                assert!(limit.is_none());
                assert!(!dry_run);
                assert!(!json);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let toggled = Cli::try_parse_from([
            "eaa",
            "export-training-data",
            "--output",
            "out.jsonl",
            "--min-score",
            "85",
            "--include-jobs=false",
            "--include-swarms",
            "--limit",
            "10",
            "--dry-run",
            "--json",
        ])
        .unwrap();
        match toggled.command {
            Commands::ExportTrainingData {
                output,
                min_score,
                include_jobs,
                include_swarms,
                limit,
                dry_run,
                json,
            } => {
                assert_eq!(output, Some(PathBuf::from("out.jsonl")));
                assert_eq!(min_score, 85);
                assert!(!include_jobs);
                assert!(include_swarms);
                assert_eq!(limit, Some(10));
                assert!(dry_run);
                assert!(json);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn cli_supports_version_and_flows_run_workspace_flag() {
        let ver_err = Cli::try_parse_from(["eaa", "--version"]).unwrap_err();
        assert_eq!(ver_err.kind(), clap::error::ErrorKind::DisplayVersion);
        assert!(ver_err.to_string().contains(env!("CARGO_PKG_VERSION")));

        let parsed = Cli::try_parse_from([
            "eaa",
            "flows",
            "run",
            "cad-qto",
            "--workspace",
            "tmp/flow-ws",
            "--llm",
            "scripted",
        ])
        .unwrap();
        match parsed.command {
            Commands::Flows {
                sub:
                    FlowsCmd::Run {
                        flow_id,
                        workspace,
                        llm,
                        ..
                    },
            } => {
                assert_eq!(flow_id, "cad-qto");
                assert_eq!(workspace, Some(PathBuf::from("tmp/flow-ws")));
                assert_eq!(llm.as_str(), "scripted");
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn flows_validate_accepts_toml_json_and_rejects_invalid_specs() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = FlowStore::new(tmp.path().join("flows"));
        let flows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../flows");

        let (cad, is_toml) = validate_flow_file(&store, &flows_dir.join("cad-qto.toml")).unwrap();
        assert!(is_toml);
        assert_eq!(cad.id, "cad-qto");
        assert!(!cad.steps.is_empty());

        let (vfx, is_toml) =
            validate_flow_file(&store, &flows_dir.join("video-vfx-pipeline.toml")).unwrap();
        assert!(is_toml);
        assert_eq!(vfx.id, "video-vfx-pipeline");
        assert_eq!(vfx.steps.len(), 3);

        // JSON FlowGraph path still validates via DAG compiler
        let graph = agent_flows::default_doc_to_deck_graph();
        let json_path = tmp.path().join("doc-to-deck.json");
        fs::write(&json_path, serde_json::to_string_pretty(&graph).unwrap()).unwrap();
        let (compiled, is_toml) = validate_flow_file(&store, &json_path).unwrap();
        assert!(!is_toml);
        assert_eq!(compiled.id, "doc-to-deck");

        // Reject TOML with duplicate step IDs
        let dup_toml = tmp.path().join("dup.toml");
        fs::write(
            &dup_toml,
            r#"
id = "dup"
name = "Dup"
description = "bad"
servers = ["word"]
[[steps]]
id = "s1"
description = "first"
server = "word"
[[steps]]
id = "s1"
description = "second"
server = "word"
"#,
        )
        .unwrap();
        assert!(validate_flow_file(&store, &dup_toml).is_err());
    }

    #[test]
    fn cli_parses_and_runs_knowledge_repair() {
        let default_cmd = Cli::try_parse_from(["eaa", "knowledge", "repair"]).unwrap();
        match default_cmd.command {
            Commands::Knowledge {
                sub: KnowledgeCmd::Repair { json },
            } => assert!(!json),
            other => panic!("unexpected command: {other:?}"),
        }

        let json_cmd = Cli::try_parse_from(["eaa", "knowledge", "repair", "--json"]).unwrap();
        match json_cmd.command {
            Commands::Knowledge {
                sub: KnowledgeCmd::Repair { json },
            } => assert!(json),
            other => panic!("unexpected command: {other:?}"),
        }

        // End-to-end: delete a chunks_vec row, verify unhealthy, run cmd_kb_repair, verify healthy
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();
        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb = KnowledgeStore::new(storage).unwrap();
        let doc = kb
            .add_manual_knowledge(&agent_knowledge::ManualKnowledgeInput {
                workspace_id: "default".to_string(),
                title: "Repair Smoke Note".to_string(),
                content: "Quy trình kiểm tra dữ liệu bảng đơn giá vật liệu xây dựng.".to_string(),
                tag: "SOP".to_string(),
                source_kind: "manual_note".to_string(),
            })
            .unwrap();
        let chunks = kb.list_document_chunks(&doc.id).unwrap();
        assert_eq!(chunks.len(), 1);
        let chunk_id = chunks[0].id;
        kb.with_conn(|conn| {
            conn.execute(
                "DELETE FROM chunks_vec WHERE chunk_id = ?1",
                [chunk_id],
            )?;
            Ok(())
        })
        .unwrap();

        let before = kb.get_kb_health().unwrap();
        assert!(!before.healthy);
        assert_eq!(before.total_vec_rows, 0);
        assert_eq!(before.total_chunks, 1);

        drop(kb);
        cmd_kb_repair(&paths, true).unwrap();

        let storage2 = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let kb2 = KnowledgeStore::new(storage2).unwrap();
        let after = kb2.get_kb_health().unwrap();
        assert!(after.healthy, "expected healthy KB after CLI repair: {after:?}");
        assert_eq!(after.total_vec_rows, after.total_chunks);
        assert_eq!(after.total_vec_rows, 1);
    }

    #[test]
    fn read_only_cli_commands_never_recover_active_executing_job() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = DataPaths::from_root(tmp.path().join("data"));
        paths.ensure_dirs().unwrap();

        let rt = AgentRuntime::open_with_options(
            Some(paths.root.clone()),
            RuntimeOpenOptions::cli_fast(),
        )
        .unwrap();

        let job_id = "job-executing-readonly-check";
        let job: agent_types::Job = serde_json::from_value(serde_json::json!({
            "id": job_id,
            "title": "Active Executing Job",
            "source": "chat",
            "flow_id": null,
            "workspace": tmp.path().to_string_lossy().to_string(),
            "input_path": null,
            "status": "executing",
            "tainted": false,
            "messages_json": "[]",
            "active_servers_json": "[]",
            "step_count": 1,
            "verify_attempts": 0,
            "token_in": 0,
            "token_out": 0,
            "cost_usd": 0.0,
            "last_error": null,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        assert_eq!(job.status, JobStatus::Executing);
        rt.storage().create_job(&job).unwrap();

        let proj = rt
            .create_or_attach_design_project(
                Some("readonly-proj"),
                "Readonly Project",
                "cad.house",
                Some("Initial brief"),
                Some(r#"{"floors":[]}"#),
            )
            .unwrap();

        let scratch_dxf = tmp.path().join("plan.dxf");
        fs::write(&scratch_dxf, "DXF-V1").unwrap();
        let v1 = rt
            .snapshot_project_revision(
                &proj.slug,
                "v1-init",
                agent_types::DesignProjectPhase::Detail2d,
                "draw floor 1 and 2",
                r#"{"floors":[{"name":"Floor 1"}],"stairs":[{"id":"main","side":"right"}]}"#,
                &[scratch_dxf.clone()],
                None,
                None,
            )
            .unwrap();
        assert_eq!(v1.rev_no, 1);

        fs::write(&scratch_dxf, "DXF-V2").unwrap();
        let v2 = rt
            .snapshot_project_revision(
                &proj.slug,
                "v2-move-stair",
                agent_types::DesignProjectPhase::Iterating,
                "move stair left",
                r#"{"floors":[{"name":"Floor 1"}],"stairs":[{"id":"main","side":"left"}]}"#,
                &[scratch_dxf],
                None,
                None,
            )
            .unwrap();
        assert_eq!(v2.rev_no, 2);
        drop(rt);

        cmd_jobs(&paths).unwrap();
        cmd_show(&paths, job_id).unwrap();
        cmd_project_list(&paths).unwrap();
        cmd_project_show(&paths, &proj.slug).unwrap();
        cmd_project_revisions(&paths, &proj.slug).unwrap();
        cmd_project_diff(&paths, &proj.slug, 1, 2).unwrap();

        let storage = Storage::open(&paths.db_path, &paths.snapshots_dir).unwrap();
        let preserved = storage.get_job(job_id).unwrap();
        assert_eq!(
            preserved.status,
            JobStatus::Executing,
            "read-only CLI commands must never mark an Executing job as Failed"
        );
        assert!(preserved.last_error.is_none());
    }
}
