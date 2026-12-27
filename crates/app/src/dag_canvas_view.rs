//! GPUI renderer for the Desktop Feature DAG Node Graph Canvas and right-hand node Inspector.
//!
//! All geometry, auto-layout, drag, pan/zoom, hit-testing, and cycle checks live in
//! [`crate::dag_canvas_state::DagCanvasState`]. This module only builds layout elements, draws
//! the dot grid and Bezier dependency wires via `gpui::canvas`, and attaches `cx.listener(...)`
//! callbacks.

use agent_desk_core::feature::{Feature, FeatureTask, FeatureTaskStatus};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, Bounds, Context, CursorStyle, Div, FontWeight, MouseButton, PathBuilder, Pixels,
    Point, Rgba, ScrollDelta, SharedString, canvas, div, fill, point, prelude::*, px, size,
};

use crate::dag_canvas_state::{
    DagCanvasEdge, DagCanvasNode, DagCanvasState, MAX_ZOOM, MIN_ZOOM, NODE_HEIGHT, NODE_WIDTH,
    bezier_points,
};
use crate::markdown::render_markdown_compact;
use crate::theme::ThemeTokens;
use crate::view::AgentDeskView;

const CANVAS_HEIGHT_PX: f32 = 480.0;

fn status_dot_color(status: FeatureTaskStatus, p: &ThemeTokens) -> Rgba {
    match status {
        FeatureTaskStatus::Done => p.status_positive,
        FeatureTaskStatus::Doing => p.accent_primary,
        FeatureTaskStatus::Review => p.accent_amber,
        FeatureTaskStatus::Failed => p.status_negative,
        FeatureTaskStatus::Reopen => p.accent_amber,
        FeatureTaskStatus::Draft | FeatureTaskStatus::Todo => p.text_muted,
    }
}

fn status_label(status: FeatureTaskStatus) -> &'static str {
    match status {
        FeatureTaskStatus::Draft => "Draft",
        FeatureTaskStatus::Todo => "Todo",
        FeatureTaskStatus::Reopen => "Reopen",
        FeatureTaskStatus::Doing => "Doing",
        FeatureTaskStatus::Review => "Review",
        FeatureTaskStatus::Done => "Done",
        FeatureTaskStatus::Failed => "Failed",
    }
}

