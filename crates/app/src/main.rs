mod state;
mod view;

use std::path::PathBuf;

use agent_desk_core::AppInfo;
use agent_desk_core::workspace::WorkspacePaths;
use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use view::AgentDeskView;

fn main() {
    Application::new().run(|cx: &mut App| {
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
            |window, cx| cx.new(|cx| AgentDeskView::new(paths, window, cx)),
        )
        .expect("failed to open Agent Desk window");

        cx.activate(true);
    });
}
