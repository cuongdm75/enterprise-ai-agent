fn main() {
    let attrs = tauri_build::Attributes::new()
        .plugin(
            "web-bridge",
            tauri_build::InlinedPlugin::new()
                .commands(&["on_web_stream_chunk", "on_web_bridge_event"])
                .default_permission(tauri_build::DefaultPermissionRule::AllowAllCommands),
        )
        .plugin(
            "research-bridge",
            tauri_build::InlinedPlugin::new()
                .commands(&["on_research_browser_snapshot"])
                .default_permission(tauri_build::DefaultPermissionRule::AllowAllCommands),
        );
    if let Err(err) = tauri_build::try_build(attrs) {
        panic!("failed to run tauri-build: {err:#}");
    }
}