fn toolbar_btn(
    id: impl Into<String>,
    label: impl Into<String>,
    active: bool,
    disabled: bool,
    p: &ThemeTokens,
) -> gpui::Stateful<Div> {
    let bg = if active { p.bg_raised } else { p.bg_card };
    let border = if active {
        p.accent_primary
    } else {
        p.border_hairline
    };
    let fg = if disabled {
        p.text_muted
    } else if active {
        p.accent_primary
    } else {
        p.text_primary
    };
    div()
        .id(SharedString::from(id.into()))
        .px(px(9.0))
        .py(px(4.5))
        .rounded(px(6.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .flex_shrink_0()
        .when(!disabled, |el| {
            el.cursor_pointer().hover(|h| h.bg(p.bg_hover))
        })
        .child(label.into())
}

struct NodeCardState<'a> {
    selected: bool,
    dragging: bool,
    wire_hover: Option<bool>,
    locked: bool,
    feature_id: &'a str,
}

fn render_edge_canvas(
    canvas_state: &DagCanvasState,
    connecting_wire: Option<(f32, f32, f32, f32, bool)>,
    p: &ThemeTokens,
) -> AnyElement {
    let edges = canvas_state.edges.clone();
    let selected_edge = canvas_state.selected_edge.clone();
    let selected_task_id = canvas_state.selected_task_id.clone();
    let pan_x = canvas_state.pan_x;
    let pan_y = canvas_state.pan_y;
    let zoom = canvas_state.zoom;
    let stage_bounds = canvas_state.stage_bounds.clone();
    let grid_dot_color = p.border_hairline;
    let normal_color = p.border_strong;
    let connected_color = p.accent_primary;
    let selected_color = p.accent_primary;
    let valid_wire_color = p.status_positive;
    let invalid_wire_color = p.status_negative;

    canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let origin_x: f32 = bounds.origin.x.into();
            let origin_y: f32 = bounds.origin.y.into();
            let width: f32 = bounds.size.width.into();
            let height: f32 = bounds.size.height.into();
            stage_bounds.set((origin_x, origin_y, width, height));

            // Subtle dot grid synced with pan/zoom for spatial orientation.
            let grid_step = (28.0 * zoom).clamp(14.0, 56.0);
            if grid_step >= 12.0 && width > 0.0 && height > 0.0 {
                let start_x = pan_x.rem_euclid(grid_step);
                let start_y = pan_y.rem_euclid(grid_step);
                let dot_size = (1.6 * zoom.clamp(0.75, 1.2)).max(1.2);
                let mut gx = start_x;
                while gx < width {
                    let mut gy = start_y;
                    while gy < height {
                        window.paint_quad(fill(
                            Bounds {
                                origin: point(px(origin_x + gx), px(origin_y + gy)),
                                size: size(px(dot_size), px(dot_size)),
                            },
                            grid_dot_color,
                        ));
                        gy += grid_step;
                    }
                    gx += grid_step;
                }
            }

            let to_window = |cx: f32, cy: f32| -> Point<Pixels> {
                point(
                    px(origin_x + cx * zoom + pan_x),
                    px(origin_y + cy * zoom + pan_y),
                )
            };

            for edge in &edges {
                let pts = bezier_points(edge, 28);
                if pts.len() < 2 {
                    continue;
                }
                let is_selected = selected_edge
                    .as_ref()
                    .is_some_and(|(f, t)| f == &edge.from_id && t == &edge.to_id);
                let is_connected_to_selected = selected_task_id
                    .as_deref()
                    .is_some_and(|sid| sid == edge.from_id || sid == edge.to_id);
                let stroke_width = if is_selected {
                    2.6
                } else if is_connected_to_selected {
                    2.1
                } else {
                    1.5
                };
                let color = if is_selected || is_connected_to_selected {
                    if is_selected {
                        selected_color
                    } else {
                        connected_color
                    }
                } else {
                    normal_color
                };

                let mut builder = PathBuilder::stroke(px(stroke_width));
                builder.move_to(to_window(pts[0].0, pts[0].1));
                for &(px_x, px_y) in pts.iter().skip(1) {
                    builder.line_to(to_window(px_x, px_y));
                }
                if let Ok(path) = builder.build() {
                    window.paint_path(path, color);
                }

                // Tangent-aligned arrowhead at target input port.
                let tip = to_window(pts[pts.len() - 1].0, pts[pts.len() - 1].1);
                let prev = to_window(pts[pts.len() - 2].0, pts[pts.len() - 2].1);
                let tx: f32 = (tip.x - prev.x).into();
                let ty: f32 = (tip.y - prev.y).into();
                let tlen = (tx * tx + ty * ty).sqrt();
                let (ux, uy) = if tlen > 0.001 {
                    (tx / tlen, ty / tlen)
                } else {
                    (1.0, 0.0)
                };
                let nx = -uy;
                let ny = ux;
                let arrow_len = (6.5 * zoom.clamp(0.65, 1.2)).max(4.5);
                let wing = arrow_len * 0.58;
                let mut arrow = PathBuilder::stroke(px(stroke_width));
                arrow.move_to(point(
                    tip.x - px(ux * arrow_len - nx * wing),
                    tip.y - px(uy * arrow_len - ny * wing),
                ));
                arrow.line_to(tip);
                arrow.line_to(point(
                    tip.x - px(ux * arrow_len + nx * wing),
                    tip.y - px(uy * arrow_len + ny * wing),
                ));
                if let Ok(arrow_path) = arrow.build() {
                    window.paint_path(arrow_path, color);
                }
            }

            if let Some((fx, fy, tx, ty, is_valid)) = connecting_wire {
                let preview = DagCanvasEdge {
                    from_id: String::new(),
                    to_id: String::new(),
                    from_x: fx,
                    from_y: fy,
                    to_x: tx,
                    to_y: ty,
                };
                let pts = bezier_points(&preview, 24);
                if pts.len() >= 2 {
                    let mut builder = PathBuilder::stroke(px(2.2));
                    builder.move_to(to_window(pts[0].0, pts[0].1));
                    for &(px_x, px_y) in pts.iter().skip(1) {
                        builder.line_to(to_window(px_x, px_y));
                    }
                    if let Ok(path) = builder.build() {
                        window.paint_path(
                            path,
                            if is_valid {
                                valid_wire_color
                            } else {
                                invalid_wire_color
                            },
                        );
                    }
                }
            }
        },
    )
    .size_full()
    .into_any_element()
}

