use agent_desk_core::AppInfo;
use agent_desk_server::ServerConfig;
use gpui::{Context, FontWeight, IntoElement, Render, Window, div, prelude::*, px, rgb};

/// Pure UI state for the Stage 0 desktop window (tested without requiring a GPU context).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDeskState {
    pub app_info: AppInfo,
    pub server_config: ServerConfig,
    pub click_count: u64,
}

impl AgentDeskState {
    pub fn new(app_info: AppInfo, server_config: ServerConfig) -> Self {
        Self {
            app_info,
            server_config,
            click_count: 0,
        }
    }

    pub fn increment(&mut self) {
        self.click_count = self.click_count.saturating_add(1);
    }

    pub fn reset(&mut self) {
        self.click_count = 0;
    }

    pub fn counter_label(&self) -> String {
        format!("Clicks: {}", self.click_count)
    }
}

/// Minimal GPUI root view demonstrating `Entity`, `Render`, `cx.listener`, and `cx.notify`.
pub struct AgentDeskView {
    state: AgentDeskState,
}

impl AgentDeskView {
    pub fn new(state: AgentDeskState) -> Self {
        Self { state }
    }
}

impl Render for AgentDeskView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = format!(
            "{} v{}",
            self.state.app_info.name, self.state.app_info.version
        );
        let server_subtitle = format!("Server planned at {}", self.state.server_config.local_url());
        let counter_text = self.state.counter_label();

        div()
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(20.0))
            .p(px(32.0))
            .bg(rgb(0x18181b))
            .text_color(rgb(0xf4f4f5))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(0xa1a1aa))
                            .child(server_subtitle),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .p(px(16.0))
                    .rounded(px(10.0))
                    .bg(rgb(0x27272a))
                    .child(
                        div()
                            .min_w(px(110.0))
                            .text_base()
                            .font_weight(FontWeight::MEDIUM)
                            .child(counter_text),
                    )
                    .child(
                        div()
                            .id("increment-btn")
                            .px(px(14.0))
                            .py(px(8.0))
                            .rounded(px(8.0))
                            .bg(rgb(0x2563eb))
                            .hover(|style| style.bg(rgb(0x1d4ed8)))
                            .cursor_pointer()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xffffff))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.state.increment();
                                cx.notify();
                            }))
                            .child("+1 Click"),
                    )
                    .child(
                        div()
                            .id("reset-btn")
                            .px(px(14.0))
                            .py(px(8.0))
                            .rounded(px(8.0))
                            .bg(rgb(0x3f3f46))
                            .hover(|style| style.bg(rgb(0x52525b)))
                            .cursor_pointer()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xf4f4f5))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.state.reset();
                                cx.notify();
                            }))
                            .child("Reset"),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::AppInfo;
    use agent_desk_server::ServerConfig;

    #[test]
    fn counter_increments_and_resets() {
        let mut state = AgentDeskState::new(AppInfo::default(), ServerConfig::default());
        assert_eq!(state.click_count, 0);
        assert_eq!(state.counter_label(), "Clicks: 0");

        state.increment();
        state.increment();
        assert_eq!(state.click_count, 2);
        assert_eq!(state.counter_label(), "Clicks: 2");

        state.reset();
        assert_eq!(state.click_count, 0);
        assert_eq!(state.counter_label(), "Clicks: 0");
    }

    #[test]
    fn counter_saturates_at_u64_max() {
        let mut state = AgentDeskState::new(AppInfo::default(), ServerConfig::default());
        state.click_count = u64::MAX;
        state.increment();
        assert_eq!(state.click_count, u64::MAX);
    }
}
