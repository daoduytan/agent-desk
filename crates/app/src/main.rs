// Pure attachment/`@` mention state; consumed by view.rs wiring.
mod attachment_state;
mod automation_state;
mod automation_view;
mod bottom_bar;
mod chat_view;
mod composer;
mod dag_canvas_state;
mod dag_canvas_view;
mod desktop_ux_view;
mod diff_view;
mod extensions_state;
mod extensions_view;
mod feature_state;
mod feature_view;
mod git_panel_state;
mod git_panel_view;
mod git_workbench_state;
mod gitforge_state;
mod gitforge_view;
mod icons;
mod inbox_state;
mod inbox_view;
mod markdown;
mod markdown_panel_state;
mod markdown_panel_view;
mod menu_nav;
mod menu_nav_view;
mod motion;
mod notification_center_state;
mod notification_center_view;
mod notifications;
mod project_manager_state;
mod project_manager_view;
mod prompt_mention_bars;
mod prompt_mention_picker;
mod quote_reply;
mod remote_access_state;
mod remote_access_view;
mod scripts_state;
mod scripts_view;
mod shell_layout;
mod shortcuts;
mod sidebar_view;
mod split_layout;
mod state;
mod syntax;
mod system_metrics_state;
mod system_metrics_view;
mod text_select;
mod theme;
mod top_bar;
mod ui_kit;
mod update_state;
mod update_view;
mod view;
mod voice_dispatch;
mod voice_state;
mod voice_view;
mod workflow_state;
mod workflow_view;

use std::io::{IsTerminal as _, Read as _};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use agent_desk_core::AppInfo;
use agent_desk_core::acp::{AcpConfig, AgentRuntime, ResolvedSubagentParent};
use agent_desk_core::auto_approve::AutoApproveManager;
use agent_desk_core::codex::CodexConfig;
use agent_desk_core::hooks::{
    default_antigravity_hooks_path, hook_timeout_for_event, install_antigravity_hooks,
    resolve_hook_node_url, run_hook_cli, uninstall_antigravity_hooks,
};
use agent_desk_core::keepawake::KeepAwakeManager;
use agent_desk_core::metadata::ensure_default_labels_seeded;
use agent_desk_core::model_catalog::load_cached_model_catalog;
use agent_desk_core::settings_store::{SettingsStore, default_state_db_path, parse_roots_list};
use agent_desk_core::workspace::{WorkspacePaths, resolve_subagent_parent_with_name};
use agent_desk_server::{
    ServerConfigOverrides, ServerRuntimeStatus, resolve_server_config_with_precedence,
    start_embedded_server,
};
use gpui::{
    App, AppContext, Application, Bounds, KeyBinding, Menu, MenuItem, TitlebarOptions,
    WindowBounds, WindowOptions, point, px, size,
};
use view::{
    AgentDeskView, CloseWindow, Quit, ReloadWorkspace, ToggleRightPane, ToggleSidebar,
    ToggleSpotlight,
};

fn app_keybindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-r", ReloadWorkspace, None),
        KeyBinding::new("cmd-b", ToggleSidebar, None),
        KeyBinding::new("cmd-alt-b", ToggleRightPane, None),
        KeyBinding::new("cmd-k", ToggleSpotlight, None),
    ]
}