fn render_node_card(
    node: &DagCanvasNode,
    card_state: NodeCardState<'_>,
    canvas_state: &DagCanvasState,
    p: &ThemeTokens,
    cx: &mut Context<AgentDeskView>,
) -> AnyElement {
    let NodeCardState {
        selected,
        dragging,
        wire_hover,
        locked,
        feature_id,
    } = card_state;
    let zoom = canvas_state.zoom.clamp(MIN_ZOOM, MAX_ZOOM);
    let (sx, sy) = canvas_state.canvas_to_screen(node.x, node.y);
    let card_w = NODE_WIDTH * zoom;
    let card_h = NODE_HEIGHT * zoom;

    // Scale internal metrics smoothly with zoom so nodes stay crisp down to MIN_ZOOM.
    let s = zoom.clamp(0.48, 1.25);
    let pad_x = (11.0 * s).max(5.0);
    let pad_y = (9.0 * s).max(4.0);
    let radius = (10.0 * s).max(5.0);
    let title_size = (12.0 * s).max(8.5);
    let meta_size = (10.0 * s).max(7.2);
    let dot_size = (7.5 * s).max(4.5);
    let chip_px = (5.0 * s).max(2.5);
    let chip_py = (1.5 * s).max(0.5);
    let row_gap = (5.0 * s).max(2.5);
    let port_size = (11.0 * s).max(7.0);
    let port_offset = -port_size * 0.5;
    let show_agent_chip = zoom >= 0.56;

    let tid_drag = node.task_id.clone();
    let tid_wire = node.task_id.clone();
    let tid_drop = node.task_id.clone();
    let fid_drop = feature_id.to_string();
    let fid_save = feature_id.to_string();

    let border_color = match wire_hover {
        Some(true) => p.status_positive,
        Some(false) => p.status_negative,
        None if selected || dragging => p.accent_primary,
        None => p.border_strong,
    };
    let card_bg = if selected || dragging {
        p.bg_raised
    } else {
        p.bg_card
    };
    let dot_color = status_dot_color(node.status, p);

    div()
        .id(SharedString::from(format!("dag-node-{}", node.task_id)))
        .absolute()
        .left(px(sx))
        .top(px(sy))
        .w(px(card_w))
        .h(px(card_h))
        .rounded(px(radius))
        .bg(card_bg)
        .border_1()
        .border_color(border_color)
        .cursor(if dragging {
            CursorStyle::ClosedHand
        } else {
            CursorStyle::OpenHand
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &gpui::MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                let pos_x: f32 = ev.position.x.into();
                let pos_y: f32 = ev.position.y.into();
                this.state
                    .features
                    .dag_canvas
                    .begin_node_drag(&tid_drag, pos_x, pos_y);
                cx.notify();
            }),
        )
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |this, _ev, _window, cx| {
                cx.stop_propagation();
                if this.state.features.dag_canvas.connecting_wire.is_some() {
                    if let Some(res) = this.state.features.dag_canvas.finish_wire_drag() {
                        match res {
                            Ok((src, _dst)) => {
                                this.handle_dag_canvas_connect_wire(
                                    fid_drop.clone(),
                                    src,
                                    tid_drop.clone(),
                                    cx,
                                );
                            }
                            Err(msg) => {
                                this.state.features.dag_canvas.error_banner = Some(msg);
                            }
                        }
                    }
                    cx.notify();
                    return;
                }
                if let Some((tid, layout)) = this.state.features.dag_canvas.finish_node_drag() {
                    this.handle_dag_canvas_save_layout(fid_save.clone(), tid, layout, cx);
                }
                cx.notify();
            }),
        )
        // Clipped inner content container so text/chips never bleed outside node borders.
        .child(
            div()
                .size_full()
                .px(px(pad_x))
                .py(px(pad_y))
                .overflow_hidden()
                .flex()
                .flex_col()
                .justify_between()
                .gap(px(row_gap))
                // Top row: status dot + title
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .gap(px(row_gap))
                        .child(
                            div()
                                .w(px(dot_size))
                                .h(px(dot_size))
                                .rounded_full()
                                .bg(dot_color)
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_size(px(title_size))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .truncate()
                                .child(node.title.clone()),
                        ),
                )
                // Bottom row: wave + agent + status chips
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(row_gap))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .overflow_hidden()
                                .flex()
                                .items_center()
                                .gap(px(row_gap))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(chip_px))
                                        .py(px(chip_py))
                                        .rounded(px((4.0 * s).max(2.5)))
                                        .bg(p.bg_deep)
                                        .text_size(px(meta_size))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_secondary)
                                        .child(format!("W{}", node.wave_index.saturating_add(1))),
                                )
                                .when(show_agent_chip, |el| {
                                    el.child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .px(px(chip_px))
                                            .py(px(chip_py))
                                            .rounded(px((4.0 * s).max(2.5)))
                                            .bg(p.bg_deep)
                                            .text_size(px(meta_size))
                                            .text_color(p.accent_primary)
                                            .truncate()
                                            .child(node.agent_label.clone()),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(meta_size))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(dot_color)
                                .child(status_label(node.status)),
                        ),
                ),
        )
        // Left input port
        .child(
            div()
                .id(SharedString::from(format!("dag-in-{}", node.task_id)))
                .absolute()
                .left(px(port_offset))
                .top(px(card_h * 0.5 + port_offset))
                .w(px(port_size))
                .h(px(port_size))
                .rounded_full()
                .bg(p.bg_card)
                .border_2()
                .border_color(match wire_hover {
                    Some(true) => p.status_positive,
                    Some(false) => p.status_negative,
                    None => p.border_strong,
                }),
        )
        // Right output port (drag to connect)
        .child(
            div()
                .id(SharedString::from(format!("dag-out-{}", node.task_id)))
                .absolute()
                .right(px(port_offset))
                .top(px(card_h * 0.5 + port_offset))
                .w(px(port_size))
                .h(px(port_size))
                .rounded_full()
                .bg(if locked {
                    p.text_muted
                } else {
                    p.accent_primary
                })
                .border_2()
                .border_color(p.bg_card)
                .when(!locked, |el| {
                    el.cursor(CursorStyle::PointingHand).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _ev, _window, cx| {
                            cx.stop_propagation();
                            this.state.features.dag_canvas.begin_wire_drag(&tid_wire);
                            cx.notify();
                        }),
                    )
                }),
        )
        .into_any_element()
}

