pub mod commands;
pub mod desktop_v2;
pub mod hidden_browser;
pub mod kb_commands;
pub mod research_commands;
pub mod self_updater;
pub mod state;
pub mod web_transport;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agent_runtime::{AgentRuntime, KB_INDEXING_UPDATED_EVENT, KbIndexingUpdatedEvent};
use commands::{
    AppsUpdateEvent, apply_skill_proposal, approve_job, assign_task, cancel_job, cancel_swarm,
    chat_send, check_app_updates, check_mail, check_vision_status, complete_setup,
    convert_job_to_flow, delete_business_mcp, delete_conversation, delete_flow, delete_skill,
    dismiss_skill_proposal, edit_artifact_with_eaa, export_flow, export_markdown_to_docx, get_flow,
    get_job_detail,
    get_settings, get_setup_state, get_skill, get_swarm_by_job, get_swarm_detail, import_flow,
    import_skill_file, install_app, knowledge_index, knowledge_index_tagged, knowledge_search,
    knowledge_search_tagged, launch_craft_app, list_agent_rules, list_apps, list_business_mcps,
    list_conversations, list_flows, list_job_artifacts, list_jobs, list_roles,
    list_skill_proposals, list_skills, list_swarm_runs, llm_ping, open_file_in_craft, pause_job,
    read_artifact_preview, reject_job, rename_conversation, reset_agent_rules,
    reset_default_skills, resume_job, retry_job, reveal_artifact_in_folder, rollback_job,
    save_agent_rules, save_business_mcp, save_flow, save_settings, save_skill, set_tool_policy,
    spawn_job_run, start_flow, start_flow1, start_swarm, test_business_mcp, uninstall_app,
    update_all_apps, update_app, update_skill_proposal, write_flow_export_file,
};
use desktop_v2::{
    approve_destructive_action, approve_improvement_proposal, diagnose_tool_routing,
    export_optimization_pack, get_llm_gateway_status, get_session_history,
    import_optimization_pack, inspect_mcp_processes, list_improvement_proposals, list_synced_tools,
    list_task_checkpoints, preview_optimization_pack, probe_local_readiness,
    reject_improvement_proposal, resume_task_checkpoint, revert_last_improvement, rollback_snapshot,
    send_message, switch_llm_route, sync_mcp_tools,
};
use hidden_browser::{TauriHiddenBrowserBackend, on_research_browser_snapshot};
use kb_commands::{
    kb_add_file, kb_add_manual_note, kb_add_watch_folder, kb_backup_db, kb_delete_chunk,
    kb_delete_document, kb_export_workspace, kb_get_document_chunks, kb_get_health,
    kb_get_indexing_progress, kb_hybrid_search, kb_list_documents, kb_list_workspaces,
    kb_merge_bundle, kb_purge_expired_research, kb_reindex_document, kb_remove_watch_folder,
    kb_rename_workspace, kb_repair_index, kb_restore_db, kb_retry_failed, kb_save_research_source,
    kb_update_chunk, kb_update_document_content, kb_update_document_metadata,
};
use research_commands::{
    research_deep_research, research_list_providers, research_save_provider,
    research_web_read_urls, research_web_search,
};
use self_updater::{
    EaaSelfUpdater, eaa_check_for_updates, eaa_dismiss_update_version, eaa_download_update,
    eaa_get_update_settings, eaa_get_update_status, eaa_install_update, eaa_save_update_settings,
};
use state::{
    APP_INDEX_UPDATED_EVENT, AppIndexUpdatedDto, AppState, LLM_ROUTE_FALLBACK_EVENT,
};
use tauri::{Emitter, Manager};
use web_transport::{
    TauriWebSessionTransport, complete_web_login_manually, disconnect_web_provider,
    discover_web_provider_models, get_all_web_providers_status, on_web_bridge_event,
    on_web_stream_chunk, open_web_login_window, recover_web_provider_session,
    select_web_provider_model, web_bridge_plugin,
};

