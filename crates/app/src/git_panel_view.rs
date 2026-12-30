//! Unified Git tab shell hosting the shared project/repository sidebar and
//! the 5 sub-tabs: Changes, Graph, Branches, Stash, and PR / MR.

use std::path::PathBuf;

use agent_desk_core::gitdiff::DiffFileStatus;
use agent_desk_core::gitops::branches::list_branches;
use agent_desk_core::gitops::commit::{list_commit_graph, read_commit_diff};
use agent_desk_core::gitops::graph::{CommitGraphRow, CommitRefBadge};
use gpui::{
    Bounds, Context, Div, ElementId, FontWeight, MouseButton, MouseDownEvent, PathBuilder, Pixels,
    Point, Rgba, SharedString, Stateful, Window, canvas, div, point, prelude::*, px, rgb,
};

use crate::git_panel_state::{
    DiffLineKind, GIT_SUB_TAB_ORDER, GRAPH_LANE_WIDTH_PX, GitSubTab, GraphRefBadgeStyle,
    classify_diff_line, classify_ref_badge_style, compute_incoming_lanes, filter_diff_for_file,
    format_ref_badge_label, format_short_parents, graph_canvas_width, graph_lane_center_x,
    graph_lane_color_hex, graph_max_active_lanes,
};
use crate::icons::{IconName, icon};
use crate::shell_layout::ResizeColumn;
use crate::theme::{ContentSurfaces, ThemeTokens};
use crate::top_bar::format_pr_badge;
use crate::ui_kit;
use crate::view::AgentDeskView;

const GRAPH_ROW_HEIGHT_PX: f32 = 34.0;
const GRAPH_NODE_RADIUS_PX: f32 = 3.5;
const GRAPH_MERGE_NODE_RADIUS_PX: f32 = 4.5;
const GRAPH_LINE_WIDTH_PX: f32 = 1.75;

