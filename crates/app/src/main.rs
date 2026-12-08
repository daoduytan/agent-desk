mod view;

use agent_desk_core::AppInfo;
use agent_desk_server::ServerConfig;
use gpui::{
    App, AppContext, Application, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use view::{AgentDeskState, AgentDeskView};

fn main() {
    Application::new().run(|cx: &mut App| {
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let app_info = AppInfo::default();
        let server_config = ServerConfig::default();
        let bounds = Bounds::centered(None, size(px(720.0), px(480.0)), cx);

        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some(app_info.name.into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |_, cx| {
                cx.new(|_| AgentDeskView::new(AgentDeskState::new(app_info, server_config)))
            },
        )
        .expect("failed to open Agent Desk window");

        cx.activate(true);
    });
}
