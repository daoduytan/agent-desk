//! GPUI renderer for the Desktop Feature DAG Node Graph Canvas and right-hand node Inspector.
//!
//! All geometry, auto-layout, drag, pan/zoom, hit-testing, and cycle checks live in
//! [`crate::dag_canvas_state::DagCanvasState`]. This module only builds layout elements, draws
//! Bezier dependency wires via `gpui::canvas`, and attaches `cx.listener(...)` callbacks.

use agent_desk_core::feature::{Feature, FeatureTask, FeatureTaskStatus};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, Context, Div, FontWeight, MouseButton, PathBuilder, Pixels, Point, Rgba,
    SharedString, canvas, div, point, prelude::*, px,
};

use crate::dag_canvas_state::{
    DagCanvasEdge, DagCanvasNode, DagCanvasState, MAX_ZOOM, MIN_ZOOM, NODE_HEIGHT, NODE_WIDTH,
    bezier_points,
};
use crate::theme::ThemeTokens;
use crate::view::AgentDeskView;

const CANVAS_HEIGHT_PX: f32 = 460.0;
const PORT_SIZE_PX: f32 = 12.0;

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
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .when(!disabled, |el| {
            el.cursor_pointer().hover(|h| h.bg(p.bg_hover))
        })
        .child(label.into())
}

