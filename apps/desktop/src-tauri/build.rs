// Every app command gets an `allow-*` permission, so only a window granted one through a
// capability can call it: the main window most, a desktop window (`desktop-*`) its own few;
// any other window none.
const COMMANDS: &[&str] = &[
    "subscription_chain",
    "rpc",
    "events_subscribe",
    "connection_state",
    "daemon_restart",
    "logs_reveal",
    "diagnostics_collect",
    "licenses_open",
    "terminal_open",
    "terminal_write",
    "terminal_image",
    "terminal_clipboard_image",
    "terminal_resize",
    "terminal_ack",
    "terminal_close",
    "ssh_terminal_open",
    "logs_open",
    "logs_close",
    "chat_watch_open",
    "chat_watch_ack",
    "chat_watch_close",
    "app_ready",
    "app_quit",
    "window_show",
    "attention_badge",
    "attention_request",
    "folder_pick",
    "ssh_key_pick",
    "backup_pick",
    "backup_destination",
    "image_save",
    "dropped_image_read",
    "account_archive_pick",
    "account_archive_destination",
    "reveal_path",
    "open_external",
    "open_in_editor",
    "open_system_settings",
    "clipboard_write",
    "autostart_get",
    "autostart_set",
    "voice_over_running",
    "enable_hypervisor_platform",
    "restart_windows",
    "update_install",
    "update_outcome",
    "app_move_to_applications",
    "app_location",
    "app_launch_blocked",
    "app_launch_blocked_service",
    "desktop_open",
    "desktop_close",
    "desktop_statuses",
    "desktop_window_attach",
    "desktop_frame_done",
    "desktop_input",
    "desktop_paste",
    "desktop_window_command",
    "desktop_picker_places",
    "desktop_picker_list",
    "desktop_picker_linux_list",
    "desktop_picker_make_folder",
    "desktop_picker_browse",
    "desktop_picker_answer",
];

fn main() {
    // Release optimization alone does not make Tauri embed the frontend assets.
    if std::env::var("PROFILE").as_deref() == Ok("release") && tauri_build::is_dev() {
        eprintln!(
            "release desktop builds require tauri/custom-protocol; use just bundle-production"
        );
        std::process::exit(1);
    }
    let attributes = tauri_build::Attributes::new()
        .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS));
    if let Err(error) = tauri_build::try_build(attributes) {
        // A build script reports failure by exiting; the message tells which config is wrong.
        println!("cargo:warning={error:#}");
        std::process::exit(1);
    }
}