fn render_inspector_panel(
    feature: &Feature,
    task: &FeatureTask,
    locked: bool,
    p: &ThemeTokens,
    cx: &mut Context<AgentDeskView>,
) -> Div {
    let fid_run = feature.id.clone();
    let tid_run = task.id.clone();
    let has_session = !task.latest_session_id.trim().is_empty();
    let sid_open = task.latest_session_id.clone();
    let agent_label = task
        .agent_type
        .as_ref()
        .unwrap_or(&feature.default_agent)
        .as_str()
        .to_string();

    let mut deps_row = div().flex().flex_wrap().gap(px(4.0));
    if task.depends_on.is_empty() {
        deps_row = deps_row.child(
            div()
                .text_size(px(11.0))
                .text_color(p.text_muted)
                .child("Không có phụ thuộc"),
        );
    } else {
        for dep_id in &task.depends_on {
            let dep_title = feature
                .tasks
                .iter()
                .find(|t| t.id == *dep_id)
                .map(|t| t.title.clone())
                .unwrap_or_else(|| dep_id.clone());
            let fid_rm = feature.id.clone();
            let tid_rm = task.id.clone();
            let dep_rm = dep_id.clone();
            deps_row = deps_row.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .px(px(6.0))
                    .py(px(2.5))
                    .rounded(px(5.0))
                    .bg(p.bg_raised)
                    .border_1()
                    .border_color(p.border_hairline)
                    .text_size(px(10.5))
                    .text_color(p.text_primary)
                    .child(div().truncate().max_w(px(160.0)).child(dep_title))
                    .when(!locked, |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!(
                                    "dag-rm-dep-{}-{}",
                                    task.id, dep_id
                                )))
                                .cursor_pointer()
                                .text_color(p.text_muted)
                                .hover(|h| h.text_color(p.status_negative))
                                .child("×")
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    this.handle_dag_canvas_remove_edge(
                                        fid_rm.clone(),
                                        dep_rm.clone(),
                                        tid_rm.clone(),
                                        cx,
                                    );
                                })),
                        )
                    }),
            );
        }
    }

    let fallbacks_text = if task.fallback_agents.is_empty() {
        "Mặc định theo policy".to_string()
    } else {
        task.fallback_agents
            .iter()
            .map(|a| a.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };

    let dot_color = status_dot_color(task.status, p);

    div()
        .w(px(292.0))
        .h(px(CANVAS_HEIGHT_PX))
        .flex_shrink_0()
        .rounded(px(10.0))
        .bg(p.bg_card)
        .border_1()
        .border_color(p.border_strong)
        .overflow_hidden()
        .flex()
        .flex_col()
        // Fixed Header with Status Pill & Close button
        .child(
            div()
                .flex_shrink_0()
                .px(px(12.0))
                .py(px(10.0))
                .border_b_1()
                .border_color(p.border_hairline)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_secondary)
                                .child("Node Inspector"),
                        )
                        .child(
                            div()
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(px(4.0))
                                .bg(p.bg_deep)
                                .text_size(px(10.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(dot_color)
                                .child(status_label(task.status)),
                        ),
                )
                .child(
                    div()
                        .id("dag-inspector-close-btn")
                        .w(px(22.0))
                        .h(px(22.0))
                        .rounded(px(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(14.0))
                        .text_color(p.text_secondary)
                        .cursor_pointer()
                        .hover(|h| h.bg(p.bg_hover).text_color(p.text_primary))
                        .child("×")
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.state.features.dag_canvas.clear_selection();
                            cx.notify();
                        })),
                ),
        )
        // Scrollable Body
        .child(
            div()
                .id("dag-node-inspector-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(12.0))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child(task.title.clone()),
                )
                .when(!task.description.trim().is_empty(), |el| {
                    el.child(render_markdown_compact(
                        &task.description,
                        &format!("dag-task-desc-{}", task.id),
                        p,
                        p.text_secondary,
                    ))
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .pt(px(4.0))
                        .border_t_1()
                        .border_color(p.border_hairline)
                        .child(
                            div()
                                .text_size(px(10.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_muted)
                                .child("Agent / Model"),
                        )
                        .child(div().text_size(px(11.5)).text_color(p.text_primary).child(
                            if task.model.trim().is_empty() {
                                agent_label
                            } else {
                                format!("{agent_label} · {}", task.model)
                            },
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_size(px(10.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_muted)
                                .child("Fallback Agents"),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(p.text_secondary)
                                .child(fallbacks_text),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(10.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_muted)
                                .child("Depends On"),
                        )
                        .child(deps_row),
                ),
        )
        // Fixed Footer Actions
        .when(has_session || !locked, |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .px(px(12.0))
                    .py(px(9.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .flex_wrap()
                    .gap(px(6.0))
                    .when(has_session, |inner| {
                        inner.child(
                            toolbar_btn("dag-insp-open-session", "Open Session", false, false, p)
                                .on_click(cx.listener(move |this, _ev, window, cx| {
                                    this.handle_open_feature_session(&sid_open, false, window, cx);
                                })),
                        )
                    })
                    .when(!locked, |inner| {
                        inner.child(
                            toolbar_btn("dag-insp-run-task", "Run Task", true, false, p).on_click(
                                cx.listener(move |this, _ev, _window, cx| {
                                    this.handle_dag_canvas_run_task(
                                        fid_run.clone(),
                                        tid_run.clone(),
                                        cx,
                                    );
                                }),
                            ),
                        )
                    }),
            )
        })
}

/// Renders the interactive DAG Node Graph Canvas with toolbar and optional right-hand inspector.
pub fn render_dag_canvas_section(
    feature: &Feature,
    canvas_state: &DagCanvasState,
    locked: bool,
    p: &ThemeTokens,
    cx: &mut Context<AgentDeskView>,
) -> Div {
    let fid_auto = feature.id.clone();
    let fid_rm_edge = feature.id.clone();
    let zoom_pct = (canvas_state.zoom * 100.0).round() as i32;
    let can_zoom_out = canvas_state.zoom > MIN_ZOOM + 0.01;
    let can_zoom_in = canvas_state.zoom < MAX_ZOOM - 0.01;
    let selected_edge = canvas_state.selected_edge.clone();
    let is_panning = canvas_state.panning.is_some();
    let dragged_task_id = canvas_state
        .dragging_node
        .as_ref()
        .map(|d| d.task_id.as_str());
    let wire_hover_target = canvas_state
        .connecting_wire
        .as_ref()
        .and_then(|w| w.hover_target_id.as_deref().map(|tid| (tid, w.valid)));

    let connecting_wire = canvas_state.connecting_wire.as_ref().and_then(|wire| {
        let (fx, fy) = canvas_state.output_port_pos(&wire.from_id)?;
        Some((
            fx,
            fy,
            wire.cursor_canvas_x,
            wire.cursor_canvas_y,
            wire.valid,
        ))
    });

    let wire_error = canvas_state
        .connecting_wire
        .as_ref()
        .and_then(|w| w.validation_error.clone())
        .or_else(|| canvas_state.error_banner.clone());

    let toolbar = div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    toolbar_btn("dag-auto-layout-btn", "Auto Layout", false, false, p).on_click(
                        cx.listener(move |this, _ev, _window, cx| {
                            this.handle_dag_canvas_auto_layout(fid_auto.clone(), cx);
                            let (vw, vh) = this.state.features.dag_canvas.stage_size();
                            if vw > 1.0 && vh > 1.0 {
                                this.state.features.dag_canvas.fit_to_view(vw, vh);
                            }
                            cx.notify();
                        }),
                    ),
                )
                .child(
                    toolbar_btn("dag-fit-view-btn", "Fit", false, false, p).on_click(cx.listener(
                        |this, _ev, _window, cx| {
                            let (vw, vh) = this.state.features.dag_canvas.stage_size();
                            this.state.features.dag_canvas.fit_to_view(vw, vh);
                            cx.notify();
                        },
                    )),
                )
                .child(
                    toolbar_btn("dag-zoom-out-btn", "−", false, !can_zoom_out, p).when(
                        can_zoom_out,
                        |el| {
                            el.on_click(cx.listener(|this, _ev, _window, cx| {
                                let (vw, vh) = this.state.features.dag_canvas.stage_size();
                                let anchor_x = if vw > 1.0 { vw * 0.5 } else { 320.0 };
                                let anchor_y = if vh > 1.0 { vh * 0.5 } else { 220.0 };
                                let next = this.state.features.dag_canvas.zoom - 0.15;
                                this.state
                                    .features
                                    .dag_canvas
                                    .set_zoom_around(next, anchor_x, anchor_y);
                                cx.notify();
                            }))
                        },
                    ),
                )
                .child(
                    div()
                        .min_w(px(38.0))
                        .text_size(px(11.0))
                        .text_color(p.text_secondary)
                        .child(format!("{zoom_pct}%")),
                )
                .child(
                    toolbar_btn("dag-zoom-in-btn", "+", false, !can_zoom_in, p).when(
                        can_zoom_in,
                        |el| {
                            el.on_click(cx.listener(|this, _ev, _window, cx| {
                                let (vw, vh) = this.state.features.dag_canvas.stage_size();
                                let anchor_x = if vw > 1.0 { vw * 0.5 } else { 320.0 };
                                let anchor_y = if vh > 1.0 { vh * 0.5 } else { 220.0 };
                                let next = this.state.features.dag_canvas.zoom + 0.15;
                                this.state
                                    .features
                                    .dag_canvas
                                    .set_zoom_around(next, anchor_x, anchor_y);
                                cx.notify();
                            }))
                        },
                    ),
                )
                .child(
                    toolbar_btn("dag-reset-pan-btn", "Reset View", false, false, p).on_click(
                        cx.listener(|this, _ev, _window, cx| {
                            this.state.features.dag_canvas.reset_view();
                            cx.notify();
                        }),
                    ),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .when_some(selected_edge.clone(), |el, (from_id, to_id)| {
                    el.when(!locked, |inner| {
                        inner.child(
                            toolbar_btn("dag-delete-edge-btn", "Delete Edge", false, false, p)
                                .on_click(cx.listener(move |this, _ev, _window, cx| {
                                    this.handle_dag_canvas_remove_edge(
                                        fid_rm_edge.clone(),
                                        from_id.clone(),
                                        to_id.clone(),
                                        cx,
                                    );
                                })),
                        )
                    })
                })
                .when(locked, |el| {
                    el.child(
                        div()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .bg(p.bg_card)
                            .border_1()
                            .border_color(p.border_hairline)
                            .text_size(px(10.5))
                            .text_color(p.accent_amber)
                            .child("Đang chạy: khóa sửa dây nối"),
                    )
                }),
        );

    let mut stage = div()
        .id("dag-canvas-stage")
        .relative()
        .flex_1()
        .min_w_0()
        .h(px(CANVAS_HEIGHT_PX))
        .rounded(px(10.0))
        .bg(p.bg_page)
        .border_1()
        .border_color(p.border_hairline)
        .overflow_hidden()
        .cursor(if is_panning || dragged_task_id.is_some() {
            CursorStyle::ClosedHand
        } else {
            CursorStyle::OpenHand
        })
        .on_scroll_wheel(
            cx.listener(|this, ev: &gpui::ScrollWheelEvent, _window, cx| {
                let (dx, dy) = match ev.delta {
                    ScrollDelta::Pixels(delta) => (f32::from(delta.x), f32::from(delta.y)),
                    ScrollDelta::Lines(delta) => (delta.x * 24.0, delta.y * 24.0),
                };
                if ev.modifiers.control || ev.modifiers.platform {
                    let wx: f32 = ev.position.x.into();
                    let wy: f32 = ev.position.y.into();
                    let (sx, sy) = this.state.features.dag_canvas.window_to_stage(wx, wy);
                    let factor = 1.0 + (dy * 0.0025).clamp(-0.2, 0.2);
                    let next_zoom = this.state.features.dag_canvas.zoom * factor;
                    this.state
                        .features
                        .dag_canvas
                        .set_zoom_around(next_zoom, sx, sy);
                } else {
                    this.state.features.dag_canvas.pan_by(dx, dy);
                }
                cx.notify();
            }),
        )
        .on_mouse_move(cx.listener(|this, ev: &gpui::MouseMoveEvent, _window, cx| {
            let wx: f32 = ev.position.x.into();
            let wy: f32 = ev.position.y.into();

            // Safety valve: if the user released the mouse button outside the stage, end any
            // stuck drag/pan instead of leaving the node glued to the cursor.
            if ev.pressed_button != Some(MouseButton::Left)
                && (this.state.features.dag_canvas.dragging_node.is_some()
                    || this.state.features.dag_canvas.panning.is_some()
                    || this.state.features.dag_canvas.connecting_wire.is_some())
            {
                if let Some((tid, layout)) = this.state.features.dag_canvas.finish_node_drag() {
                    let fid = this
                        .state
                        .features
                        .selected_feature_id
                        .clone()
                        .unwrap_or_default();
                    this.handle_dag_canvas_save_layout(fid, tid, layout, cx);
                }
                this.state.features.dag_canvas.finish_pan();
                let _ = this.state.features.dag_canvas.finish_wire_drag();
                cx.notify();
                return;
            }

            let mut changed = this.state.features.dag_canvas.update_node_drag(wx, wy);
            if !changed {
                changed = this.state.features.dag_canvas.update_pan(wx, wy);
            }
            if this.state.features.dag_canvas.connecting_wire.is_some() {
                let (sx, sy) = this.state.features.dag_canvas.window_to_stage(wx, wy);
                this.state.features.dag_canvas.update_wire_drag(sx, sy);
                changed = true;
            }
            if changed {
                cx.notify();
            }
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |this, _ev, _window, cx| {
                if let Some((tid, layout)) = this.state.features.dag_canvas.finish_node_drag() {
                    this.handle_dag_canvas_save_layout(
                        this.state
                            .features
                            .selected_feature_id
                            .clone()
                            .unwrap_or_default(),
                        tid,
                        layout,
                        cx,
                    );
                    cx.notify();
                } else if this.state.features.dag_canvas.panning.is_some() {
                    let moved = this.state.features.dag_canvas.finish_pan();
                    if !moved {
                        this.state.features.dag_canvas.clear_selection();
                    }
                    cx.notify();
                } else if this.state.features.dag_canvas.connecting_wire.is_some() {
                    let _ = this.state.features.dag_canvas.finish_wire_drag();
                    cx.notify();
                }
            }),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &gpui::MouseDownEvent, _window, cx| {
                let wx: f32 = ev.position.x.into();
                let wy: f32 = ev.position.y.into();
                let (sx, sy) = this.state.features.dag_canvas.window_to_stage(wx, wy);
                let (cx_pos, cy_pos) = this.state.features.dag_canvas.screen_to_canvas(sx, sy);
                if let Some(edge) = this
                    .state
                    .features
                    .dag_canvas
                    .hit_test_edge(cx_pos, cy_pos, 10.0)
                {
                    this.state.features.dag_canvas.selected_edge = Some(edge);
                    this.state.features.dag_canvas.selected_task_id = None;
                } else {
                    this.state.features.dag_canvas.selected_edge = None;
                    this.state.features.dag_canvas.begin_pan(wx, wy);
                }
                cx.notify();
            }),
        )
        .child(render_edge_canvas(canvas_state, connecting_wire, p));

    for node in &canvas_state.nodes {
        let selected = canvas_state.selected_task_id.as_deref() == Some(node.task_id.as_str());
        let dragging = dragged_task_id == Some(node.task_id.as_str());
        let wire_hover = wire_hover_target.and_then(|(tid, valid)| {
            if tid == node.task_id {
                Some(valid)
            } else {
                None
            }
        });
        stage = stage.child(render_node_card(
            node,
            NodeCardState {
                selected,
                dragging,
                wire_hover,
                locked,
                feature_id: &feature.id,
            },
            canvas_state,
            p,
            cx,
        ));
    }

    // Quiet bottom-left interaction hint
    stage = stage.child(
        div()
            .absolute()
            .left(px(10.0))
            .bottom(px(8.0))
            .px(px(7.0))
            .py(px(2.5))
            .rounded(px(5.0))
            .bg(p.bg_card)
            .text_size(px(10.0))
            .text_color(p.text_muted)
            .child("Kéo node để di chuyển · Kéo nền để pan · Scroll / Ctrl+Scroll để zoom · Click lại node để ẩn chi tiết"),
    );

    let selected_task = canvas_state
        .selected_task_id
        .as_deref()
        .and_then(|sid| feature.tasks.iter().find(|t| t.id == sid));

    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(toolbar)
        .when_some(wire_error, |el, msg| {
            el.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(p.status_negative_surface)
                    .text_size(px(11.0))
                    .text_color(p.status_negative_ink)
                    .child(msg),
            )
        })
        .child(
            div()
                .flex()
                .gap(px(10.0))
                .items_start()
                .child(stage)
                .when_some(selected_task, |el, task| {
                    el.child(render_inspector_panel(feature, task, locked, p, cx))
                }),
        )
}