fn render_edge_canvas(
    edges: Vec<DagCanvasEdge>,
    selected_edge: Option<(String, String)>,
    connecting_wire: Option<(f32, f32, f32, f32, bool)>,
    pan_x: f32,
    pan_y: f32,
    zoom: f32,
    p: &ThemeTokens,
) -> AnyElement {
    let normal_color = p.border_strong;
    let selected_color = p.accent_primary;
    let valid_wire_color = p.status_positive;
    let invalid_wire_color = p.status_negative;

    canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let origin_x: f32 = bounds.origin.x.into();
            let origin_y: f32 = bounds.origin.y.into();

            let to_window = |cx: f32, cy: f32| -> Point<Pixels> {
                point(
                    px(origin_x + cx * zoom + pan_x),
                    px(origin_y + cy * zoom + pan_y),
                )
            };

            for edge in &edges {
                let pts = bezier_points(edge, 24);
                if pts.len() < 2 {
                    continue;
                }
                let is_selected = selected_edge
                    .as_ref()
                    .is_some_and(|(f, t)| f == &edge.from_id && t == &edge.to_id);
                let stroke_width = if is_selected { 2.6 } else { 1.75 };
                let color = if is_selected {
                    selected_color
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

                // Small arrowhead at target input port.
                let tip = to_window(edge.to_x, edge.to_y);
                let arrow_len = 6.0 * zoom.clamp(0.7, 1.3);
                let mut arrow = PathBuilder::stroke(px(stroke_width));
                arrow.move_to(point(tip.x - px(arrow_len), tip.y - px(arrow_len * 0.6)));
                arrow.line_to(tip);
                arrow.line_to(point(tip.x - px(arrow_len), tip.y + px(arrow_len * 0.6)));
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
                let pts = bezier_points(&preview, 20);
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
    selected: bool,
    locked: bool,
    canvas_state: &DagCanvasState,
    feature_id: &str,
    p: &ThemeTokens,
    cx: &mut Context<AgentDeskView>,
) -> AnyElement {
    let zoom = canvas_state.zoom;
    let (sx, sy) = canvas_state.canvas_to_screen(node.x, node.y);
    let card_w = NODE_WIDTH * zoom;
    let card_h = NODE_HEIGHT * zoom;
    let port_offset = -PORT_SIZE_PX * 0.5;

    let tid_select = node.task_id.clone();
    let tid_drag = node.task_id.clone();
    let tid_wire = node.task_id.clone();
    let tid_drop = node.task_id.clone();
    let fid_drop = feature_id.to_string();

    let border_color = if selected {
        p.accent_primary
    } else {
        p.border_hairline
    };
    let dot_color = status_dot_color(node.status, p);

    div()
        .id(SharedString::from(format!("dag-node-{}", node.task_id)))
        .absolute()
        .left(px(sx))
        .top(px(sy))
        .w(px(card_w))
        .h(px(card_h))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(9.0))
        .bg(p.bg_card)
        .border_1()
        .border_color(border_color)
        .flex()
        .flex_col()
        .justify_between()
        .cursor_pointer()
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
        .on_click(cx.listener(move |this, _ev, _window, cx| {
            this.state.features.dag_canvas.selected_task_id = Some(tid_select.clone());
            this.state.features.dag_canvas.selected_edge = None;
            cx.notify();
        }))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(move |this, _ev, _window, cx| {
                if let Some(ref wire) = this.state.features.dag_canvas.connecting_wire {
                    let from_id = wire.from_id.clone();
                    if let Some(res) = this.state.features.dag_canvas.finish_wire_drag() {
                        cx.stop_propagation();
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
                        let _ = from_id;
                        cx.notify();
                    }
                }
            }),
        )
        // Top row: status dot + title
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .w(px(8.0))
                        .h(px(8.0))
                        .rounded_full()
                        .bg(dot_color)
                        .flex_shrink_0(),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .truncate()
                        .child(node.title.clone()),
                ),
        )
        // Bottom row: wave + agent + status chips
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(4.0))
                .child(
                    div()
                        .px(px(5.0))
                        .py(px(1.5))
                        .rounded(px(4.0))
                        .bg(p.bg_raised)
                        .text_size(px(10.0))
                        .text_color(p.text_secondary)
                        .child(format!("W{}", node.wave_index.saturating_add(1))),
                )
                .child(
                    div()
                        .px(px(5.0))
                        .py(px(1.5))
                        .rounded(px(4.0))
                        .bg(p.bg_deep)
                        .text_size(px(10.0))
                        .text_color(p.accent_primary)
                        .truncate()
                        .child(node.agent_label.clone()),
                )
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(p.text_muted)
                        .child(status_label(node.status)),
                ),
        )
        // Left input port
        .child(
            div()
                .id(SharedString::from(format!("dag-in-{}", node.task_id)))
                .absolute()
                .left(px(port_offset))
                .top(px(card_h * 0.5 + port_offset))
                .w(px(PORT_SIZE_PX))
                .h(px(PORT_SIZE_PX))
                .rounded_full()
                .bg(p.bg_card)
                .border_2()
                .border_color(p.border_strong),
        )
        // Right output port (drag to connect)
        .child(
            div()
                .id(SharedString::from(format!("dag-out-{}", node.task_id)))
                .absolute()
                .right(px(port_offset))
                .top(px(card_h * 0.5 + port_offset))
                .w(px(PORT_SIZE_PX))
                .h(px(PORT_SIZE_PX))
                .rounded_full()
                .bg(if locked {
                    p.text_muted
                } else {
                    p.accent_primary
                })
                .border_2()
                .border_color(p.bg_card)
                .when(!locked, |el| {
                    el.cursor_pointer().on_mouse_down(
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
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .bg(p.bg_raised)
                    .border_1()
                    .border_color(p.border_hairline)
                    .text_size(px(10.5))
                    .text_color(p.text_primary)
                    .child(div().truncate().max_w(px(130.0)).child(dep_title))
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

    div()
        .w(px(250.0))
        .flex_shrink_0()
        .p(px(12.0))
        .rounded(px(10.0))
        .bg(p.bg_card)
        .border_1()
        .border_color(p.border_hairline)
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_secondary)
                        .child("Node Inspector"),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(status_dot_color(task.status, p))
                        .child(status_label(task.status)),
                ),
        )
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_primary)
                .child(task.title.clone()),
        )
        .when(!task.description.trim().is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.text_secondary)
                    .child(task.description.clone()),
            )
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .text_size(px(10.5))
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
                        .text_size(px(10.5))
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
                        .text_size(px(10.5))
                        .text_color(p.text_muted)
                        .child("Depends On"),
                )
                .child(deps_row),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(6.0))
                .when(has_session, |el| {
                    el.child(
                        toolbar_btn("dag-insp-open-session", "Open Session", false, false, p)
                            .on_click(cx.listener(move |this, _ev, window, cx| {
                                this.handle_open_feature_session(&sid_open, false, window, cx);
                            })),
                    )
                })
                .when(!locked, |el| {
                    el.child(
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
                        }),
                    ),
                )
                .child(
                    toolbar_btn("dag-zoom-out-btn", "−", false, !can_zoom_out, p).when(
                        can_zoom_out,
                        |el| {
                            el.on_click(cx.listener(|this, _ev, _window, cx| {
                                let next = this.state.features.dag_canvas.zoom - 0.15;
                                this.state
                                    .features
                                    .dag_canvas
                                    .set_zoom_around(next, 320.0, 220.0);
                                cx.notify();
                            }))
                        },
                    ),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.text_secondary)
                        .child(format!("{zoom_pct}%")),
                )
                .child(
                    toolbar_btn("dag-zoom-in-btn", "+", false, !can_zoom_in, p).when(
                        can_zoom_in,
                        |el| {
                            el.on_click(cx.listener(|this, _ev, _window, cx| {
                                let next = this.state.features.dag_canvas.zoom + 0.15;
                                this.state
                                    .features
                                    .dag_canvas
                                    .set_zoom_around(next, 320.0, 220.0);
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
        .h(px(CANVAS_HEIGHT_PX))
        .rounded(px(10.0))
        .bg(p.bg_page)
        .border_1()
        .border_color(p.border_hairline)
        .overflow_hidden()
        .on_mouse_move(cx.listener(|this, ev: &gpui::MouseMoveEvent, _window, cx| {
            let pos_x: f32 = ev.position.x.into();
            let pos_y: f32 = ev.position.y.into();
            let mut changed = this
                .state
                .features
                .dag_canvas
                .update_node_drag(pos_x, pos_y);
            if this.state.features.dag_canvas.connecting_wire.is_some() {
                this.state
                    .features
                    .dag_canvas
                    .update_wire_drag(pos_x, pos_y);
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
                } else if this.state.features.dag_canvas.connecting_wire.is_some() {
                    let _ = this.state.features.dag_canvas.finish_wire_drag();
                    cx.notify();
                }
            }),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &gpui::MouseDownEvent, _window, cx| {
                let sx: f32 = ev.position.x.into();
                let sy: f32 = ev.position.y.into();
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
                }
                cx.notify();
            }),
        )
        .child(render_edge_canvas(
            canvas_state.edges.clone(),
            canvas_state.selected_edge.clone(),
            connecting_wire,
            canvas_state.pan_x,
            canvas_state.pan_y,
            canvas_state.zoom,
            p,
        ));

    for node in &canvas_state.nodes {
        let selected = canvas_state.selected_task_id.as_deref() == Some(node.task_id.as_str());
        stage = stage.child(render_node_card(
            node,
            selected,
            locked,
            canvas_state,
            &feature.id,
            p,
            cx,
        ));
    }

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