fn app_menus() -> Vec<Menu> {
    vec![Menu {
        name: "Agent Desk".into(),
        items: vec![
            MenuItem::action("Reload Workspace", ReloadWorkspace),
            MenuItem::action("Toggle Sidebar", ToggleSidebar),
            MenuItem::action("Toggle Right Sidebar", ToggleRightPane),
            MenuItem::action("Quick Search (Spotlight)", ToggleSpotlight),
            MenuItem::separator(),
            MenuItem::action("Close Window", CloseWindow),
            MenuItem::action("Quit Agent Desk", Quit),
        ],
    }]
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct GuiLaunchOverrides {
    port: Option<u16>,
    token: Option<String>,
    roots: Option<Vec<String>>,
    name: Option<String>,
    tunnel: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliCommand {
    Gui(GuiLaunchOverrides),
    Hook { event: String },
    InstallHooks { port: Option<u16> },
    UninstallHooks,
    Help,
}

fn parse_gui_overrides(args: &[&str]) -> Result<GuiLaunchOverrides, String> {
    let mut overrides = GuiLaunchOverrides::default();
    let mut idx = 0usize;
    while idx < args.len() {
        let arg = args[idx];
        let take_value =
            |flag: &str, inline: Option<&str>, idx: &mut usize| -> Result<String, String> {
                if let Some(val) = inline {
                    *idx = idx.saturating_add(1);
                    Ok(val.to_string())
                } else if let Some(&next) = args.get(idx.saturating_add(1)) {
                    *idx = idx.saturating_add(2);
                    Ok(next.to_string())
                } else {
                    Err(format!("Missing value for {flag}"))
                }
            };

        if arg == "--tunnel" {
            overrides.tunnel = true;
            idx = idx.saturating_add(1);
        } else if arg == "--port" || arg.starts_with("--port=") {
            if overrides.port.is_some() {
                return Err("Duplicate --port option".to_string());
            }
            let raw = take_value("--port", arg.strip_prefix("--port="), &mut idx)?;
            overrides.port = Some(parse_port_value(&raw)?);
        } else if arg == "--token" || arg.starts_with("--token=") {
            if overrides.token.is_some() {
                return Err("Duplicate --token option".to_string());
            }
            overrides.token = Some(take_value(
                "--token",
                arg.strip_prefix("--token="),
                &mut idx,
            )?);
        } else if arg == "--roots" || arg.starts_with("--roots=") {
            if overrides.roots.is_some() {
                return Err("Duplicate --roots option".to_string());
            }
            let raw = take_value("--roots", arg.strip_prefix("--roots="), &mut idx)?;
            overrides.roots = Some(parse_roots_list(&raw));
        } else if arg == "--name" || arg.starts_with("--name=") {
            if overrides.name.is_some() {
                return Err("Duplicate --name option".to_string());
            }
            overrides.name = Some(take_value("--name", arg.strip_prefix("--name="), &mut idx)?);
        } else {
            return Err(format!("Unknown argument: '{arg}'"));
        }
    }
    Ok(overrides)
}

fn parse_port_value(raw: &str) -> Result<u16, String> {
    let trimmed = raw.trim();
    let parsed = trimmed
        .parse::<u16>()
        .map_err(|_| format!("Invalid port value: '{raw}' (expected 1..=65535)"))?;
    if parsed == 0 {
        return Err("Port must be greater than 0".to_string());
    }
    Ok(parsed)
}

fn parse_cli_command(args: &[String]) -> Result<CliCommand, String> {
    let filtered: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|arg| !arg.starts_with("-psn_"))
        .collect();

    let Some((&cmd, rest)) = filtered.split_first() else {
        return Ok(CliCommand::Gui(GuiLaunchOverrides::default()));
    };

    if cmd.starts_with("--") && cmd != "--help" {
        return Ok(CliCommand::Gui(parse_gui_overrides(&filtered)?));
    }

    match cmd {
        "up" => Ok(CliCommand::Gui(parse_gui_overrides(rest)?)),
        "--help" | "-h" | "help" => {
            if !rest.is_empty() {
                return Err(format!("Unexpected argument for help: '{}'", rest[0]));
            }
            Ok(CliCommand::Help)
        }
        "hook" => match rest {
            [] => Ok(CliCommand::Hook {
                event: "PreToolUse".to_string(),
            }),
            [event] => {
                let trimmed = event.trim();
                if trimmed.is_empty() {
                    return Err("Hook event name must not be empty".to_string());
                }
                Ok(CliCommand::Hook {
                    event: trimmed.to_string(),
                })
            }
            _ => Err("Usage: agent-desk hook [Event]".to_string()),
        },
        "install-hooks" => {
            let mut port: Option<u16> = None;
            let mut idx = 0usize;
            while idx < rest.len() {
                let arg = rest[idx];
                if arg == "--port" {
                    if port.is_some() {
                        return Err("Duplicate --port option".to_string());
                    }
                    let Some(&raw_port) = rest.get(idx.saturating_add(1)) else {
                        return Err("Missing value for --port".to_string());
                    };
                    port = Some(parse_port_value(raw_port)?);
                    idx = idx.saturating_add(2);
                } else if let Some(raw_port) = arg.strip_prefix("--port=") {
                    if port.is_some() {
                        return Err("Duplicate --port option".to_string());
                    }
                    port = Some(parse_port_value(raw_port)?);
                    idx = idx.saturating_add(1);
                } else {
                    return Err(format!("Unknown argument for install-hooks: '{arg}'"));
                }
            }
            Ok(CliCommand::InstallHooks { port })
        }
        "uninstall-hooks" => {
            if !rest.is_empty() {
                return Err(format!(
                    "Unexpected argument for uninstall-hooks: '{}'",
                    rest[0]
                ));
            }
            Ok(CliCommand::UninstallHooks)
        }
        other => Err(format!("Unknown command: '{other}'")),
    }
}

fn cli_usage() -> &'static str {
    "Usage:
  agent-desk [up] [FLAGS]             Launch desktop GPUI app + embedded mobile server
                                      Flags: --port N  --token T  --roots A,B  --name X  --tunnel
  agent-desk hook [Event]             Forward Antigravity hook stdin to local server (default: PreToolUse)
  agent-desk install-hooks [--port N] Install opt-in \"agent-desk\" entry into ~/.gemini/config/hooks.json
  agent-desk uninstall-hooks          Remove \"agent-desk\" entry from ~/.gemini/config/hooks.json
  agent-desk --help                   Show this help message"
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn resolve_home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let command = match parse_cli_command(&raw_args) {
        Ok(cmd) => cmd,
        Err(msg) => {
            eprintln!("error: {msg}\n\n{}", cli_usage());
            std::process::exit(2);
        }
    };

    match command {
        CliCommand::Help => {
            println!("{}", cli_usage());
        }
        CliCommand::Hook { event } => {
            let mut stdin_buf = Vec::new();
            let _ = std::io::stdin().read_to_end(&mut stdin_buf);
            let node_url = resolve_hook_node_url();
            let timeout = hook_timeout_for_event(&event);
            let response = run_hook_cli(&event, &stdin_buf, &node_url, timeout);
            println!("{response}");
        }
        CliCommand::InstallHooks { port } => {
            let home_dir = resolve_home_dir();
            let hooks_path = default_antigravity_hooks_path(&home_dir);
            let exe_path = match std::env::current_exe() {
                Ok(path) => path,
                Err(err) => {
                    eprintln!("error: failed to resolve current executable path: {err}");
                    std::process::exit(1);
                }
            };
            if let Err(err) = install_antigravity_hooks(&hooks_path, &exe_path, port) {
                eprintln!(
                    "error: failed to install hooks into {}: {err}",
                    hooks_path.display()
                );
                std::process::exit(1);
            }
            println!(
                "Installed Antigravity hooks (key \"agent-desk\") into {}",
                hooks_path.display()
            );
        }
        CliCommand::UninstallHooks => {
            let home_dir = resolve_home_dir();
            let hooks_path = default_antigravity_hooks_path(&home_dir);
            match uninstall_antigravity_hooks(&hooks_path) {
                Ok(true) => {
                    println!(
                        "Removed Antigravity hooks (key \"agent-desk\") from {}",
                        hooks_path.display()
                    );
                }
                Ok(false) => {
                    println!(
                        "No \"agent-desk\" hooks entry found in {}",
                        hooks_path.display()
                    );
                }
                Err(err) => {
                    eprintln!(
                        "error: failed to uninstall hooks from {}: {err}",
                        hooks_path.display()
                    );
                    std::process::exit(1);
                }
            }
        }
        CliCommand::Gui(overrides) => run_gui_app(overrides),
    }
}

