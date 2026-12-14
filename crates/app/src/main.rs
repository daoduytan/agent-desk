mod composer;
mod state;
mod view;

use std::path::PathBuf;
use std::sync::Arc;

use agent_desk_core::AppInfo;
use agent_desk_core::acp::{AcpConfig, AcpManager};
use agent_desk_core::keepawake::KeepAwakeManager;
use agent_desk_core::settings_store::{SettingsStore, default_state_db_path};
use agent_desk_core::workspace::WorkspacePaths;
use agent_desk_server::{ServerConfig, ServerRuntimeStatus, start_embedded_server};
use gpui::{
    App, AppContext, Application, Bounds, KeyBinding, Menu, MenuItem, TitlebarOptions,
    WindowBounds, WindowOptions, px, size,
};
use view::{AgentDeskView, CloseWindow, Quit, ReloadWorkspace, ToggleSidebar};

fn app_keybindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-r", ReloadWorkspace, None),
        KeyBinding::new("cmd-b", ToggleSidebar, None),
    ]
}

fn app_menus() -> Vec<Menu> {
    vec![Menu {
        name: "Agent Desk".into(),
        items: vec![
            MenuItem::action("Reload Workspace", ReloadWorkspace),
            MenuItem::action("Toggle Sidebar", ToggleSidebar),
            MenuItem::separator(),
            MenuItem::action("Close Window", CloseWindow),
            MenuItem::action("Quit Agent Desk", Quit),
        ],
    }]
}

fn main() {
    Application::new().run(|cx: &mut App| {
        cx.bind_keys(app_keybindings());
        cx.set_menus(app_menus());
        cx.on_action(|_: &Quit, cx| cx.quit());

        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let app_info = AppInfo::default();
        let home_dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let paths = WorkspacePaths::from_home(&home_dir);
        let (acp_manager, acp_rx) =
            AcpManager::new(AcpConfig::default_antigravity(Some(&home_dir)));
        let acp_manager = Arc::new(acp_manager);

        let mut server_config = ServerConfig::from_env();
        if server_config.home_dir.is_none() {
            server_config.home_dir = Some(home_dir.clone());
        }
        let settings_store = SettingsStore::open(default_state_db_path(&home_dir))
            .ok()
            .map(Arc::new);
        let keep_awake = Arc::new(KeepAwakeManager::new_default());
        if settings_store
            .as_deref()
            .and_then(|store| store.get_keep_awake().ok())
            == Some(true)
        {
            let _ = keep_awake.set_enabled(true);
        }
        let (server_handle, server_status) = match start_embedded_server(
            server_config,
            paths.clone(),
            Arc::clone(&acp_manager),
            app_info.clone(),
            Arc::clone(&keep_awake),
            settings_store.clone(),
        ) {
            Ok(handle) => {
                let status = handle.status();
                (Some(Arc::new(handle)), status)
            }
            Err(err) => (None, ServerRuntimeStatus::Failed(err)),
        };

        cx.on_app_quit({
            let quit_server_handle = server_handle.clone();
            let quit_keep_awake = Arc::clone(&keep_awake);
            let acp = Arc::clone(&acp_manager);
            move |_| {
                if let Some(handle) = &quit_server_handle {
                    handle.shutdown();
                }
                quit_keep_awake.shutdown();
                acp.shutdown();
                async {}
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(1280.0), px(820.0)), cx);

        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(app_info.name.into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| {
                cx.new(|cx| {
                    AgentDeskView::new(
                        paths,
                        Arc::clone(&acp_manager),
                        acp_rx,
                        server_handle.clone(),
                        server_status,
                        Arc::clone(&keep_awake),
                        settings_store,
                        window,
                        cx,
                    )
                })
            },
        )
        .expect("failed to open Agent Desk window");

        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Action, Keystroke};

    #[test]
    fn app_keybindings_register_all_four_global_shortcuts() {
        let bindings = app_keybindings();
        let expected = [
            ("cmd-q", Quit::name_for_type()),
            ("cmd-w", CloseWindow::name_for_type()),
            ("cmd-r", ReloadWorkspace::name_for_type()),
            ("cmd-b", ToggleSidebar::name_for_type()),
        ];

        assert_eq!(bindings.len(), expected.len());
        for (binding, (shortcut, expected_action)) in bindings.iter().zip(expected) {
            let keystroke = Keystroke::parse(shortcut).expect("valid test shortcut");
            assert_eq!(
                binding.match_keystrokes(&[keystroke]),
                Some(false),
                "expected {shortcut} to match binding for {expected_action}"
            );
            assert!(
                binding.predicate().is_none(),
                "expected {shortcut} binding to be global"
            );
            assert_eq!(binding.action().name(), expected_action);
        }
    }

    #[test]
    fn app_menus_define_agent_desk_menu_with_expected_items() {
        let menus = app_menus();
        assert_eq!(menus.len(), 1);
        assert_eq!(menus[0].name, "Agent Desk");

        let expected = [
            Some(("Reload Workspace", ReloadWorkspace::name_for_type())),
            Some(("Toggle Sidebar", ToggleSidebar::name_for_type())),
            None,
            Some(("Close Window", CloseWindow::name_for_type())),
            Some(("Quit Agent Desk", Quit::name_for_type())),
        ];
        assert_eq!(menus[0].items.len(), expected.len());

        for (item, spec) in menus[0].items.iter().zip(expected) {
            match (item, spec) {
                (
                    MenuItem::Action {
                        name,
                        action,
                        os_action,
                    },
                    Some((expected_label, expected_action)),
                ) => {
                    assert_eq!(name, expected_label);
                    assert_eq!(action.name(), expected_action);
                    assert!(os_action.is_none());
                }
                (MenuItem::Separator, None) => {}
                _ => panic!("menu item did not match expected spec {spec:?}"),
            }
        }
    }
}