fn tinted(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

fn sub_tab_icon(tab: GitSubTab) -> IconName {
    match tab {
        GitSubTab::Changes => IconName::FileDiff,
        GitSubTab::Graph => IconName::Activity,
        GitSubTab::Branches => IconName::GitBranch,
        GitSubTab::Stash => IconName::Package,
        GitSubTab::PullRequests => IconName::GitPullRequest,
    }
}

fn sub_tab_badge(tab: GitSubTab, open_pr_count: usize) -> Option<String> {
    match tab {
        GitSubTab::PullRequests => format_pr_badge(open_pr_count),
        GitSubTab::Changes | GitSubTab::Graph | GitSubTab::Branches | GitSubTab::Stash => None,
    }
}

fn ref_badge_colors(style: GraphRefBadgeStyle, p: &ThemeTokens) -> (Rgba, Rgba, Rgba) {
    match style {
        GraphRefBadgeStyle::Head => {
            let accent = rgb(0x3b82f6);
            (tinted(accent, 0.22), accent, accent)
        }
        GraphRefBadgeStyle::LocalBranch => {
            let accent = rgb(0x10b981);
            (tinted(accent, 0.16), tinted(accent, 0.45), accent)
        }
        GraphRefBadgeStyle::RemoteBranch => {
            let accent = rgb(0x38bdf8);
            (tinted(accent, 0.14), tinted(accent, 0.40), accent)
        }
        GraphRefBadgeStyle::Tag => {
            let accent = rgb(0xf59e0b);
            (tinted(accent, 0.16), tinted(accent, 0.45), accent)
        }
        GraphRefBadgeStyle::Stash => {
            let accent = rgb(0xa855f7);
            (tinted(accent, 0.16), tinted(accent, 0.45), accent)
        }
        GraphRefBadgeStyle::Other => (p.bg_raised, p.border_hairline, p.text_secondary),
    }
}

fn ref_badge_icon(style: GraphRefBadgeStyle) -> Option<IconName> {
    match style {
        GraphRefBadgeStyle::Head => Some(IconName::CircleDot),
        GraphRefBadgeStyle::LocalBranch => Some(IconName::GitBranch),
        GraphRefBadgeStyle::RemoteBranch => Some(IconName::Globe),
        GraphRefBadgeStyle::Tag => Some(IconName::Tag),
        GraphRefBadgeStyle::Stash => Some(IconName::Package),
        GraphRefBadgeStyle::Other => None,
    }
}

fn file_status_badge(status: &DiffFileStatus) -> (&'static str, Rgba) {
    match status {
        DiffFileStatus::Added => ("A", rgb(0x10b981)),
        DiffFileStatus::Deleted => ("D", rgb(0xef4444)),
        DiffFileStatus::Renamed => ("R", rgb(0x38bdf8)),
        DiffFileStatus::Modified => ("M", rgb(0xf59e0b)),
        DiffFileStatus::Untracked => ("U", rgb(0x10b981)),
    }
}

fn format_compact_date(date: &str) -> String {
    // ISO-8601 timestamps like `2026-12-30T10:15:00Z` -> `2026-12-30 10:15`
    if let Some((day, rest)) = date.split_once('T') {
        let time: String = rest.chars().take(5).collect();
        if time.len() == 5 {
            return format!("{day} {time}");
        }
        return day.to_string();
    }
    date.chars().take(16).collect()
}

fn render_ref_badge(badge: &CommitRefBadge, p: &ThemeTokens) -> Div {
    let style = classify_ref_badge_style(badge);
    let (bg, border, fg) = ref_badge_colors(style, p);
    let label = format_ref_badge_label(badge);

    let mut chip = div()
        .h(px(17.0))
        .px(px(5.0))
        .rounded(px(4.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .gap(px(3.0))
        .flex_shrink_0();

    if let Some(ico) = ref_badge_icon(style) {
        chip = chip.child(icon(ico, fg, px(10.0)));
    }

    chip.child(
        div()
            .text_size(px(10.0))
            .font_weight(if style == GraphRefBadgeStyle::Head {
                FontWeight::BOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(fg)
            .whitespace_nowrap()
            .child(label),
    )
}

fn stroke_line(window: &mut Window, from: Point<Pixels>, to: Point<Pixels>, color: Rgba, w: f32) {
    let mut builder = PathBuilder::stroke(px(w));
    builder.move_to(from);
    builder.line_to(to);
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

fn stroke_curve(window: &mut Window, from: Point<Pixels>, to: Point<Pixels>, color: Rgba, w: f32) {
    let mid_y = (f32::from(from.y) + f32::from(to.y)) * 0.5;
    let mut builder = PathBuilder::stroke(px(w));
    builder.move_to(from);
    builder.cubic_bezier_to(to, point(from.x, px(mid_y)), point(to.x, px(mid_y)));
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

fn paint_lane_dot(
    window: &mut Window,
    center: Point<Pixels>,
    radius: f32,
    fill: Rgba,
    ring_color: Option<Rgba>,
) {
    let d = radius * 2.0;
    let bounds = Bounds::new(
        point(
            px(f32::from(center.x) - radius),
            px(f32::from(center.y) - radius),
        ),
        gpui::size(px(d), px(d)),
    );
    window.paint_quad(gpui::quad(
        bounds,
        px(radius),
        fill,
        px(if ring_color.is_some() { 1.5 } else { 0.0 }),
        ring_color.unwrap_or(fill),
        gpui::BorderStyle::Solid,
    ));
}

fn render_graph_lane_cell(
    row: &CommitGraphRow,
    incoming_lanes: Vec<(usize, usize)>,
    canvas_w: f32,
    is_selected: bool,
    bg_ring: Rgba,
) -> impl IntoElement {
    let commit_lane = row.lane;
    let commit_color = rgb(graph_lane_color_hex(row.color_index));
    let is_merge = row.entry.parents.len() > 1;
    let edges = row.edges.clone();

    canvas(
        move |_bounds, _window, _cx| (),
        move |bounds, (), window, _cx| {
            let origin_x = f32::from(bounds.origin.x);
            let origin_y = f32::from(bounds.origin.y);
            let row_h = f32::from(bounds.size.height);
            let center_y = origin_y + row_h * 0.5;
            let bottom_y = origin_y + row_h;

            // 1. Incoming vertical segments from the row above into the center line.
            for (lane, color_idx) in &incoming_lanes {
                let x = origin_x + graph_lane_center_x(*lane);
                let color = rgb(graph_lane_color_hex(*color_idx));
                stroke_line(
                    window,
                    point(px(x), px(origin_y)),
                    point(px(x), px(center_y)),
                    color,
                    GRAPH_LINE_WIDTH_PX,
                );
            }

            // 2. Pass-through edges spanning the full height of this row.
            for edge in &edges {
                if edge.is_pass_through {
                    let x = origin_x + graph_lane_center_x(edge.from_lane);
                    let color = rgb(graph_lane_color_hex(edge.color_index));
                    stroke_line(
                        window,
                        point(px(x), px(origin_y)),
                        point(px(x), px(bottom_y)),
                        color,
                        GRAPH_LINE_WIDTH_PX,
                    );
                }
            }

            // 3. Outgoing edges from this row's commit node to parent lanes below.
            for edge in &edges {
                if edge.is_pass_through {
                    continue;
                }
                let from_x = origin_x + graph_lane_center_x(edge.from_lane);
                let to_x = origin_x + graph_lane_center_x(edge.to_lane);
                let color = rgb(graph_lane_color_hex(edge.color_index));
                let stroke_w = if edge.is_merge {
                    GRAPH_LINE_WIDTH_PX * 0.9
                } else {
                    GRAPH_LINE_WIDTH_PX
                };
                if (from_x - to_x).abs() < 0.5 {
                    stroke_line(
                        window,
                        point(px(from_x), px(center_y)),
                        point(px(to_x), px(bottom_y)),
                        color,
                        stroke_w,
                    );
                } else {
                    // Connect from the commit node center smoothly to the target lane at row bottom.
                    let start = if edge.from_lane == commit_lane {
                        point(px(from_x), px(center_y))
                    } else {
                        point(px(from_x), px(origin_y))
                    };
                    stroke_curve(
                        window,
                        start,
                        point(px(to_x), px(bottom_y)),
                        color,
                        stroke_w,
                    );
                }
            }

            // 4. Commit node circle.
            let node_x = origin_x + graph_lane_center_x(commit_lane);
            let node_radius = if is_merge {
                GRAPH_MERGE_NODE_RADIUS_PX
            } else {
                GRAPH_NODE_RADIUS_PX
            };
            let ring = if is_selected || is_merge {
                Some(bg_ring)
            } else {
                None
            };
            paint_lane_dot(
                window,
                point(px(node_x), px(center_y)),
                node_radius,
                commit_color,
                ring,
            );
        },
    )
    .w(px(canvas_w.max(GRAPH_LANE_WIDTH_PX)))
    .h_full()
    .flex_shrink_0()
}

impl AgentDeskView {
    /// Renders the unified Git tab shell:
    /// - Left Column 1: collapsible project/repository sidebar reusing the
    ///   GitForge sidebar layout and row helpers.
    /// - Right area: 5-sub-tab bar (`Changes`, `Graph`, `Branches`, `Stash`,
    ///   `PR / MR`) above the active sub-tab content.
    pub(crate) fn render_git_panel_view(
        &self,
        sidebar_w: f32,
        inbox_w: f32,
        surfaces: &ContentSurfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let active_tab = self.state.git_panel.active_tab;

        let mut root = div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .bg(surfaces.col3_bg)
            .flex()
            .flex_row();

        if !self.state.gitforge.sidebar_collapsed {
            let sidebar = if active_tab == GitSubTab::PullRequests {
                self.render_gitforge_sidebar_pane(sidebar_w, cx)
            } else {
                self.render_git_projects_sidebar_pane(sidebar_w, p, cx)
            };
            root = root.child(sidebar).child(
                ui_kit::column_resize_handle(
                    "column-resize-sidebar",
                    self.column_drag
                        .is_some_and(|drag| drag.column == ResizeColumn::Sidebar),
                    p,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                        this.on_column_resize_down(ResizeColumn::Sidebar, event, cx);
                    }),
                ),
            );
        }

        let content = match active_tab {
            GitSubTab::PullRequests => self.render_pull_requests_content(inbox_w, surfaces, cx),
            GitSubTab::Graph => self.render_git_graph_sub_tab(surfaces, p, cx),
            GitSubTab::Changes | GitSubTab::Branches | GitSubTab::Stash => {
                self.render_git_sub_tab_placeholder(active_tab, surfaces, p)
            }
        };

        root.child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .flex()
                .flex_col()
                .child(self.render_git_sub_tab_bar(active_tab, p, cx))
                .child(content),
        )
    }

    pub(crate) fn load_git_graph(&mut self, append: bool, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            self.state.git_panel.graph.clear_results();
            cx.notify();
            return;
        };

        if append {
            if !self.state.git_panel.graph.next_page() {
                return;
            }
            self.state.git_panel.graph.loading_more = true;
        } else {
            self.state.git_panel.graph.query.skip = 0;
            self.state.git_panel.graph.loading = true;
            self.state.git_panel.graph.loading_more = false;
        }
        self.state.git_panel.graph.error = None;
        let query = self.state.git_panel.graph.query.clone();
        let page_size = self.state.git_panel.graph.page_size();
        let expected_root = repo_root.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let path = PathBuf::from(&repo_root);
                    list_commit_graph(&path, None, &query)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref()
                    != Some(expected_root.as_str())
                {
                    return;
                }
                match result {
                    Ok(rows) => {
                        if append {
                            view.state.git_panel.graph.append_rows(rows, page_size);
                        } else {
                            view.state.git_panel.graph.set_rows(rows, page_size);
                        }
                    }
                    Err(err) => {
                        view.state.git_panel.graph.loading = false;
                        view.state.git_panel.graph.loading_more = false;
                        view.state.git_panel.graph.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn load_git_graph_branches(&mut self, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        let expected_root = repo_root.clone();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let path = PathBuf::from(&repo_root);
                    list_branches(&path, None)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref()
                    != Some(expected_root.as_str())
                {
                    return;
                }
                if let Ok(branches) = result {
                    view.state.git_panel.branches.set_branches(branches);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn select_git_graph_commit(&mut self, sha: String, cx: &mut Context<Self>) {
        if !self.state.git_panel.graph.select_commit(Some(sha.clone())) {
            return;
        }
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            self.state
                .git_panel
                .graph
                .set_diff_error(&sha, "No repository selected.");
            cx.notify();
            return;
        };
        let expected_root = repo_root.clone();
        let target_sha = sha.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let path = PathBuf::from(&repo_root);
                    read_commit_diff(&path, None, &target_sha)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref()
                    != Some(expected_root.as_str())
                {
                    return;
                }
                match result {
                    Ok(detail) => {
                        view.state.git_panel.graph.set_diff_preview(detail);
                    }
                    Err(err) => {
                        view.state
                            .git_panel
                            .graph
                            .set_diff_error(&sha, err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_git_sub_tab_bar(
        &self,
        active_tab: GitSubTab,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let open_pr_count = self.state.gitforge.open_pr_count;
        let mut bar = div()
            .id("git-panel-sub-tab-bar")
            .h(px(38.0))
            .w_full()
            .flex_shrink_0()
            .px(px(12.0))
            .bg(p.bg_deep)
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .gap(px(4.0));

        for (idx, tab) in GIT_SUB_TAB_ORDER.into_iter().enumerate() {
            let is_active = tab == active_tab;
            let mut btn = div()
                .id(ElementId::named_usize("git-panel-sub-tab", idx))
                .h(px(26.0))
                .px(px(10.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .flex_shrink_0()
                .cursor_pointer()
                .bg(if is_active {
                    p.bg_raised
                } else {
                    gpui::rgba(0x0000_0000)
                })
                .border_1()
                .border_color(if is_active {
                    p.border_strong
                } else {
                    gpui::rgba(0x0000_0000)
                })
                .hover(|s| if is_active { s } else { s.bg(p.bg_hover) })
                .child(icon(
                    sub_tab_icon(tab),
                    if is_active {
                        p.text_primary
                    } else {
                        p.text_secondary
                    },
                    px(13.0),
                ))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(if is_active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if is_active {
                            p.text_primary
                        } else {
                            p.text_secondary
                        })
                        .whitespace_nowrap()
                        .child(tab.label()),
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if this.state.git_panel.set_active_tab(tab) {
                        match tab {
                            GitSubTab::PullRequests => {
                                this.sync_gitforge_snapshot(cx);
                                this.load_gitforge_prs(false, cx);
                            }
                            GitSubTab::Graph => {
                                if this.state.git_panel.selected_repo_root.is_some()
                                    && this.state.git_panel.graph.rows.is_empty()
                                    && !this.state.git_panel.graph.loading
                                {
                                    this.load_git_graph(false, cx);
                                    this.load_git_graph_branches(cx);
                                }
                            }
                            GitSubTab::Changes | GitSubTab::Branches | GitSubTab::Stash => {}
                        }
                        cx.notify();
                    }
                }));

            if let Some(badge) = sub_tab_badge(tab, open_pr_count) {
                btn = btn.child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(10.5))
                        .text_color(p.text_muted)
                        .child(badge),
                );
            }

            bar = bar.child(btn);
        }

        bar
    }

    /// Reuses the GitForge sidebar layout and row helpers for local Git sub-tabs.
    fn render_git_projects_sidebar_pane(
        &self,
        sidebar_w: f32,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let projects = &self.state.snapshot.projects;
        let selected_id = self.state.git_panel.selected_project_id.as_deref();
        let selected_root = self.state.git_panel.selected_repo_root.as_deref();

        let count_meta = Some(SharedString::from(projects.len().to_string()));
        let mut content =
            div()
                .flex()
                .flex_col()
                .w_full()
                .gap(px(2.0))
                .child(ui_kit::section_header(
                    "git-sidebar-section-projects",
                    "Projects",
                    false,
                    count_meta,
                    None,
                    p,
                ));

        if projects.is_empty() {
            content = content.child(
                div()
                    .px(px(8.0))
                    .py(px(10.0))
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("No projects available yet."),
            );
        } else {
            for proj in projects {
                let proj_id = proj.id.clone();
                let proj_path = proj.path.clone();
                let proj_name = proj.name.clone();
                let is_active = selected_id == Some(proj.id.as_str())
                    || (selected_id.is_none()
                        && selected_root.is_some_and(|r| r == proj.path.as_str()));

                let icon_name = crate::sidebar_view::project_icon_name(
                    &self.state.project_appearance,
                    &proj_name,
                );
                let accent = crate::sidebar_view::project_color_name(
                    &self.state.project_appearance,
                    &proj_name,
                )
                .map(|c| crate::theme::label_color_tokens(c, self.state.theme.mode).dot);

                let row = ui_kit::sidebar_row(
                    SharedString::from(format!("git-sidebar-project-{}", proj.id)),
                    Some(ui_kit::SidebarRowLeading::Icon {
                        name: icon_name,
                        accent,
                    }),
                    proj_name,
                    None,
                    is_active,
                    None,
                    p,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    if this
                        .state
                        .git_panel
                        .select_project(Some(proj_id.clone()), Some(proj_path.clone()))
                    {
                        if this.state.git_panel.active_tab == GitSubTab::Graph {
                            this.load_git_graph(false, cx);
                            this.load_git_graph_branches(cx);
                        }
                        cx.notify();
                    }
                }));

                content = content.child(row);
            }
        }

        div()
            .w(px(sidebar_w))
            .h_full()
            .flex_shrink_0()
            .bg(p.bg_deep)
            .flex()
            .flex_col()
            .text_color(p.text_primary)
            .child(
                div()
                    .id("git-project-sidebar-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .px(px(10.0))
                    .pt(px(8.0))
                    .pb(px(6.0))
                    .child(content),
            )
    }

    fn render_git_graph_sub_tab(
        &self,
        surfaces: &ContentSurfaces,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut root = div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .w_full()
            .bg(surfaces.col3_bg)
            .flex()
            .flex_col();

        if self.state.git_panel.selected_repo_root.is_none() {
            return root.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.0))
                    .p(px(24.0))
                    .child(icon(IconName::Activity, p.text_muted, px(28.0)))
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Commit Graph"),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(p.text_muted)
                            .child("Select a project from the sidebar to inspect its commit tree."),
                    ),
            );
        }

        root = root.child(self.render_git_graph_toolbar(p, cx));

        let split = div()
            .flex_1()
            .min_h(px(0.0))
            .min_w(px(0.0))
            .w_full()
            .flex()
            .flex_row()
            .child(self.render_git_graph_list_pane(surfaces, p, cx))
            .child(
                div()
                    .w(px(1.0))
                    .h_full()
                    .flex_shrink_0()
                    .bg(p.border_hairline),
            )
            .child(self.render_git_graph_detail_pane(surfaces, p, cx));

        root.child(split)
    }

    fn render_git_graph_toolbar(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let graph = &self.state.git_panel.graph;
        let active_ref = graph.query.ref_filter.as_deref();
        let has_filters = graph.has_active_filters();
        let dropdown_open = graph.branch_filter_open;
        let ref_label = active_ref.unwrap_or("All refs").to_string();

        let mut branch_filter_wrap = div().relative().flex_shrink_0().child(
            div()
                .id("git-graph-branch-filter-btn")
                .h(px(28.0))
                .px(px(9.0))
                .rounded(px(6.0))
                .bg(if active_ref.is_some() {
                    tinted(rgb(0x3b82f6), 0.14)
                } else {
                    p.bg_card
                })
                .border_1()
                .border_color(if active_ref.is_some() {
                    tinted(rgb(0x3b82f6), 0.45)
                } else {
                    p.border_hairline
                })
                .flex()
                .items_center()
                .gap(px(6.0))
                .cursor_pointer()
                .hover(|s| s.bg(p.bg_hover))
                .child(icon(
                    IconName::GitBranch,
                    if active_ref.is_some() {
                        rgb(0x3b82f6)
                    } else {
                        p.text_secondary
                    },
                    px(13.0),
                ))
                .child(
                    div()
                        .max_w(px(160.0))
                        .truncate()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if active_ref.is_some() {
                            p.text_primary
                        } else {
                            p.text_secondary
                        })
                        .child(ref_label),
                )
                .child(icon(IconName::ChevronDown, p.text_muted, px(12.0)))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.git_panel.graph.branch_filter_open =
                        !this.state.git_panel.graph.branch_filter_open;
                    if this.state.git_panel.graph.branch_filter_open
                        && this.state.git_panel.branches.branches.is_empty()
                    {
                        this.load_git_graph_branches(cx);
                    }
                    cx.notify();
                })),
        );

        if dropdown_open {
            branch_filter_wrap =
                branch_filter_wrap.child(self.render_git_graph_branch_dropdown(p, cx));
        }

        let search_box = div()
            .flex_1()
            .max_w(px(360.0))
            .min_w(px(160.0))
            .h(px(28.0))
            .px(px(8.0))
            .rounded(px(6.0))
            .bg(p.bg_card)
            .border_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(icon(IconName::Search, p.text_muted, px(13.0)))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .child(self.git_graph_search_input.clone()),
            )
            .when(graph.query.search.is_some(), |d| {
                d.child(
                    div()
                        .id("git-graph-search-clear")
                        .cursor_pointer()
                        .rounded(px(4.0))
                        .p(px(2.0))
                        .hover(|s| s.bg(p.bg_hover))
                        .child(icon(IconName::X, p.text_muted, px(12.0)))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.git_graph_search_input.update(cx, |input, cx| {
                                input.restore_text(String::new(), cx);
                            });
                            if this.state.git_panel.graph.set_search("") {
                                this.load_git_graph(false, cx);
                            }
                        })),
                )
            });

        let mut bar = div()
            .id("git-graph-toolbar")
            .h(px(42.0))
            .w_full()
            .flex_shrink_0()
            .px(px(12.0))
            .bg(p.bg_deep)
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(branch_filter_wrap)
            .child(search_box);

        if has_filters {
            bar = bar.child(
                div()
                    .id("git-graph-clear-filters")
                    .h(px(26.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .text_color(p.text_secondary)
                    .hover(|s| s.bg(p.bg_hover).text_color(p.text_primary))
                    .child(icon(IconName::X, p.text_muted, px(12.0)))
                    .child("Clear filters")
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.git_panel.graph.clear_filters();
                        this.state.git_panel.graph.branch_filter_open = false;
                        this.git_graph_search_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        this.load_git_graph(false, cx);
                    })),
            );
        }

        let commit_count = graph.rows.len();
        bar.child(div().flex_1())
            .child(
                div()
                    .text_size(px(11.0))
                    .font_family("Menlo")
                    .text_color(p.text_muted)
                    .child(if commit_count == 1 {
                        "1 commit".to_string()
                    } else {
                        format!("{commit_count} commits")
                    }),
            )
            .child(
                div()
                    .id("git-graph-refresh-btn")
                    .w(px(28.0))
                    .h(px(28.0))
                    .rounded(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .hover(|s| s.bg(p.bg_hover))
                    .child(icon(IconName::RefreshCw, p.text_secondary, px(13.0)))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.load_git_graph(false, cx);
                        this.load_git_graph_branches(cx);
                    })),
            )
    }

    fn render_git_graph_branch_dropdown(
        &self,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active_ref = self.state.git_panel.graph.query.ref_filter.as_deref();
        let branches = &self.state.git_panel.branches.branches;
        let local_branches: Vec<_> = branches.iter().filter(|b| !b.is_remote).collect();
        let remote_branches: Vec<_> = branches.iter().filter(|b| b.is_remote).collect();
        let menu_bg = ui_kit::popover_menu_bg(p);

        let mut list = div()
            .id("git-graph-branch-dropdown-list")
            .max_h(px(280.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .id("git-graph-ref-all")
                    .h(px(26.0))
                    .px(px(8.0))
                    .rounded(px(4.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .cursor_pointer()
                    .bg(if active_ref.is_none() {
                        tinted(p.text_primary, 0.10)
                    } else {
                        gpui::rgba(0x0000_0000)
                    })
                    .hover(|s| s.bg(p.bg_hover))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child("All refs"),
                    )
                    .when(active_ref.is_none(), |d| {
                        d.child(icon(IconName::Check, rgb(0x3b82f6), px(12.0)))
                    })
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.git_panel.graph.branch_filter_open = false;
                        if this.state.git_panel.graph.set_ref_filter(None) {
                            this.load_git_graph(false, cx);
                        } else {
                            cx.notify();
                        }
                    })),
            );

        if !local_branches.is_empty() {
            list = list.child(
                div()
                    .px(px(8.0))
                    .pt(px(6.0))
                    .pb(px(2.0))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_muted)
                    .child("Local branches"),
            );
            for (idx, branch) in local_branches.iter().enumerate() {
                let name = branch.name.clone();
                let is_active = active_ref == Some(name.as_str());
                let is_current = branch.is_current;
                list = list.child(
                    div()
                        .id(ElementId::named_usize("git-graph-ref-local", idx))
                        .h(px(26.0))
                        .px(px(8.0))
                        .rounded(px(4.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .cursor_pointer()
                        .bg(if is_active {
                            tinted(p.text_primary, 0.10)
                        } else {
                            gpui::rgba(0x0000_0000)
                        })
                        .hover(|s| s.bg(p.bg_hover))
                        .child(icon(
                            if is_current {
                                IconName::CircleDot
                            } else {
                                IconName::GitBranch
                            },
                            if is_current {
                                rgb(0x3b82f6)
                            } else {
                                rgb(0x10b981)
                            },
                            px(12.0),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(p.text_primary)
                                .child(name.clone()),
                        )
                        .when(is_active, |d| {
                            d.child(icon(IconName::Check, rgb(0x3b82f6), px(12.0)))
                        })
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.state.git_panel.graph.branch_filter_open = false;
                            if this
                                .state
                                .git_panel
                                .graph
                                .set_ref_filter(Some(name.clone()))
                            {
                                this.load_git_graph(false, cx);
                            } else {
                                cx.notify();
                            }
                        })),
                );
            }
        }

        if !remote_branches.is_empty() {
            list = list.child(
                div()
                    .px(px(8.0))
                    .pt(px(6.0))
                    .pb(px(2.0))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_muted)
                    .child("Remote branches"),
            );
            for (idx, branch) in remote_branches.iter().enumerate() {
                let name = branch.name.clone();
                let is_active = active_ref == Some(name.as_str());
                list = list.child(
                    div()
                        .id(ElementId::named_usize("git-graph-ref-remote", idx))
                        .h(px(26.0))
                        .px(px(8.0))
                        .rounded(px(4.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .cursor_pointer()
                        .bg(if is_active {
                            tinted(p.text_primary, 0.10)
                        } else {
                            gpui::rgba(0x0000_0000)
                        })
                        .hover(|s| s.bg(p.bg_hover))
                        .child(icon(IconName::Globe, rgb(0x38bdf8), px(12.0)))
                        .child(
                            div()
                                .flex_1()
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(p.text_secondary)
                                .child(name.clone()),
                        )
                        .when(is_active, |d| {
                            d.child(icon(IconName::Check, rgb(0x3b82f6), px(12.0)))
                        })
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.state.git_panel.graph.branch_filter_open = false;
                            if this
                                .state
                                .git_panel
                                .graph
                                .set_ref_filter(Some(name.clone()))
                            {
                                this.load_git_graph(false, cx);
                            } else {
                                cx.notify();
                            }
                        })),
                );
            }
        }

        div()
            .id("git-graph-branch-dropdown")
            .absolute()
            .top(px(32.0))
            .left(px(0.0))
            .w(px(240.0))
            .p(px(6.0))
            .rounded(px(8.0))
            .bg(menu_bg)
            .border_1()
            .border_color(p.border_strong)
            .child(list)
    }

    fn render_git_graph_list_pane(
        &self,
        surfaces: &ContentSurfaces,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let graph = &self.state.git_panel.graph;
        let mut pane = div()
            .flex_1()
            .min_w(px(320.0))
            .min_h(px(0.0))
            .h_full()
            .bg(surfaces.col3_bg)
            .flex()
            .flex_col();

        if graph.loading && graph.rows.is_empty() {
            return pane.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .text_size(px(12.5))
                    .text_color(p.text_muted)
                    .child(icon(IconName::StatusSpinner, p.text_muted, px(14.0)))
                    .child("Loading commit graph..."),
            );
        }

        if let Some(err) = graph.error.as_deref() {
            pane = pane.child(
                div()
                    .m(px(10.0))
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .bg(tinted(rgb(0xef4444), 0.12))
                    .border_1()
                    .border_color(tinted(rgb(0xef4444), 0.4))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(icon(IconName::AlertTriangle, rgb(0xef4444), px(14.0)))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.0))
                            .text_color(p.text_primary)
                            .child(err.to_string()),
                    ),
            );
        }

        if graph.rows.is_empty() && !graph.loading {
            return pane.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .text_color(p.text_muted)
                    .child(icon(IconName::GitBranch, p.text_muted, px(24.0)))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .child(if graph.has_active_filters() {
                                "No commits match the active filter."
                            } else {
                                "No commits in this repository yet."
                            }),
                    ),
            );
        }

        let max_lanes = graph_max_active_lanes(&graph.rows);
        let canvas_w = graph_canvas_width(max_lanes);
        let incoming = compute_incoming_lanes(&graph.rows);
        let selected_sha = graph.selected_sha.as_deref();

        let mut list = div()
            .id("git-graph-rows-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col();

        for (idx, row) in graph.rows.iter().enumerate() {
            let is_selected = selected_sha == Some(row.entry.sha.as_str());
            let sha = row.entry.sha.clone();
            let row_bg = if is_selected {
                tinted(rgb(0x3b82f6), 0.14)
            } else {
                gpui::rgba(0x0000_0000)
            };
            let incoming_lanes = incoming.get(idx).cloned().unwrap_or_default();

            let mut badges_el = div().flex().items_center().gap(px(4.0)).flex_shrink_0();
            for badge in &row.entry.refs {
                badges_el = badges_el.child(render_ref_badge(badge, p));
            }

            let row_el = div()
                .id(ElementId::named_usize("git-graph-row", idx))
                .h(px(GRAPH_ROW_HEIGHT_PX))
                .w_full()
                .flex_shrink_0()
                .pr(px(12.0))
                .flex()
                .items_center()
                .gap(px(8.0))
                .cursor_pointer()
                .bg(row_bg)
                .border_b_1()
                .border_color(tinted(p.border_hairline, 0.5))
                .hover(|s| if is_selected { s } else { s.bg(p.bg_hover) })
                .child(render_graph_lane_cell(
                    row,
                    incoming_lanes,
                    canvas_w,
                    is_selected,
                    if is_selected {
                        rgb(0x3b82f6)
                    } else {
                        surfaces.col3_bg
                    },
                ))
                .when(!row.entry.refs.is_empty(), |d| d.child(badges_el))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(if is_selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(p.text_primary)
                        .child(row.entry.subject.clone()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family("Menlo")
                        .text_size(px(10.5))
                        .text_color(p.text_muted)
                        .child(row.entry.short_sha.clone()),
                )
                .child(
                    div()
                        .w(px(92.0))
                        .flex_shrink_0()
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(p.text_secondary)
                        .child(row.entry.author.clone()),
                )
                .child(
                    div()
                        .w(px(104.0))
                        .flex_shrink_0()
                        .text_right()
                        .font_family("Menlo")
                        .text_size(px(10.5))
                        .text_color(p.text_muted)
                        .child(format_compact_date(&row.entry.date)),
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.select_git_graph_commit(sha.clone(), cx);
                }));

            list = list.child(row_el);
        }

        if graph.has_more {
            let loading_more = graph.loading_more;
            list = list.child(
                div()
                    .w_full()
                    .py(px(10.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .id("git-graph-load-more-btn")
                            .h(px(28.0))
                            .px(px(14.0))
                            .rounded(px(6.0))
                            .bg(p.bg_card)
                            .border_1()
                            .border_color(p.border_hairline)
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(p.bg_hover))
                            .when(loading_more, |d| {
                                d.child(icon(IconName::StatusSpinner, p.text_muted, px(12.0)))
                            })
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_secondary)
                                    .child(if loading_more {
                                        "Loading more..."
                                    } else {
                                        "Load more commits"
                                    }),
                            )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                if !this.state.git_panel.graph.loading_more {
                                    this.load_git_graph(true, cx);
                                }
                            })),
                    ),
            );
        }

        pane.child(list)
    }

    fn render_git_graph_detail_pane(
        &self,
        surfaces: &ContentSurfaces,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let graph = &self.state.git_panel.graph;
        let pane = div()
            .w(px(440.0))
            .min_w(px(300.0))
            .min_h(px(0.0))
            .h_full()
            .flex_shrink_0()
            .bg(surfaces.col3_bg)
            .flex()
            .flex_col();

        let Some(selected_row) = graph.selected_row() else {
            return pane.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .p(px(20.0))
                    .text_color(p.text_muted)
                    .child(icon(IconName::FileDiff, p.text_muted, px(24.0)))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .child("Select a commit to inspect its metadata and diff."),
                    ),
            );
        };

        let detail = graph.diff_preview.as_ref();
        let subject = detail
            .map(|d| d.subject.as_str())
            .unwrap_or(selected_row.entry.subject.as_str())
            .to_string();
        let sha = selected_row.entry.sha.clone();
        let short_sha = selected_row.entry.short_sha.clone();
        let author = selected_row.entry.author.clone();
        let author_email = selected_row.entry.author_email.clone();
        let date = format_compact_date(&selected_row.entry.date);
        let parents = format_short_parents(&selected_row.entry.parents);
        let is_merge = selected_row.entry.parents.len() > 1;
        let is_root = selected_row.entry.parents.is_empty();
        let refs = detail
            .map(|d| d.refs.as_slice())
            .unwrap_or(selected_row.entry.refs.as_slice());

        let mut header = div()
            .w_full()
            .flex_shrink_0()
            .p(px(12.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(p.bg_deep)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(subject),
            );

        let mut pills = div().flex().flex_wrap().items_center().gap(px(4.0)).child(
            div()
                .h(px(17.0))
                .px(px(6.0))
                .rounded(px(4.0))
                .bg(p.bg_card)
                .border_1()
                .border_color(p.border_hairline)
                .font_family("Menlo")
                .text_size(px(10.0))
                .text_color(p.text_secondary)
                .flex()
                .items_center()
                .child(short_sha),
        );

        if is_merge {
            pills = pills.child(
                div()
                    .h(px(17.0))
                    .px(px(5.0))
                    .rounded(px(4.0))
                    .bg(tinted(rgb(0xa855f7), 0.16))
                    .border_1()
                    .border_color(tinted(rgb(0xa855f7), 0.45))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xa855f7))
                    .flex()
                    .items_center()
                    .child("MERGE"),
            );
        } else if is_root {
            pills = pills.child(
                div()
                    .h(px(17.0))
                    .px(px(5.0))
                    .rounded(px(4.0))
                    .bg(tinted(rgb(0x10b981), 0.16))
                    .border_1()
                    .border_color(tinted(rgb(0x10b981), 0.45))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0x10b981))
                    .flex()
                    .items_center()
                    .child("ROOT"),
            );
        }

        for badge in refs {
            pills = pills.child(render_ref_badge(badge, p));
        }
        header = header.child(pills);

        header = header.child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .text_size(px(11.0))
                .text_color(p.text_secondary)
                .child(format!("{author} <{author_email}>"))
                .child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(10.5))
                        .text_color(p.text_muted)
                        .child(format!("Date: {date}")),
                )
                .child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(10.5))
                        .text_color(p.text_muted)
                        .child(format!("Parents: {parents}")),
                )
                .child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(10.0))
                        .text_color(p.text_muted)
                        .truncate()
                        .child(format!("SHA: {sha}")),
                ),
        );

        if let Some(d) = detail
            && !d.body.trim().is_empty()
        {
            header = header.child(
                div()
                    .mt(px(4.0))
                    .p(px(8.0))
                    .rounded(px(5.0))
                    .bg(p.bg_card)
                    .border_1()
                    .border_color(p.border_hairline)
                    .text_size(px(11.5))
                    .text_color(p.text_secondary)
                    .child(d.body.trim().to_string()),
            );
        }

        let mut scroll = div()
            .id("git-graph-detail-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col();

        if graph.diff_loading {
            scroll = scroll.child(
                div()
                    .p(px(16.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child(icon(IconName::StatusSpinner, p.text_muted, px(13.0)))
                    .child("Loading commit diff..."),
            );
            return pane.child(header).child(scroll);
        }

        if let Some(err) = graph.diff_error.as_deref() {
            scroll = scroll.child(
                div()
                    .m(px(12.0))
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .bg(tinted(rgb(0xef4444), 0.12))
                    .border_1()
                    .border_color(tinted(rgb(0xef4444), 0.4))
                    .text_size(px(12.0))
                    .text_color(p.text_primary)
                    .child(err.to_string()),
            );
            return pane.child(header).child(scroll);
        }

        let Some(detail) = detail else {
            return pane.child(header).child(scroll);
        };

        // Changed files summary section.
        let selected_file = graph.selected_diff_file.as_deref();
        let mut files_header = div()
            .px(px(12.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(if detail.total_files == 1 {
                        "1 file changed".to_string()
                    } else {
                        format!("{} files changed", detail.total_files)
                    }),
            )
            .child(
                div()
                    .font_family("Menlo")
                    .text_size(px(11.0))
                    .text_color(rgb(0x10b981))
                    .child(format!("+{}", detail.total_additions)),
            )
            .child(
                div()
                    .font_family("Menlo")
                    .text_size(px(11.0))
                    .text_color(rgb(0xef4444))
                    .child(format!("-{}", detail.total_deletions)),
            )
            .child(div().flex_1());

        if selected_file.is_some() {
            files_header = files_header.child(
                div()
                    .id("git-graph-diff-all-files")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(p.bg_card)
                    .border_1()
                    .border_color(p.border_hairline)
                    .cursor_pointer()
                    .text_size(px(10.5))
                    .text_color(p.text_secondary)
                    .hover(|s| s.bg(p.bg_hover))
                    .child("Show all files")
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        if this.state.git_panel.graph.select_diff_file(None) {
                            cx.notify();
                        }
                    })),
            );
        }

        scroll = scroll.child(files_header);

        let mut files_list = div()
            .w_full()
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .flex_col();

        for (idx, file) in detail.files.iter().enumerate() {
            let (code, color) = file_status_badge(&file.status);
            let file_path = file.path.clone();
            let display_path = if !file.old_path.is_empty() && file.old_path != file.path {
                format!("{} → {}", file.old_path, file.path)
            } else {
                file.path.clone()
            };
            let is_active = selected_file == Some(file.path.as_str());

            files_list = files_list.child(
                div()
                    .id(ElementId::named_usize("git-graph-file", idx))
                    .h(px(26.0))
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .bg(if is_active {
                        tinted(rgb(0x3b82f6), 0.14)
                    } else {
                        gpui::rgba(0x0000_0000)
                    })
                    .hover(|s| if is_active { s } else { s.bg(p.bg_hover) })
                    .child(
                        div()
                            .w(px(14.0))
                            .font_family("Menlo")
                            .text_size(px(10.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(color)
                            .child(code),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .font_family("Menlo")
                            .text_size(px(11.0))
                            .text_color(p.text_primary)
                            .child(display_path),
                    )
                    .child(if file.is_binary {
                        div()
                            .text_size(px(10.0))
                            .text_color(p.text_muted)
                            .child("binary")
                    } else {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .font_family("Menlo")
                            .text_size(px(10.0))
                            .child(
                                div()
                                    .text_color(rgb(0x10b981))
                                    .child(format!("+{}", file.additions)),
                            )
                            .child(
                                div()
                                    .text_color(rgb(0xef4444))
                                    .child(format!("-{}", file.deletions)),
                            )
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if this
                            .state
                            .git_panel
                            .graph
                            .select_diff_file(Some(file_path.clone()))
                        {
                            cx.notify();
                        }
                    })),
            );
        }

        scroll = scroll.child(files_list);

        if detail.truncated {
            scroll = scroll.child(
                div()
                    .mx(px(12.0))
                    .mt(px(8.0))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(5.0))
                    .bg(tinted(rgb(0xf59e0b), 0.12))
                    .border_1()
                    .border_color(tinted(rgb(0xf59e0b), 0.4))
                    .text_size(px(11.0))
                    .text_color(rgb(0xf59e0b))
                    .child("Diff output was truncated due to size limits."),
            );
        }

        // Unified diff preview.
        let diff_text = match selected_file {
            Some(file_path) => filter_diff_for_file(&detail.diff, file_path),
            None => detail.diff.clone(),
        };

        if diff_text.trim().is_empty() {
            scroll = scroll.child(
                div()
                    .p(px(14.0))
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child(if selected_file.is_some() {
                        "No diff hunk available for the selected file."
                    } else {
                        "No textual diff for this commit."
                    }),
            );
        } else {
            let mut diff_block = div()
                .w_full()
                .py(px(6.0))
                .flex()
                .flex_col()
                .font_family("Menlo")
                .text_size(px(11.0));

            for line in diff_text.lines() {
                let kind = classify_diff_line(line);
                let (bg, fg) = match kind {
                    DiffLineKind::FileHeader => (tinted(p.bg_raised, 0.7), p.text_primary),
                    DiffLineKind::HunkHeader => (tinted(rgb(0x38bdf8), 0.10), rgb(0x38bdf8)),
                    DiffLineKind::Added => (tinted(rgb(0x10b981), 0.12), rgb(0x10b981)),
                    DiffLineKind::Deleted => (tinted(rgb(0xef4444), 0.12), rgb(0xef4444)),
                    DiffLineKind::Context => (gpui::rgba(0x0000_0000), p.text_secondary),
                };

                diff_block = diff_block.child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .py(px(1.0))
                        .bg(bg)
                        .text_color(fg)
                        .font_weight(if kind == DiffLineKind::FileHeader {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .child(if line.is_empty() {
                            " ".to_string()
                        } else {
                            line.to_string()
                        }),
                );
            }

            scroll = scroll.child(diff_block);
        }

        pane.child(header).child(scroll)
    }

    fn render_git_sub_tab_placeholder(
        &self,
        tab: GitSubTab,
        surfaces: &ContentSurfaces,
        p: &ThemeTokens,
    ) -> Div {
        let description = match tab {
            GitSubTab::Changes => "Stage changes, review diffs, commit, amend, and push.",
            GitSubTab::Graph => "Inspect commit history, branch lanes, and commit diffs.",
            GitSubTab::Branches => "Create, switch, rename, and delete local branches.",
            GitSubTab::Stash => "Save, apply, pop, and drop working tree stashes.",
            GitSubTab::PullRequests => "",
        };

        let selected_label = self
            .state
            .git_panel
            .selected_project_id
            .as_deref()
            .and_then(|id| {
                self.state
                    .snapshot
                    .projects
                    .iter()
                    .find(|proj| proj.id == id)
                    .map(|proj| (proj.name.as_str(), proj.path.as_str()))
            })
            .or_else(|| {
                self.state
                    .git_panel
                    .selected_repo_root
                    .as_deref()
                    .map(|root| (root, root))
            });

        let mut card = div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .p(px(24.0))
            .child(icon(sub_tab_icon(tab), p.text_muted, px(28.0)))
            .child(
                div()
                    .text_size(px(15.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(tab.label()),
            )
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(p.text_muted)
                    .child(description),
            );

        if let Some((name, path)) = selected_label {
            card = card.child(
                div()
                    .mt(px(4.0))
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(p.bg_card)
                    .border_1()
                    .border_color(p.border_hairline)
                    .font_family("Menlo")
                    .text_size(px(11.0))
                    .text_color(p.text_secondary)
                    .child(if name == path {
                        path.to_string()
                    } else {
                        format!("{name} · {path}")
                    }),
            );
        } else {
            card = card.child(
                div()
                    .mt(px(4.0))
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child("Select a project from the sidebar to inspect its repository."),
            );
        }

        div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .w_full()
            .bg(surfaces.col3_bg)
            .flex()
            .flex_col()
            .child(card)
    }
}
