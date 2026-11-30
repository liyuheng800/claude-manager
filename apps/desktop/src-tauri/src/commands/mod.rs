//! Everything the window can ask of the shell. Only the main window may call these (see
//! `capabilities/main.json`); desktop windows call only the desktop app's own commands
//! (`crate::desktop::commands`, `capabilities/desktop.json`). Every failure is an `ApiError`,
//! like the daemon's.

pub(crate) mod app;
pub(crate) mod attention;
pub(crate) mod daemon;
pub(crate) mod dropped;
pub(crate) mod host;
pub(crate) mod hypervisor;
pub(crate) mod licenses;
pub(crate) mod recovery;
pub(crate) mod streams;
pub(crate) mod subscription;

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::Value;

    const MAIN: &str = include_str!("../../capabilities/main.json");
    const DESKTOP: &str = include_str!("../../capabilities/desktop.json");
    /// What a desktop window's page may call: its own toplevel's frames and input.
    const DESKTOP_COMMANDS: [&str; 11] = [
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
    const MANIFEST: &str = include_str!("../../build.rs");
    const SHELL: &str = include_str!("../shell.rs");
    /// The Mac helper app that shows one account's desktop windows on its own.
    const HELPER: &str = include_str!("../desktop/helper/host.rs");

    fn strings(value: &Value, key: &str) -> Vec<String> {
        value[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item.as_str().unwrap().to_owned())
            .collect()
    }

    /// The commands `build.rs` gives an `allow-*` permission.
    fn manifest_commands() -> BTreeSet<String> {
        let start = MANIFEST.find("const COMMANDS").unwrap();
        let end = start + MANIFEST[start..].find("];").unwrap();
        MANIFEST[start..end]
            .split('"')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect()
    }

    /// The commands `source` registers with `generate_handler!`.
    fn handler_commands(source: &str) -> BTreeSet<String> {
        let start = source.find("generate_handler![").unwrap() + "generate_handler![".len();
        let end = start + source[start..].find(']').unwrap();
        source[start..end]
            .split(',')
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(|path| path.rsplit("::").next().unwrap().to_owned())
            .collect()
    }

    /// The app defines its own command list, so Tauri refuses any command missing from it.
    #[test]
    fn every_registered_command_has_a_permission() {
        let registered = handler_commands(SHELL);
        assert!(registered.contains("app_launch_blocked"), "{registered:?}");
        assert_eq!(
            registered,
            manifest_commands(),
            "a command shell.rs registers is missing from build.rs (or the other way round)"
        );
    }

    /// On a Mac the desktop windows live in the helper app, so it answers every command their
    /// page may call; one it lacks fails there alone, as the folder picker once did.
    #[test]
    fn the_helper_registers_every_desktop_command() {
        assert_eq!(
            handler_commands(HELPER),
            DESKTOP_COMMANDS.map(str::to_owned).into(),
            "the helper's generate_handler! differs from what a desktop window may call"
        );
        assert!(
            HELPER.contains("tauri_plugin_dialog::init()"),
            "the picker's system folder dialog needs the dialog plugin in the helper"
        );
    }

    #[tauri::command]
    fn not_permitted() {}

    fn invoke(
        webview: &tauri::WebviewWindow<tauri::test::MockRuntime>,
        command: &str,
    ) -> Result<tauri::ipc::InvokeResponseBody, serde_json::Value> {
        tauri::test::get_ipc_response(
            webview,
            tauri::webview::InvokeRequest {
                cmd: command.into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: webview.url().unwrap(),
                body: tauri::ipc::InvokeBody::default(),
                headers: Default::default(),
                invoke_key: tauri::test::INVOKE_KEY.to_owned(),
            },
        )
    }

    /// Through the app's own generated permissions, as the window calls it at startup: a
    /// refused command here is a launch screen that never shows.
    #[test]
    fn the_window_may_ask_whether_its_launch_was_refused() {
        let app = tauri::test::mock_builder()
            .manage(crate::update::LaunchGate::decide(true))
            .invoke_handler(tauri::generate_handler![
                crate::update::gate::app_launch_blocked,
                not_permitted
            ])
            .build(tauri::generate_context!(test = true))
            .unwrap();
        let main = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let blocked = invoke(&main, "app_launch_blocked").unwrap();
        assert_eq!(
            blocked.deserialize::<Option<serde_json::Value>>().unwrap(),
            None
        );
        let refused = invoke(&main, "not_permitted").unwrap_err();
        assert!(refused.to_string().contains("not_permitted"), "{refused}");
    }

    /// The window permissions a desktop page has besides its commands: reading its title, and
    /// what `data-tauri-drag-region` calls for the top strip (dragging, and zooming on a
    /// double click).
    const DESKTOP_WINDOW_PERMISSIONS: [&str; 3] = [
        "core:window:allow-title",
        "core:window:allow-start-dragging",
        "core:window:allow-internal-toggle-maximize",
    ];

    /// The commands a capability grants, and its other permissions.
    fn granted(capability: &Value) -> (BTreeSet<String>, BTreeSet<String>) {
        let (mut commands, mut others) = (BTreeSet::new(), BTreeSet::new());
        for permission in strings(capability, "permissions") {
            match permission.strip_prefix("allow-") {
                Some(command) => commands.insert(command.replace('-', "_")),
                None => others.insert(permission),
            };
        }
        (commands, others)
    }

    #[test]
    fn only_the_main_and_the_desktop_windows_hold_a_capability() {
        let main: Value = serde_json::from_str(MAIN).unwrap();
        assert_eq!(strings(&main, "windows"), ["main"]);
        let desktop: Value = serde_json::from_str(DESKTOP).unwrap();
        assert_eq!(strings(&desktop, "windows"), ["desktop-*"]);
        assert_eq!(desktop["local"], true);
        assert!(desktop.get("webviews").is_none() && desktop.get("remote").is_none());
        let config: Value = serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        assert_eq!(
            config["app"]["security"]["capabilities"],
            serde_json::json!(["main", "desktop"])
        );
        assert!(crate::desktop::is_desktop_window("desktop-1"));
        assert!(!crate::desktop::is_desktop_window(crate::window::MAIN));
    }

    #[test]
    fn every_app_permission_names_a_command_of_the_manifest() {
        let commands = manifest_commands();
        let main: Value = serde_json::from_str(MAIN).unwrap();
        let mut main_granted = BTreeSet::new();
        for permission in strings(&main, "permissions") {
            let Some(command) = permission.strip_prefix("allow-") else {
                assert!(permission.contains(':'), "{permission}");
                continue;
            };
            let command = command.replace('-', "_");
            assert!(commands.contains(&command), "build.rs lacks {command}");
            main_granted.insert(command);
        }
        let (desktop_granted, desktop_others) = granted(&serde_json::from_str(DESKTOP).unwrap());
        assert_eq!(
            desktop_others,
            DESKTOP_WINDOW_PERMISSIONS.map(str::to_owned).into(),
            "a desktop window gets no event, plugin or other window permission"
        );
        assert_eq!(
            desktop_granted,
            DESKTOP_COMMANDS.map(str::to_owned).into(),
            "a desktop window holds exactly its own commands"
        );
        assert!(
            main_granted.is_disjoint(&desktop_granted),
            "the main window holds none of a desktop window's commands"
        );
        let all: BTreeSet<String> = main_granted.union(&desktop_granted).cloned().collect();
        assert_eq!(all, commands, "every command belongs to one of the two");
    }

    #[tauri::command]
    fn rpc() {}
    #[tauri::command]
    fn desktop_open() {}
    #[tauri::command]
    fn desktop_close() {}
    #[tauri::command]
    fn desktop_input() {}

    /// Through the app's generated permissions: each window reaches its own commands only, and
    /// a window of any other name reaches none.
    #[test]
    fn each_window_reaches_only_its_own_commands() {
        let app = tauri::test::mock_builder()
            .invoke_handler(tauri::generate_handler![
                rpc,
                desktop_open,
                desktop_close,
                desktop_input
            ])
            .build(tauri::generate_context!(test = true))
            .unwrap();
        let window = |label: &str| {
            tauri::WebviewWindowBuilder::new(&app, label, Default::default())
                .build()
                .unwrap()
        };
        let (main, desktop, other) = (window("main"), window("desktop-7"), window("settings"));
        // Closing an account's desktop app is the main window's alone: no desktop page, not even
        // the account's own, can end a session other than through its window commands.
        for command in ["rpc", "desktop_open", "desktop_close"] {
            assert!(invoke(&main, command).is_ok(), "{command}");
            assert!(invoke(&desktop, command).is_err(), "{command}");
            assert!(invoke(&other, command).is_err(), "{command}");
        }
        assert!(invoke(&desktop, "desktop_input").is_ok());
        assert!(invoke(&main, "desktop_input").is_err());
        assert!(invoke(&other, "desktop_input").is_err());
    }
}