fn run_gui_app(overrides: GuiLaunchOverrides) {
    let home_dir = resolve_home_dir();
    let stdin_is_terminal = std::io::stdin().is_terminal();
    let skip_env = std::env::var(agent_desk_core::shell_env::SKIP_SHELL_ENV_VAR).ok();
    let shell_path = std::env::var("SHELL").ok();
    let current_path = std::env::var("PATH").ok();
    if let Some(merged_path) = agent_desk_core::shell_env::resolve_gui_shell_path(
        &home_dir,
        stdin_is_terminal,
        skip_env.as_deref(),
        shell_path.as_deref(),
        current_path.as_deref(),
    ) {
        // SAFETY: run_gui_app executes on the main thread before Application::new()
        // or any worker thread is spawned.
        unsafe {
            std::env::set_var("PATH", merged_path);
        }
    }

    Application::new()
        .with_assets(crate::icons::AgentDeskAssets)
        .run(move |cx: &mut App| {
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
            let home_dir = resolve_home_dir();
            let paths = WorkspacePaths::from_home(&home_dir);
            let settings_store = SettingsStore::open(default_state_db_path(&home_dir))
                .ok()
                .map(Arc::new);
            if let Some(store) = settings_store.as_deref()
                && let Err(err) = ensure_default_labels_seeded(store, &paths, now_epoch_ms())
            {
                eprintln!("warning: failed to seed default labels: {err}");
            }
            let initial_auto_approve = settings_store
                .as_deref()
                .and_then(|store| store.get_auto_approve_config().ok())
                .unwrap_or_default();
            let auto_approve = Arc::new(AutoApproveManager::new(initial_auto_approve));
            let (acp_runtime, acp_rx) = AgentRuntime::from_all_configs(
                AcpConfig::default_antigravity(Some(&home_dir)),
                Some(AcpConfig::default_cline(Some(&home_dir))),
                Some(AcpConfig::default_cursor(Some(&home_dir))),
                Some(AcpConfig::default_devin(Some(&home_dir))),
                Some(AcpConfig::default_opencode(Some(&home_dir))),
                Some(CodexConfig::default_codex(Some(&home_dir))),
                Some(Arc::clone(&auto_approve)),
            );
            let acp_manager = Arc::new(acp_runtime);
            if let Some(store) = settings_store.as_ref() {
                acp_manager.attach_settings_store(Arc::clone(store));
                let _ = agent_desk_core::message_order::normalize_loaded_multi_agent_sessions(
                    store,
                    now_epoch_ms(),
                );
                acp_manager.seed_models_catalog(load_cached_model_catalog(store));
            }
            let resolver_paths = paths.clone();
            acp_manager.set_subagent_resolver(Arc::new(move |conversation_id: &str| {
                resolve_subagent_parent_with_name(&resolver_paths, conversation_id)
                    .ok()
                    .flatten()
                    .map(
                        |(parent_session_id, subagent_name)| ResolvedSubagentParent {
                            parent_session_id,
                            subagent_name,
                        },
                    )
            }));

            let persisted_server_settings = settings_store
                .as_deref()
                .and_then(|store| store.get_remote_server_settings().ok())
                .flatten();
            let cli_overrides = ServerConfigOverrides {
                port: overrides.port,
                token: overrides.token,
                roots: overrides.roots,
                name: overrides.name,
                tunnel: overrides.tunnel,
            };
            let server_config = resolve_server_config_with_precedence(
                persisted_server_settings.as_ref(),
                |key| std::env::var(key).ok(),
                &cli_overrides,
                Some(&home_dir),
            );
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
                Arc::clone(&auto_approve),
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
                    // Full-width 38px top bar (37px inner + 1px bottom border)
                    // centers controls at y=18.5; native AppKit buttons are 16pt tall.
                    titlebar: Some(TitlebarOptions {
                        title: Some(app_info.name.into()),
                        appears_transparent: true,
                        traffic_light_position: Some(point(
                            px(14.0),
                            px((crate::shell_layout::TITLEBAR_BAND_HEIGHT - 1.0 - 16.0) / 2.0),
                        )),
                    }),
                    window_min_size: Some(size(
                        px(crate::shell_layout::WINDOW_MIN_WIDTH),
                        px(crate::shell_layout::WINDOW_MIN_HEIGHT),
                    )),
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
                            Arc::clone(&auto_approve),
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
    fn app_keybindings_register_all_five_global_shortcuts() {
        let bindings = app_keybindings();
        let expected = [
            ("cmd-q", Quit::name_for_type()),
            ("cmd-w", CloseWindow::name_for_type()),
            ("cmd-r", ReloadWorkspace::name_for_type()),
            ("cmd-b", ToggleSidebar::name_for_type()),
            ("cmd-alt-b", ToggleRightPane::name_for_type()),
            ("cmd-k", ToggleSpotlight::name_for_type()),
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
            Some(("Toggle Right Sidebar", ToggleRightPane::name_for_type())),
            Some(("Quick Search (Spotlight)", ToggleSpotlight::name_for_type())),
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

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn parse_cli_command_handles_gui_and_macos_psn_flags() {
        assert_eq!(
            parse_cli_command(&s(&[])),
            Ok(CliCommand::Gui(GuiLaunchOverrides::default()))
        );
        assert_eq!(
            parse_cli_command(&s(&["-psn_0_12345"])),
            Ok(CliCommand::Gui(GuiLaunchOverrides::default()))
        );
        assert_eq!(
            parse_cli_command(&s(&["-psn_0_999", "hook", "Stop"])),
            Ok(CliCommand::Hook {
                event: "Stop".to_string()
            })
        );
    }

    #[test]
    fn parse_cli_command_handles_hook_subcommand() {
        assert_eq!(
            parse_cli_command(&s(&["hook"])),
            Ok(CliCommand::Hook {
                event: "PreToolUse".to_string()
            })
        );
        assert_eq!(
            parse_cli_command(&s(&["hook", "Stop"])),
            Ok(CliCommand::Hook {
                event: "Stop".to_string()
            })
        );
        assert!(parse_cli_command(&s(&["hook", "Stop", "extra"])).is_err());
        assert!(parse_cli_command(&s(&["hook", "   "])).is_err());
    }

    #[test]
    fn parse_cli_command_handles_install_and_uninstall_hooks() {
        assert_eq!(
            parse_cli_command(&s(&["install-hooks"])),
            Ok(CliCommand::InstallHooks { port: None })
        );
        assert_eq!(
            parse_cli_command(&s(&["install-hooks", "--port", "7421"])),
            Ok(CliCommand::InstallHooks { port: Some(7421) })
        );
        assert_eq!(
            parse_cli_command(&s(&["install-hooks", "--port=7421"])),
            Ok(CliCommand::InstallHooks { port: Some(7421) })
        );
        assert!(parse_cli_command(&s(&["install-hooks", "--port", "0"])).is_err());
        assert!(parse_cli_command(&s(&["install-hooks", "--port=0"])).is_err());
        assert!(parse_cli_command(&s(&["install-hooks", "--port", "abc"])).is_err());
        assert!(parse_cli_command(&s(&["install-hooks", "--port"])).is_err());
        assert!(parse_cli_command(&s(&["install-hooks", "--unknown"])).is_err());

        assert_eq!(
            parse_cli_command(&s(&["uninstall-hooks"])),
            Ok(CliCommand::UninstallHooks)
        );
        assert!(parse_cli_command(&s(&["uninstall-hooks", "extra"])).is_err());
    }

    #[test]
    fn parse_cli_command_handles_help_and_unknown_subcommands() {
        assert_eq!(parse_cli_command(&s(&["--help"])), Ok(CliCommand::Help));
        assert_eq!(parse_cli_command(&s(&["-h"])), Ok(CliCommand::Help));
        assert_eq!(parse_cli_command(&s(&["help"])), Ok(CliCommand::Help));
        assert!(parse_cli_command(&s(&["unknown-cmd"])).is_err());
    }

    #[test]
    fn parse_cli_command_handles_gui_and_up_launch_overrides() {
        assert_eq!(
            parse_cli_command(&s(&[
                "up",
                "--port",
                "8420",
                "--token",
                "PIN-1234",
                "--roots",
                "~/a, /opt/b",
                "--name",
                "Mac Studio",
                "--tunnel",
            ])),
            Ok(CliCommand::Gui(GuiLaunchOverrides {
                port: Some(8420),
                token: Some("PIN-1234".to_string()),
                roots: Some(vec!["~/a".to_string(), "/opt/b".to_string()]),
                name: Some("Mac Studio".to_string()),
                tunnel: true,
            }))
        );

        assert_eq!(
            parse_cli_command(&s(&[
                "-psn_0_42",
                "--port=9000",
                "--token=MYPIN",
                "--roots=/tmp/r1",
                "--name=Desk",
            ])),
            Ok(CliCommand::Gui(GuiLaunchOverrides {
                port: Some(9000),
                token: Some("MYPIN".to_string()),
                roots: Some(vec!["/tmp/r1".to_string()]),
                name: Some("Desk".to_string()),
                tunnel: false,
            }))
        );

        // Invalid / duplicate flags rejected.
        assert!(parse_cli_command(&s(&["up", "--port", "0"])).is_err());
        assert!(parse_cli_command(&s(&["up", "--port", "7420", "--port=8000"])).is_err());
        assert!(parse_cli_command(&s(&["--token"])).is_err());
        assert!(parse_cli_command(&s(&["up", "--bogus"])).is_err());
        assert!(parse_cli_command(&s(&["up", "extra-positional"])).is_err());
    }
}
