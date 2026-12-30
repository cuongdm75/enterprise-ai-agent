pub mod agent_rules;
pub mod app_discovery;
pub mod apps_config;
pub mod artifacts;
pub mod cli_executor;
pub mod config;
pub mod flows;
pub mod hierarchical_router;
pub mod intent;
pub mod introspection;
pub mod knowledge_service;
pub mod llm;
pub mod local_readiness;
pub mod mail;
pub mod optimization_pack;
pub mod paths;
pub mod research_service;
pub mod role_templates;
pub mod roles;
pub mod runtime;
pub mod self_tuning;
pub mod training_export;

pub use agent_harness::skills::{
    SkillStore, format_active_skills_prompt, format_skills_catalog, match_skills_for_prompt,
    parse_skill_markdown, render_skill_markdown,
};
pub use agent_harness::swarm::{
    CreateSwarmRequest, EvaluationOutcome, NoopEventSink, ReworkDirective, SwarmEventSink,
    SwarmOrchestrator,
};
pub use agent_storage::{
    FrictionSignalKind, NewRoutingProposal, RoutingProposal, RoutingProposalStatus,
};
pub use self_tuning::{
    ApplyImprovementReport, DEFAULT_SUGGESTION_CONFIDENCE_THRESHOLD, OverrideSnapshotMeta,
    RevertImprovementReport, SelfTuningEngine,
};
pub use training_export::{
    Anonymizer, TrainingExportOptions, TrainingExportReport, TrainingRecord,
    TrainingRecordMetadata, anonymize_training_text, anonymize_training_value,
    contains_placeholder_leak, export_training_data_from_storage,
};
pub use optimization_pack::{
    ExportOptimizationPackReport, ExportPackOptions, ImportOptimizationPackReport,
    PreviewOptimizationPackReport,
};
pub use mcp_router::{
    EmbedderCompatibility, MergeMode, OptimizationPackDiff, OptimizationPackManifest,
    ToolDiffKind, ToolOverrideDiffItem,
};
pub use agent_rules::{
    default_agent_rules, delete_agent_rule, format_rules_for_servers, load_agent_rules,
    reset_agent_rules, save_agent_rules,
};
pub use apps_config::AppsSyncConfig;
pub use artifacts::{
    ArtifactDto, ArtifactPreviewDto, classify_artifact, collect_job_artifacts,
    export_markdown_to_docx, read_artifact_preview, reveal_in_file_manager,
};
pub use config::{
    effective_workspaces_dir, load_config, repair_mcp_servers, repair_mcp_servers_with_policy,
    repair_mcp_servers_with_workspace, save_config,
};
pub use flows::{builtin_flows, get_flow};
pub use intent::{
    BUILTIN_WORKSPACE_SERVER, CadIntentScope, DecomposedStep, RequestMode, RequestPlan,
    classify_cad_intent_scope, decompose_user_request, effective_max_steps_for_intent,
    effective_tool_cap_for_intent, route_chat_servers, route_chat_servers_with_input,
    should_suggest_swarm,
};
pub use llm::{
    ProviderPurpose, VisionStatusDto, build_gateway, build_gateway_with_options,
    build_gateway_with_override, build_gateway_with_web_transport, build_model_pool,
    build_model_pool_with_options, build_model_pool_with_web_transport, build_provider,
    build_provider_for_model_name, build_provider_for_model_name_with_options,
    build_provider_for_model_name_with_web_transport, build_provider_for_profile,
    build_provider_for_profile_with_options, build_provider_for_profile_with_web_transport,
    build_provider_with_options, build_vision_provider, build_vision_provider_with_options,
    build_vision_provider_with_web_transport, check_vision_status, latest_served_route_for,
    latest_served_route_for_job, ping_llm, ping_llm_with_web_transport, purpose_for_flow,
    reset_gateway_route_circuit, resolve_ollama_api_key, resolve_provider_api_key,
};
pub use local_readiness::{
    DEFAULT_LLAMACPP_URL, DEFAULT_LOCAL_PROBE_TIMEOUT_MS, DEFAULT_OLLAMA_URL, DEFAULT_VLLM_URL,
    GpuInfo, GpuVendor, HardwareProfile, LocalModelInfo, LocalReadinessPreset,
    LocalReadinessProbeOptions, LocalReadinessReport, LocalRuntimeEndpointStatus,
    LocalRuntimeKind, LocalRuntimeStatusKind, MIN_NUM_CTX_AGENT_LOOP, MIN_NUM_CTX_SWARM,
    NumCtxWarning, WEB_LLM_READY_NOTE_VI, build_num_ctx_warnings, detect_hardware_profile,
    is_local_loopback_url, is_local_model_active, is_web_llm_active,
    probe_local_readiness_with_options, recommend_preset,
};
pub use mail::{MailMessage, format_mail_prompt, parse_inbox_messages};
pub use paths::{default_mcp_servers, resolve_data_dir, resolve_mock_craft_mcp};
pub use research_service::{
    RESEARCH_APP_NAME, RESEARCH_DOMAIN_SCOPE, ResearchProviderDto, ResearchService,
    SaveResearchProviderInput, WebReadUrlDocumentDto, WebReadUrlErrorDto, WebReadUrlsResultDto,
    build_search_router, build_search_router_with_browser, ensure_research_app_registered,
};
pub use role_templates::{KbTemplate, templates_for_role};
pub use roles::{
    CRAFT_APPS, HEAVY_APPS, RolePack, app_call_timeout_secs, app_display_name, is_craft_app,
    is_heavy_app, role_packs,
};
pub use app_discovery::{
    APP_INDEX_EVENT_CHANNEL_CAPACITY, AppDiscoveryConfig, AppDiscoveryWatcher,
    AppDiscoveryWatcherHandle, AppIndexUpdatedEvent, CraftAppDescriptor, DiscoveryScanReport,
    KNOWN_CRAFT_CLI_APPS, app_descriptor_from_binary_path, compute_binary_version_hash,
    craft_app_descriptor, discover_highest_semver_cli, invalidate_routing_cache_for_apps,
};
pub use cli_executor::{
    ActionableCliError, CliExecutionRequest, CliExecutionResult, CliExecutor, CliPayloadStrategy,
    CliPoolKind, DEFAULT_CLI_EXEC_TIMEOUT, DEFAULT_CPU_POOL_PERMITS, DEFAULT_IO_POOL_PERMITS,
    FileDeltaEntry, PostExecDiffSummary, default_pool_for_app, parse_actionable_stderr,
    requires_isolated_cwd, resolve_spawn_working_dir,
};
pub use hierarchical_router::{
    HierarchicalRouter, RoutingDecision, RoutingTier, TaskComplexity, estimated_cli_tokens_saved,
};
pub use introspection::{
    AppIntrospectionReport, BatchTransport, IntrospectedCliCommand, IntrospectionEngine,
    IntrospectionSyncReport, classify_batch_transport, classify_command_execution_mode,
    classify_mcp_tool_execution_mode, parse_commands_json, parse_help_subcommands,
    parse_pdf_tools_json, parse_plain_text_commands,
};
pub use knowledge_service::{
    KB_INDEXING_UPDATED_EVENT, KbAddWatchFolderResponse, KbBackupResponse, KbExportResponse,
    KbIndexingProgressDto, KbIndexingQueueItemDto, KbIndexingUpdatedEvent, KbMergeResponse,
    KbRestoreResponse, KbWorkspaceProgressDto, build_indexing_progress, build_workspace_progress,
    count_supported_files, default_manual_backup_path, default_workspace_name_for_folder,
    validate_restore_confirmed, workspace_id_for_folder,
};
pub use runtime::{
    AgentRuntime, AppStatusDto, AppUpdateErrorDto, AppUpdateItemDto, AppUpdateSummaryDto,
    BusinessMcpDto, BusinessMcpToolDto, ConversationSummaryDto, JobDetailDto, JobRunGuard,
    KeychainSecretResolver, PreviewImageDto, RuntimeOpenOptions, SaveBusinessMcpInput,
    SyncToolsReport,
};
