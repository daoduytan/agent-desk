//! GPUI rendering for the System Metrics breakdown popover anchored above the bottom bar.

use agent_desk_core::system_metrics::{ProcessMetric, format_cpu_percent, format_memory_bytes};
use gpui::{Context, Div, ElementId, FontWeight, MouseButton, Rgba, Stateful, div, prelude::*, px};

use crate::bottom_bar::BOTTOM_BAR_HEIGHT;
use crate::icons::{IconName, icon};
use crate::system_metrics_state::{ChildProcessActionState, resolve_child_action};
use crate::theme::ThemeTokens;
use crate::ui_kit;
use crate::view::AgentDeskView;

/// Preferred width of the System Metrics popover card (px).
pub(crate) const SYSTEM_METRICS_POPOVER_WIDTH_PX: f32 = 340.0;
/// Horizontal edge margin from the right side of the window (px).
pub(crate) const SYSTEM_METRICS_POPOVER_EDGE_MARGIN_PX: f32 = 10.0;
/// Vertical gap between the bottom status bar and the floating popover card (px).
pub(crate) const SYSTEM_METRICS_POPOVER_BOTTOM_GAP_PX: f32 = 6.0;
/// Maximum height for the scrollable child subprocess list (px).
pub(crate) const SYSTEM_METRICS_LIST_MAX_HEIGHT_PX: f32 = 240.0;

fn token_alpha(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

/// Formats the subprocess count label for the popover header and section summary.
pub(crate) fn format_subprocess_count_label(count: usize) -> String {
    match count {
        0 => "No subprocesses".to_string(),
        1 => "1 subprocess".to_string(),
        n => format!("{n} subprocesses"),
    }
}

fn display_process_name(proc_metric: &ProcessMetric) -> String {
    let trimmed = proc_metric.name.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else if proc_metric.is_self {
        "agent-desk".to_string()
    } else {
        format!("pid-{}", proc_metric.pid)
    }
}

fn render_summary_stat(label: &str, value: String, p: &ThemeTokens) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .px(px(9.0))
        .py(px(6.0))
        .rounded(px(7.0))
        .bg(p.bg_raised)
        .border_1()
        .border_color(p.border_hairline)
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(10.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_muted)
                .child(label.to_string()),
        )
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_primary)
                .truncate()
                .child(value),
        )
}

fn render_main_process_row(main: &ProcessMetric, p: &ThemeTokens) -> Stateful<Div> {
    let name = display_process_name(main);
    let cpu = format_cpu_percent(main.cpu_percent);
    let ram = format_memory_bytes(main.memory_bytes);

    div()
        .id("system-metrics-main-process-row")
        .w_full()
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(7.0))
        .bg(p.bg_raised)
        .border_1()
        .border_color(p.border_hairline)
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .w(px(22.0))
                .h(px(22.0))
                .rounded(px(6.0))
                .bg(token_alpha(p.accent_primary, 0.14))
                .border_1()
                .border_color(token_alpha(p.accent_primary, 0.30))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(icon(IconName::Activity, p.accent_primary, px(12.0))),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .truncate()
                                .child(name),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(4.5))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(token_alpha(p.accent_primary, 0.14))
                                .text_size(px(9.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.accent_primary)
                                .child("main"),
                        ),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(p.text_muted)
                        .child(format!("PID {}", main.pid)),
                ),
        )
        .child(
            div()
                .w(px(44.0))
                .flex_shrink_0()
                .flex()
                .justify_end()
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_secondary)
                .child(cpu),
        )
        .child(
            div()
                .w(px(62.0))
                .flex_shrink_0()
                .flex()
                .justify_end()
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_primary)
                .child(ram),
        )
}

