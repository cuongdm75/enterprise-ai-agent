mod commands;

use std::sync::Arc;
use std::time::Duration;

use agent_runtime::AgentRuntime;
use commands::{
    approve_job, assign_task, cancel_job, chat_send, check_mail, complete_setup,
    convert_job_to_flow, delete_business_mcp, delete_flow, export_flow, get_flow, get_job_detail,
    get_settings, get_setup_state, import_flow, install_app, knowledge_index,
    knowledge_index_tagged, knowledge_search, knowledge_search_tagged, list_apps,
    list_business_mcps, list_flows, list_jobs, list_roles, llm_ping, pause_job, reject_job,
    resume_job, retry_job, rollback_job, save_business_mcp, save_flow, save_settings,
    set_tool_policy, spawn_job_run, start_demo_business_mcp, start_flow, start_flow1,
    test_business_mcp,
};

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
                    if !cfg_after.setup.completed || cfg_after.mail.poll_secs == 0 {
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
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_setup_state,
            list_roles,
            complete_setup,
            llm_ping,
            list_apps,
            install_app,
            list_jobs,
            get_job_detail,
            start_flow1,
            check_mail,
            chat_send,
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
            start_flow,
            convert_job_to_flow,
            list_business_mcps,
            save_business_mcp,
            delete_business_mcp,
            test_business_mcp,
            set_tool_policy,
            start_demo_business_mcp,
            get_settings,
            save_settings,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Enterprise AI Agent desktop application");
}
