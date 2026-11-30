//! Assembles the app: plugins, state, commands, the menu bar, and the run loop.

use std::process::ExitCode;

use cm_client::{ConnectOptions, Replace};
use cm_model::Profile;
use cm_proto::ClientKind;
use tauri::webview::PageLoadEvent;
use tauri::{App, AppHandle, Emitter, EventTarget, Manager, WindowEvent, Wry};
#[cfg(target_os = "macos")]
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_window_state::StateFlags;

use crate::commands::dropped::{self, DroppedPaths};
use crate::commands::{app, attention, daemon, host, hypervisor, licenses, recovery, streams};
use crate::desktop::{self, DesktopSessions};
use crate::link::DaemonLink;
use crate::native::NativeState;
use crate::paths::ShellPaths;
use crate::streams::chat::ChatWatches;
use crate::streams::logs::LogTails;
use crate::streams::terminal::Terminals;
#[cfg(windows)]
use crate::system_menu;
#[cfg(target_os = "macos")]
use crate::system_notice;
use crate::{
    browser_chrome, dock, editor, lifecycle, logging, menu, native, navigation, selftest, update,
    window,
};

const CONNECTION_EVENT: &str = "cm://connection";

pub(crate) fn run() -> ExitCode {
    // Before WebView2 and the log create the data folder: started elevated, it would belong to
    // the Administrators group, and the daemon accepts only the person's own.
    #[cfg(windows)]
    let owner = cm_platform::own_new_files();
    let context = tauri::generate_context!();
    // The same program is each account's desktop helper app on macOS (`desktop::helper`).
    #[cfg(target_os = "macos")]
    match desktop::helper::start() {
        desktop::helper::Start::Host(launch) => return desktop::helper::run(context, launch),
        desktop::helper::Start::OpenMain => return desktop::helper::open_main(),
        desktop::helper::Start::Main => {}
    }
    // The login item is a LaunchAgent named after the identifier, so the development and
    // release builds never share one.
    let login_item_name = context.config().identifier.clone();
    let paths = ShellPaths::from_env();
    let self_test = selftest::requested();
    // The login item starts the app out of the Dock until the first show settles whether it
    // stays in the background (`lifecycle`, `dock`).
    let is_login_launch = self_test.is_none() && lifecycle::is_login_launch(std::env::args_os());
    // Desktop windows take their size from Linux, and their labels come back each run.
    let mut window_state = tauri_plugin_window_state::Builder::new()
        .with_state_flags(StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED)
        .with_filter(|label| !desktop::is_desktop_window(label));
    if let Some(file) = &paths.window_state {
        window_state = window_state.with_filename(file.to_string_lossy());
    }
    // One app per data folder: a self-test, or a run with a data folder of its own (never the
    // installed app), runs beside the installed app instead of handing over to it, and leaves
    // the installed app's old site data alone.
    let is_standalone = self_test.is_some() || paths.is_separate();
    let gate = update::LaunchGate::decide(is_standalone);
    let mut builder = tauri::Builder::default();
    if !is_standalone {
        // First, so a second launch hands over to this one before anything else starts.
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            #[cfg(windows)]
            if desktop::open_relaunched(app, &args) {
                return;
            }
            // The login item finding the app running leaves it where it is in the background.
            if lifecycle::is_login_launch(&args) && dock::starts_in_background(app, true) {
                return;
            }
            // A refused launch makes way for a copy that may start.
            if !update::gate::hand_over_to_launch(app, &args, &cwd) {
                window::reveal(app);
            }
        }));
    }
    match &self_test {
        // Hidden, and leaving the window position alone.
        Some(test) => builder = builder.plugin(selftest::announce(test)),
        None => builder = builder.plugin(window_state.build()),
    }
    // Never take focus at launch: LaunchServices brings the app forward when the person opens
    // it, and a login item or `open -g` launch should stay in the background.
    #[cfg(target_os = "macos")]
    let builder = builder
        .activate_ignoring_other_apps(false)
        .manage(dock::DockIcon::new(self_test.is_none(), is_login_launch));
    let autostart = tauri_plugin_autostart::Builder::new().app_name(login_item_name);
    #[cfg(target_os = "macos")]
    let autostart = autostart
        .macos_launcher(MacosLauncher::LaunchAgent)
        .arg(lifecycle::LOGIN_ITEM_FLAG);
    let built = builder
        .plugin(logging::plugin(paths.log_dir.clone(), logging::MAIN_FILE))
        .plugin(navigation::guard())
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(autostart.build())
        .manage(gate)
        .manage(lifecycle::Lifecycle::new(
            self_test.is_some(),
            is_login_launch,
        ))
        .manage(NativeState::new(self_test.is_some()))
        .manage(Terminals::new())
        .manage(LogTails::new())
        .manage(ChatWatches::new())
        .manage(DroppedPaths::default())
        .manage(DesktopSessions::new())
        .manage(desktop::DesktopIcons::default())
        .invoke_handler(tauri::generate_handler![
            crate::commands::subscription::subscription_chain,
            daemon::rpc,
            daemon::events_subscribe,
            daemon::connection_state,
            recovery::daemon_restart,
            recovery::logs_reveal,
            recovery::diagnostics_collect,
            licenses::licenses_open,
            streams::terminal_open,
            streams::terminal_write,
            streams::terminal_image,
            streams::terminal_clipboard_image,
            streams::terminal_resize,
            streams::terminal_ack,
            streams::terminal_close,
            streams::ssh_terminal_open,
            streams::logs_open,
            streams::logs_close,
            streams::chat_watch_open,
            streams::chat_watch_ack,
            streams::chat_watch_close,
            app::app_ready,
            app::app_quit,
            app::window_show,
            attention::attention_badge,
            attention::attention_request,
            host::folder_pick,
            host::ssh_key_pick,
            host::backup_pick,
            host::backup_destination,
            host::image_save,
            dropped::dropped_image_read,
            host::account_archive_pick,
            host::account_archive_destination,
            host::reveal_path,
            host::open_external,
            editor::open_in_editor,
            host::open_system_settings,
            host::clipboard_write,
            host::autostart_get,
            host::autostart_set,
            host::voice_over_running,
            hypervisor::enable_hypervisor_platform,
            hypervisor::restart_windows,
            update::update_install,
            update::update_outcome,
            update::app_move_to_applications,
            update::app_location,
            update::gate::app_launch_blocked,
            update::gate::app_launch_blocked_service,
            desktop::commands::desktop_open,
            desktop::commands::desktop_close,
            desktop::commands::desktop_statuses,
            desktop::commands::desktop_window_attach,
            desktop::commands::desktop_frame_done,
            desktop::commands::desktop_input,
            desktop::commands::desktop_paste,
            desktop::commands::desktop_window_command,
            desktop::picker::commands::desktop_picker_places,
            desktop::picker::commands::desktop_picker_list,
            desktop::picker::commands::desktop_picker_linux_list,
            desktop::picker::commands::desktop_picker_make_folder,
            desktop::picker::commands::desktop_picker_browse,
            desktop::picker::commands::desktop_picker_answer,
        ])
        .on_menu_event(|app, event| menu::handle(app, event.id().as_ref()))
        // A desktop window without a helper app counts as the app on screen too.
        .on_window_event(|window, event| {
            if matches!(event, WindowEvent::Destroyed | WindowEvent::Focused(true)) {
                dock::refresh(window.app_handle());
            }
        })
        .on_webview_event(dropped::on_webview_event)
        .on_page_load(|webview, payload| {
            // A page that loads again has lost the views its streams fed; other windows keep
            // theirs.
            if payload.event() == PageLoadEvent::Started {
                crate::streams::close_window_streams(webview.app_handle(), webview.label());
                desktop::page_started(webview.app_handle(), webview.label());
            }
        })
        .setup(setup)
        .build(context);
    match built {
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        Ok(mut app) => {
            #[cfg(windows)]
            if let Err(error) = owner {
                tracing::warn!(%error, "could not own new files");
            }
            // No Dock icon and no menu bar of its own while a self-test runs, nor while a login
            // launch has not shown its window (`dock::before_show` brings them).
            #[cfg(target_os = "macos")]
            if self_test.is_some() || is_login_launch {
                app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            }
            app.run(|app, event| {
                // Opened again after Finder moved this refused app into Applications.
                #[cfg(target_os = "macos")]
                if matches!(event, tauri::RunEvent::Reopen { .. }) && update::gate::reopened(app) {
                    return;
                }
                if matches!(event, tauri::RunEvent::Exit) {
                    desktop::shut_down(app);
                }
                lifecycle::on_run_event(app, &event);
            });
            ExitCode::SUCCESS
        }
        Err(error) => {
            tracing::error!(%error, "Claude Manager could not start");
            eprintln!("Claude Manager could not start: {error}");
            ExitCode::FAILURE
        }
    }
}

