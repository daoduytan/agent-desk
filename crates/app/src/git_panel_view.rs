//! Unified Git tab shell hosting the shared project/repository sidebar and
//! the 5 sub-tabs: Changes, Graph, Branches, Stash, and PR / MR.

use gpui::{
    Context, Div, FontWeight, MouseButton, MouseDownEvent, SharedString, div, prelude::*, px,
};

use crate::git_panel_state::{GIT_SUB_TAB_ORDER, GitSubTab};
use crate::icons::{IconName, icon};
use crate::shell_layout::ResizeColumn;
use crate::theme::{ContentSurfaces, ThemeTokens};
use crate::top_bar::format_pr_badge;
use crate::ui_kit;
use crate::view::AgentDeskView;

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
            GitSubTab::Changes | GitSubTab::Graph | GitSubTab::Branches | GitSubTab::Stash => {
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

    fn render_git_sub_tab_bar(
        &self,
        active_tab: GitSubTab,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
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
                .id(gpui::ElementId::named_usize("git-panel-sub-tab", idx))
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
                        if tab == GitSubTab::PullRequests {
                            this.sync_gitforge_snapshot(cx);
                            this.load_gitforge_prs(false, cx);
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