fn render_subprocess_row(
    idx: usize,
    child: &ProcessMetric,
    action: ChildProcessActionState,
    p: &ThemeTokens,
    cx: &mut Context<AgentDeskView>,
) -> Stateful<Div> {
    let name = display_process_name(child);
    let cpu = format_cpu_percent(child.cpu_percent);
    let ram = format_memory_bytes(child.memory_bytes);
    let pid = child.pid;

    let mut row = div()
        .id(ElementId::named_usize("system-metrics-child-row", idx))
        .w_full()
        .px(px(14.0))
        .py(px(6.0))
        .border_b_1()
        .border_color(p.border_hairline)
        .flex()
        .items_center()
        .gap(px(8.0))
        .hover(|s| s.bg(p.bg_hover))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(11.0))
                .text_color(p.text_primary)
                .truncate()
                .child(name),
        )
        .child(
            div()
                .w(px(48.0))
                .flex_shrink_0()
                .flex()
                .justify_end()
                .text_size(px(10.5))
                .text_color(p.text_muted)
                .child(child.pid.to_string()),
        )
        .child(
            div()
                .w(px(40.0))
                .flex_shrink_0()
                .flex()
                .justify_end()
                .text_size(px(11.0))
                .text_color(p.text_secondary)
                .child(cpu),
        )
        .child(
            div()
                .w(px(58.0))
                .flex_shrink_0()
                .flex()
                .justify_end()
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_primary)
                .child(ram),
        );

    match action {
        ChildProcessActionState::None => {}
        ChildProcessActionState::Idle { .. } => {
            let stop_hover = token_alpha(p.status_negative, 0.24);
            let view_entity = cx.entity();
            row = row.child(
                div()
                    .id(ElementId::named_usize("system-metrics-stop-btn", idx))
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .hover(move |style| style.bg(stop_hover))
                    .cursor_pointer()
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.status_negative_ink)
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        view_entity.update(cx, |this, cx| {
                            this.handle_stop_idle_agent_process(pid, cx);
                        });
                    })
                    .child("Stop"),
            );
        }
        ChildProcessActionState::Busy { .. } => {
            row = row.child(
                div()
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_muted)
                    .child("Busy"),
            );
        }
    }

    row
}

fn render_subprocess_empty_state(p: &ThemeTokens) -> Div {
    div()
        .w_full()
        .px(px(20.0))
        .py(px(24.0))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .child(
            div()
                .w(px(30.0))
                .h(px(30.0))
                .rounded_full()
                .bg(p.bg_raised)
                .border_1()
                .border_color(p.border_hairline)
                .flex()
                .items_center()
                .justify_center()
                .child(icon(IconName::Terminal, p.text_muted, px(14.0))),
        )
        .child(
            div()
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_secondary)
                .child("No subprocesses running"),
        )
        .child(
            div()
                .text_size(px(10.5))
                .text_color(p.text_muted)
                .text_center()
                .child("Child processes spawned by agent-desk will appear here."),
        )
}

impl AgentDeskView {
    pub(crate) fn close_system_metrics_popover(&mut self, cx: &mut Context<Self>) {
        if self.system_metrics.popover_open {
            self.system_metrics.close_popover();
            cx.notify();
        }
    }

