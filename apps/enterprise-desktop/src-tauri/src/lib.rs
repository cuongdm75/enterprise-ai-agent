mod commands;

use std::sync::Arc;
use std::time::Duration;

use agent_runtime::AgentRuntime;
use commands::{
    AppsUpdateEvent, apply_skill_proposal, approve_job, assign_task, cancel_job, cancel_swarm,
    chat_send, check_app_updates, check_mail, check_vision_status, complete_setup, convert_job_to_flow,
    delete_business_mcp, delete_conversation, delete_flow, delete_skill, dismiss_skill_proposal,
    edit_artifact_with_eaa, export_flow, get_flow, get_job_detail, get_settings, get_setup_state,
    get_skill, get_swarm_by_job, get_swarm_detail, import_flow, import_skill_file, install_app,
    knowledge_index, knowledge_index_tagged, knowledge_search, knowledge_search_tagged,
    list_agent_rules, list_apps, list_business_mcps, list_conversations, list_flows,
    list_job_artifacts, list_jobs, list_roles, list_skill_proposals, list_skills, list_swarm_runs,
    llm_ping, open_file_in_craft, pause_job, read_artifact_preview, reject_job,
    rename_conversation, reset_agent_rules, reset_default_skills, resume_job, retry_job,
    reveal_artifact_in_folder, rollback_job, save_agent_rules, save_business_mcp, save_flow,
    save_settings, save_skill, set_tool_policy, spawn_job_run, start_flow, start_flow1,
    start_swarm, test_business_mcp, uninstall_app, update_all_apps, update_app,
    write_flow_export_file,
};
use tauri::Emitter;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    let runtime = AgentRuntime::open(None).expect("failed to initialize AgentRuntime");

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(Arc::clone(&runtime))
        .setup(move |app| {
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
            start_swarm,
            list_swarm_runs,
            get_swarm_detail,
            get_swarm_by_job,
            cancel_swarm,
            list_job_artifacts,
            read_artifact_preview,
            reveal_artifact_in_folder,
            edit_artifact_with_eaa,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Enterprise AI Agent desktop application");
}