fn setup(app: &mut App<Wry>) -> Result<(), Box<dyn std::error::Error>> {
    cm_client::warn_about_ignored_overrides();
    let handle = app.handle().clone();
    let is_blocked = handle.state::<update::LaunchGate>().is_blocked();
    // Opening the app after an update switches to the new background service, even when that
    // stops running accounts: an outdated one can no longer read the Keychain. A development
    // build pointed at the installed app's service must never stop it, and a refused launch
    // never starts or replaces one at all.
    let is_development_on_installed_service =
        cfg!(debug_assertions) && matches!(cm_platform::profile_from_env(), Ok(Profile::Prod));
    let defaults = ConnectOptions::from_env(ClientKind::Gui)
        .map_err(|error| format!("cannot locate the background service: {}", error.message))?;
    let options = if is_blocked {
        ConnectOptions {
            daemon_program: None,
            replace: Replace::Never,
            ..defaults
        }
    } else {
        ConnectOptions {
            replace: if is_development_on_installed_service {
                Replace::Never
            } else {
                Replace::Always
            },
            ..defaults
        }
    };
    // Keychain prompts are macOS's; elsewhere nothing writes the note.
    let link = DaemonLink::new(options, cm_client::Paths::from_env().ok());
    let listener = handle.clone();
    link.add_listener(move |event| native::on_link_event(&listener, event));
    desktop::icon_store::follow(&handle, &link);
    app.manage(link.clone());

    let language = handle.state::<NativeState>().language();
    menu::install(&handle, language)?;
    window::disable_automatic_tabbing();
    // Nothing below can fail. An update's helper waits for this version to report that it
    // runs, refused or not: a refused launch did start, and without the report an older helper
    // would put the previous version back under its window.
    update::report_launched();
    if is_blocked {
        // Outside the Applications folder nothing starts: no background service, no login item;
        // the window only offers to move the app, and closing it quits.
        if let Some(main) = window::main_window(&handle) {
            window::quit_on_close(&main);
        }
        lifecycle::reveal_without_first_paint(&handle);
        tracing::info!(version = %handle.package_info().version, "Claude Manager started outside the Applications folder");
        return Ok(());
    }
    lifecycle::keep_daemon_on_quit();
    #[cfg(target_os = "macos")]
    {
        if handle.state::<NativeState>().can_notify() {
            system_notice::reveal_on_click(&handle);
        }
        host::renew_login_item(&handle);
    }
    if let Some(main) = window::main_window(&handle) {
        window::hide_on_close(&main);
        browser_chrome::tame(&main);
        #[cfg(windows)]
        system_menu::keep_keys_out(&main);
    }

    link.start();
    forward_connection_state(&handle, &link);
    #[cfg(target_os = "macos")]
    {
        let run_dir = cm_client::Paths::from_env()
            .ok()
            .map(|paths| paths.run_dir());
        app.manage(desktop::helper::DesktopHelpers::new(run_dir));
        desktop::helper::DesktopHelpers::discover(&handle);
    }
    desktop::open_development_session(&handle);
    #[cfg(windows)]
    desktop::open_relaunched(&handle, &std::env::args().collect::<Vec<_>>());
    lifecycle::reveal_without_first_paint(&handle);
    tracing::info!(version = %handle.package_info().version, "Claude Manager started");
    Ok(())
}