    /// Root-level floating System Metrics breakdown popover anchored above the
    /// right side of the bottom status bar.
    pub(crate) fn render_system_metrics_popover(
        &self,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let breakdown = self.system_metrics.breakdown();

        let (total_cpu_label, total_ram_label, subprocess_count_label, subprocess_count) =
            match &breakdown {
                Some(b) => (
                    format_cpu_percent(b.total_cpu_percent),
                    format_memory_bytes(b.total_memory_bytes),
                    format_subprocess_count_label(b.subprocesses.count),
                    b.subprocesses.count,
                ),
                None => ("—".to_string(), "—".to_string(), "—".to_string(), 0),
            };

        let header = div()
            .w_full()
            .px(px(14.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .flex_shrink_0()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .min_w_0()
                            .child(icon(IconName::Cpu, p.text_secondary, px(14.0)))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("System Metrics"),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.5))
                            .py(px(2.0))
                            .rounded_full()
                            .bg(p.bg_raised)
                            .border_1()
                            .border_color(p.border_hairline)
                            .text_size(px(10.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child(subprocess_count_label),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(render_summary_stat("Total CPU", total_cpu_label, p))
                    .child(render_summary_stat("Total RAM", total_ram_label, p))
                    .child(render_summary_stat(
                        "Subprocesses",
                        if breakdown.is_some() {
                            subprocess_count.to_string()
                        } else {
                            "—".to_string()
                        },
                        p,
                    )),
            );

        let mut card = div()
            .id("system-metrics-popover")
            .absolute()
            .bottom(px(BOTTOM_BAR_HEIGHT + SYSTEM_METRICS_POPOVER_BOTTOM_GAP_PX))
            .right(px(SYSTEM_METRICS_POPOVER_EDGE_MARGIN_PX))
            .w(px(SYSTEM_METRICS_POPOVER_WIDTH_PX))
            .bg(ui_kit::popover_menu_bg(p))
            .border_1()
            .border_color(p.border_strong)
            .rounded(px(12.0))
            .shadow_lg()
            .overflow_hidden()
            .flex()
            .flex_col()
            .text_color(p.text_primary)
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_click(|_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(header);

        if let Some(b) = breakdown {
            // Dedicated row for the main agent-desk process (`is_self`).
            let main_section = div()
                .w_full()
                .px(px(14.0))
                .py(px(9.0))
                .border_b_1()
                .border_color(p.border_hairline)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .flex_shrink_0()
                .child(
                    div()
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_muted)
                        .child("Main process"),
                )
                .child(render_main_process_row(&b.main_process, p));

            // Subprocess column header bar.
            let mut sub_header = div()
                .w_full()
                .px(px(14.0))
                .py(px(6.0))
                .border_b_1()
                .border_color(p.border_hairline)
                .bg(p.bg_deep)
                .flex()
                .items_center()
                .gap(px(8.0))
                .flex_shrink_0()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_muted)
                        .child(if b.subprocesses.count > 0 {
                            format!("Subprocesses ({})", b.subprocesses.count)
                        } else {
                            "Subprocesses".to_string()
                        }),
                );
            if !b.children.is_empty() {
                sub_header = sub_header
                    .child(
                        div()
                            .w(px(48.0))
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .text_size(px(10.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_muted)
                            .child("PID"),
                    )
                    .child(
                        div()
                            .w(px(40.0))
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .text_size(px(10.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_muted)
                            .child("CPU"),
                    )
                    .child(
                        div()
                            .w(px(58.0))
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .text_size(px(10.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_muted)
                            .child("RAM"),
                    );
            }

            // Height-capped scrollable list of child subprocesses sorted by RAM desc.
            let mut list = div()
                .id("system-metrics-subprocess-list")
                .w_full()
                .max_h(px(SYSTEM_METRICS_LIST_MAX_HEIGHT_PX))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .track_scroll(&self.system_metrics_scroll)
                .flex()
                .flex_col();

            if b.children.is_empty() {
                list = list.child(render_subprocess_empty_state(p));
            } else {
                let agent_processes = self.acp.running_process_infos();
                for (idx, child) in b.children.iter().enumerate() {
                    let action = resolve_child_action(child.pid, &agent_processes);
                    list = list.child(render_subprocess_row(idx, child, action, p, cx));
                }
            }

            card = card.child(main_section).child(sub_header).child(list);
        } else {
            card = card.child(
                div()
                    .w_full()
                    .px(px(20.0))
                    .py(px(28.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .child(icon(IconName::Activity, p.text_muted, px(18.0)))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("Collecting metrics…"),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(p.text_muted)
                            .text_center()
                            .child("Process CPU and memory samples will appear shortly."),
                    ),
            );
        }

        div()
            .id("system-metrics-backdrop")
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.close_system_metrics_popover(cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _event, _window, cx| {
                    this.close_system_metrics_popover(cx);
                    cx.stop_propagation();
                }),
            )
            .child(crate::motion::with_overlay_enter(
                card,
                "anim-system-metrics-popover",
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_subprocess_count_label_handles_zero_one_and_many() {
        assert_eq!(format_subprocess_count_label(0), "No subprocesses");
        assert_eq!(format_subprocess_count_label(1), "1 subprocess");
        assert_eq!(format_subprocess_count_label(4), "4 subprocesses");
    }

    #[test]
    fn display_process_name_falls_back_cleanly() {
        let self_proc = ProcessMetric {
            pid: 42,
            ppid: 1,
            name: "  ".to_string(),
            cpu_percent: None,
            memory_bytes: 0,
            is_self: true,
        };
        assert_eq!(display_process_name(&self_proc), "agent-desk");

        let child_proc = ProcessMetric {
            pid: 99,
            ppid: 42,
            name: "".to_string(),
            cpu_percent: None,
            memory_bytes: 0,
            is_self: false,
        };
        assert_eq!(display_process_name(&child_proc), "pid-99");
    }
}