/// Default window label created from `tauri.conf.json`.
pub const MAIN_WINDOW_LABEL: &str = "main";

/// Tracks whether the application has begun shutting down so secondary hidden WebView
/// windows (e.g. `web-gemini`) stop preventing close and background pre-warm tasks exit early.
#[derive(Debug, Default)]
pub struct AppShutdownState {
    quitting: AtomicBool,
}

impl AppShutdownState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_quitting(&self) -> bool {
        self.quitting.load(Ordering::Acquire)
    }

    /// Marks the app as quitting and returns `true` only on the first call.
    pub fn begin_quit(&self) -> bool {
        !self.quitting.swap(true, Ordering::AcqRel)
    }
}

fn begin_app_shutdown(app_handle: &tauri::AppHandle, shutdown: &AppShutdownState) -> bool {
    if !shutdown.begin_quit() {
        return false;
    }
    tracing::info!("application shutdown requested; destroying secondary WebView windows");
    for (label, win) in app_handle.webview_windows() {
        if label != MAIN_WINDOW_LABEL
            && let Err(err) = win.destroy()
        {
            tracing::debug!(
                window = %label,
                error = %err,
                "failed to destroy secondary WebView window during shutdown"
            );
        }
    }
    true
}

/// Resolves an optional isolated data directory override for the desktop app.
/// Precedence: `--data-dir <path>` / `--data-dir=<path>` CLI flag, then `EAA_DATA_DIR` env var.
/// Blank or whitespace-only values are ignored.
pub fn resolve_desktop_data_dir(
    args: &[String],
    env_val: Option<&str>,
) -> Option<std::path::PathBuf> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--data-dir" {
            if let Some(val) = iter.next() {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Some(std::path::PathBuf::from(trimmed));
                }
            }
        } else if let Some(val) = arg.strip_prefix("--data-dir=") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(std::path::PathBuf::from(trimmed));
            }
        }
    }
    env_val
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    let cli_args: Vec<String> = std::env::args().collect();
    let env_data_dir = std::env::var("EAA_DATA_DIR").ok();
    let data_dir_override =
        resolve_desktop_data_dir(cli_args.get(1..).unwrap_or(&[]), env_data_dir.as_deref());
    if let Some(ref dir) = data_dir_override {
        tracing::info!(data_dir = %dir.display(), "using isolated data directory override");
    }

    let runtime = match AgentRuntime::open(data_dir_override) {
        Ok(rt) => rt,
        Err(err) => {
            tracing::error!(error = %err, "failed to initialize AgentRuntime");
            eprintln!("failed to initialize AgentRuntime: {err}");
            return;
        }
    };
    let app_state = Arc::new(AppState::new(Arc::clone(&runtime)));
    let self_updater = Arc::new(EaaSelfUpdater::new());
    let self_updater_setup = Arc::clone(&self_updater);
    let shutdown_state = Arc::new(AppShutdownState::new());

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(web_bridge_plugin())
        .manage(Arc::clone(&runtime))
        .manage(Arc::clone(&app_state))
        .manage(Arc::clone(&self_updater))
        .manage(Arc::clone(&shutdown_state))
        .setup(move |app| {
            let web_transport = Arc::new(TauriWebSessionTransport::new(
                app.handle().clone(),
                Arc::clone(&runtime),
            ));
            let web_transport_dyn: Arc<dyn llm_gateway::WebSessionTransport> =
                Arc::clone(&web_transport) as Arc<dyn llm_gateway::WebSessionTransport>;
            runtime.set_web_transport(web_transport_dyn);
            app.manage(Arc::clone(&web_transport));

            // Forward LLM route fallback events visibly to the desktop UI for both chat & swarm.
            let app_handle_fallback = app.handle().clone();
            let mut fallback_rx = runtime.subscribe_route_fallbacks();
            tauri::async_runtime::spawn(async move {
                loop {
                    match fallback_rx.recv().await {
                        Ok(ev) => {
                            let _ = app_handle_fallback.emit(LLM_ROUTE_FALLBACK_EVENT, &ev);
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(skipped, "llm-route-fallback receiver lagged");
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });

            let hidden_browser = Arc::new(TauriHiddenBrowserBackend::new(
                app.handle().clone(),
                runtime.paths().root.clone(),
            ));
            runtime.set_research_browser_backend(
                Arc::clone(&hidden_browser) as Arc<dyn research_agent::HiddenBrowserBackend>,
            );
            app.manage(hidden_browser);

            let app_handle = app.handle().clone();
            let rt_poll = Arc::clone(&runtime);
            tauri::async_runtime::spawn(async move {
                loop {
                    let cfg = rt_poll.config_snapshot();
                    let secs = cfg.mail.poll_secs;
                    if secs == 0 {
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        continue;
                    }
                    tokio::time::sleep(Duration::from_secs(secs)).await;
                    let cfg_after = rt_poll.config_snapshot();
                    if !cfg_after.setup.completed
                        || cfg_after.mail.poll_secs == 0
                        || !cfg_after.mcp.servers.contains_key("mail")
                    {
                        continue;
                    }
                    if let Ok(new_ids) = rt_poll.check_inbox().await {
                        for jid in new_ids {
                            spawn_job_run(app_handle.clone(), Arc::clone(&rt_poll), jid);
                        }
                    }
                }
            });
            let app_handle2 = app.handle().clone();
            let rt_triggers = Arc::clone(&runtime);
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    let cfg = rt_triggers.config_snapshot();
                    if !cfg.setup.completed {
                        continue;
                    }
                    if let Ok(new_ids) = rt_triggers.tick_flow_triggers() {
                        for jid in new_ids {
                            spawn_job_run(app_handle2.clone(), Arc::clone(&rt_triggers), jid);
                        }
                    }
                }
            });
            let app_handle_updates = app.handle().clone();
            let rt_updates = Arc::clone(&runtime);
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let _ = app_handle_updates.emit(
                    "apps-update-status",
                    AppsUpdateEvent {
                        phase: "checking".to_string(),
                        summary: None,
                        error: None,
                    },
                );
                let cfg = rt_updates.config_snapshot();
                let res = if cfg.craft.auto_update_on_startup {
                    rt_updates.auto_update_installed_apps().await
                } else {
                    rt_updates.check_app_updates().await
                };
                match res {
                    Ok(summary) => {
                        let _ = app_handle_updates.emit(
                            "apps-update-status",
                            AppsUpdateEvent {
                                phase: "completed".to_string(),
                                summary: Some(summary),
                                error: None,
                            },
                        );
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "startup Craft Apps update check failed");
                        let _ = app_handle_updates.emit(
                            "apps-update-status",
                            AppsUpdateEvent {
                                phase: "error".to_string(),
                                summary: None,
                                error: Some(err.to_string()),
                            },
                        );
                    }
                }
            });
            let app_handle_self_update = app.handle().clone();
            let rt_self_update = Arc::clone(&runtime);
            let self_updater_loop = Arc::clone(&self_updater_setup);
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(4)).await;
                loop {
                    let cfg = rt_self_update.config_snapshot();
                    if cfg.eaa_update.enabled {
                        match self_updater_loop
                            .check_for_updates(&app_handle_self_update, &rt_self_update, false)
                            .await
                        {
                            Ok(event) => {
                                if cfg.eaa_update.auto_download
                                    && event.phase == "available"
                                    && event.info.as_ref().is_some_and(|i| {
                                        i.update_available && i.asset_download_url.is_some()
                                    })
                                    && let Err(err) = self_updater_loop
                                        .download_update(&app_handle_self_update)
                                        .await
                                {
                                    tracing::warn!(
                                        error = %err,
                                        "background EAA self-update download failed"
                                    );
                                }
                            }
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    "background EAA self-update check failed"
                                );
                            }
                        }
                    }
                    let interval_mins = rt_self_update
                        .config_snapshot()
                        .eaa_update
                        .check_interval_mins
                        .max(15);
                    tokio::time::sleep(Duration::from_secs(interval_mins * 60)).await;
                }
            });
            let app_handle_discovery = app.handle().clone();
            let rt_discovery = Arc::clone(&runtime);
            let mut app_index_rx = rt_discovery.subscribe_app_index_updates();
            tauri::async_runtime::spawn(async move {
                let app_handle_fwd = app_handle_discovery.clone();
                let forwarder = tauri::async_runtime::spawn(async move {
                    loop {
                        match app_index_rx.recv().await {
                            Ok(event) => {
                                let has_active_changes = !event.added_apps.is_empty()
                                    || !event.updated_apps.is_empty();
                                let payload = AppIndexUpdatedDto::from(event);
                                let _ = app_handle_fwd.emit(APP_INDEX_UPDATED_EVENT, &payload);
                                if has_active_changes {
                                    let _ = app_handle_fwd.emit(
                                        KB_INDEXING_UPDATED_EVENT,
                                        KbIndexingUpdatedEvent {
                                            workspace_id: None,
                                            reason: "craft_cli_activated".to_string(),
                                        },
                                    );
                                }
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::warn!(
                                    skipped,
                                    "app-index-updated broadcast receiver lagged"
                                );
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                });

                if let Err(err) = rt_discovery.scan_installed_apps().await {
                    tracing::warn!(error = %err, "startup installed app scan failed");
                }
                if let Err(err) = rt_discovery.start_app_discovery_watcher() {
                    tracing::warn!(error = %err, "failed to start app discovery watcher");
                }
                let _ = forwarder.await;
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_setup_state,
            list_roles,
            complete_setup,
            llm_ping,
            check_vision_status,
            list_apps,
            install_app,
            uninstall_app,
            check_app_updates,
            update_app,
            update_all_apps,
            list_jobs,
            get_job_detail,
            start_flow1,
            check_mail,
            chat_send,
            list_conversations,
            rename_conversation,
            delete_conversation,
            approve_job,
            reject_job,
            rollback_job,
            assign_task,
            knowledge_index,
            knowledge_search,
            knowledge_index_tagged,
            knowledge_search_tagged,
            pause_job,
            resume_job,
            cancel_job,
            retry_job,
            list_flows,
            get_flow,
            save_flow,
            delete_flow,
            export_flow,
            import_flow,
            write_flow_export_file,
            start_flow,
            convert_job_to_flow,
            list_business_mcps,
            save_business_mcp,
            delete_business_mcp,
            test_business_mcp,
            set_tool_policy,
            get_settings,
            save_settings,
            open_file_in_craft,
            launch_craft_app,
            list_agent_rules,
            save_agent_rules,
            reset_agent_rules,
            list_skills,
            get_skill,
            save_skill,
            delete_skill,
            import_skill_file,
            reset_default_skills,
            list_skill_proposals,
            apply_skill_proposal,
            dismiss_skill_proposal,
            update_skill_proposal,
            start_swarm,
            list_swarm_runs,
            get_swarm_detail,
            get_swarm_by_job,
            cancel_swarm,
            list_job_artifacts,
            read_artifact_preview,
            export_markdown_to_docx,
            reveal_artifact_in_folder,
            edit_artifact_with_eaa,
            send_message,
            get_session_history,
            approve_destructive_action,
            rollback_snapshot,
            list_synced_tools,
            diagnose_tool_routing,
            inspect_mcp_processes,
            sync_mcp_tools,
            get_llm_gateway_status,
            probe_local_readiness,
            switch_llm_route,
            list_task_checkpoints,
            resume_task_checkpoint,
            list_improvement_proposals,
            approve_improvement_proposal,
            reject_improvement_proposal,
            revert_last_improvement,
            export_optimization_pack,
            preview_optimization_pack,
            import_optimization_pack,
            kb_add_watch_folder,
            kb_remove_watch_folder,
            kb_list_workspaces,
            kb_get_indexing_progress,
            kb_hybrid_search,
            kb_list_documents,
            kb_get_document_chunks,
            kb_add_file,
            kb_add_manual_note,
            kb_update_document_metadata,
            kb_update_document_content,
            kb_update_chunk,
            kb_delete_document,
            kb_delete_chunk,
            kb_reindex_document,
            kb_retry_failed,
            kb_rename_workspace,
            kb_get_health,
            kb_repair_index,
            kb_backup_db,
            kb_export_workspace,
            kb_restore_db,
            kb_merge_bundle,
            kb_save_research_source,
            kb_purge_expired_research,
            research_web_search,
            research_web_read_urls,
            research_deep_research,
            research_list_providers,
            research_save_provider,
            on_research_browser_snapshot,
            open_web_login_window,
            complete_web_login_manually,
            disconnect_web_provider,
            get_all_web_providers_status,
            discover_web_provider_models,
            select_web_provider_model,
            recover_web_provider_session,
            on_web_stream_chunk,
            on_web_bridge_event,
            eaa_get_update_status,
            eaa_check_for_updates,
            eaa_download_update,
            eaa_install_update,
            eaa_dismiss_update_version,
            eaa_get_update_settings,
            eaa_save_update_settings,
        ]);

    match builder.build(tauri::generate_context!()) {
        Ok(app) => {
            let shutdown_for_run = Arc::clone(&shutdown_state);
            app.run(move |app_handle, event| match event {
                tauri::RunEvent::WindowEvent {
                    ref label,
                    event: tauri::WindowEvent::CloseRequested { .. },
                    ..
                } if label == MAIN_WINDOW_LABEL => {
                    if begin_app_shutdown(app_handle, &shutdown_for_run) {
                        app_handle.exit(0);
                    }
                }
                tauri::RunEvent::ExitRequested { .. } => {
                    let _ = begin_app_shutdown(app_handle, &shutdown_for_run);
                }
                _ => {}
            });
        }
        Err(err) => {
            tracing::error!(error = %err, "error while building Enterprise AI Agent desktop application");
            eprintln!("error while building Enterprise AI Agent desktop application: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_desktop_data_dir;
    use std::path::PathBuf;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn resolve_desktop_data_dir_prefers_cli_then_env_and_ignores_blanks() {
        assert_eq!(resolve_desktop_data_dir(&args(&[]), None), None);
        assert_eq!(resolve_desktop_data_dir(&args(&[]), Some("   ")), None);
        assert_eq!(
            resolve_desktop_data_dir(&args(&["--data-dir", "   "]), Some("")),
            None
        );
        assert_eq!(
            resolve_desktop_data_dir(&args(&["--data-dir="]), Some("  \t ")),
            None
        );
        assert_eq!(
            resolve_desktop_data_dir(&args(&["--data-dir"]), None),
            None
        );
        assert_eq!(
            resolve_desktop_data_dir(&args(&[]), Some("  C:\\tmp\\eaa-env  ")),
            Some(PathBuf::from("C:\\tmp\\eaa-env"))
        );
        assert_eq!(
            resolve_desktop_data_dir(
                &args(&["--data-dir", "C:\\tmp\\eaa-cli"]),
                Some("C:\\tmp\\eaa-env"),
            ),
            Some(PathBuf::from("C:\\tmp\\eaa-cli"))
        );
        assert_eq!(
            resolve_desktop_data_dir(
                &args(&["--other", "--data-dir= C:\\tmp\\eaa-eq "]),
                Some("C:\\tmp\\eaa-env"),
            ),
            Some(PathBuf::from("C:\\tmp\\eaa-eq"))
        );
        assert_eq!(
            resolve_desktop_data_dir(&args(&["--data-dir", "   "]), Some("C:\\tmp\\eaa-env")),
            Some(PathBuf::from("C:\\tmp\\eaa-env"))
        );
    }
}