/// Tells the app's windows whenever the connection to the daemon changes.
fn forward_connection_state(app: &AppHandle, link: &DaemonLink) {
    let mut states = link.watch_state();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        while states.changed().await.is_ok() {
            let state = states.borrow_and_update().clone();
            let sent = app.emit_filter(CONNECTION_EVENT, &state, |target| match target {
                EventTarget::Window { label }
                | EventTarget::Webview { label }
                | EventTarget::WebviewWindow { label } => navigation::is_app_window(label),
                _ => false,
            });
            if let Err(error) = sent {
                tracing::debug!(%error, "could not tell the windows about the connection");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    const SHELL: &str = include_str!("shell.rs");

    /// The body of `fn setup`.
    fn setup() -> &'static str {
        let start = SHELL.find("fn setup(").unwrap();
        let end = start + SHELL[start..].find("\n}\n").unwrap();
        &SHELL[start..end]
    }

    #[test]
    fn a_refused_launch_still_reports_that_it_runs() {
        let setup = setup();
        let reported = setup.find("update::report_launched();").unwrap();
        let refused = setup.find("\n    if is_blocked {").unwrap();
        assert!(
            reported < refused,
            "an update's helper would put the previous version back under a refused launch"
        );
        assert_eq!(setup.matches("update::report_launched();").count(), 1);
        // Only once setting up can no longer fail, or a broken version would count as running.
        assert!(!setup[reported..].contains(")?;"), "{}", &setup[reported..]);
    }

    #[test]
    fn a_refused_launch_can_neither_start_nor_replace_a_service() {
        let setup = setup();
        let options = &setup[setup.find("let options = if is_blocked {").unwrap()..];
        let refused = &options[..options.find("} else {").unwrap()];
        assert!(refused.contains("daemon_program: None"), "{refused}");
        assert!(refused.contains("replace: Replace::Never"), "{refused}");
    }
}
