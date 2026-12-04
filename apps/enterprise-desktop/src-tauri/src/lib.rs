mod commands;

use std::sync::Arc;
use std::time::Duration;

use agent_runtime::AgentRuntime;
use commands::{
    approve_job, assign_task, chat_send, check_mail, complete_setup, get_job_detail, get_settings,
    get_setup_state, install_app, knowledge_index, knowledge_search, list_apps, list_jobs,
    list_roles, llm_ping, reject_job, rollback_job, save_settings, spawn_job_run, start_flow1,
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
            get_settings,
            save_settings,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Enterprise AI Agent desktop application");
}
