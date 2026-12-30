//! Unified Git tab shell hosting the shared project/repository sidebar and
//! the 5 sub-tabs: Changes, Graph, Branches, Stash, and PR / MR.

use std::path::PathBuf;

use gpui::{
    Context, Div, FontWeight, MouseButton, MouseDownEvent, SharedString, Stateful, div, prelude::*,
    px,
};

use agent_desk_core::gitdiff::parse::{
    DiffFileGroup, DiffFileStatus, DiffFileSummary, DiffHunk, DiffLineType, TaskDiffScope,
};
use agent_desk_core::gitdiff::{
    compute_workspace_diff_summary, compute_workspace_file_diff_for_group,
};
use agent_desk_core::gitops::branches::{
    BranchInfo, SwitchBranchOutcome, create_branch, delete_branch, list_branches, rename_branch,
    switch_branch,
};
use agent_desk_core::gitops::commit::{amend_commit, commit_staged, fetch, pull, push};
use agent_desk_core::gitops::staging::{
    discard_file, discard_hunk, stage_all, stage_file, stage_hunk, unstage_all, unstage_file,
    unstage_hunk,
};
use agent_desk_core::gitops::stash::{drop_stash, list_stashes, pop_stash, push_stash};
use agent_desk_core::gitops::{GitOpsError, read_repo_status};

use crate::git_panel_state::{GIT_SUB_TAB_ORDER, GitSubTab, PendingDiscard, StashDialog};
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

fn file_status_badge(status: DiffFileStatus, p: &ThemeTokens) -> (&'static str, gpui::Rgba) {
    match status {
        DiffFileStatus::Added => ("A", p.status_positive_ink),
        DiffFileStatus::Deleted => ("D", p.status_negative_ink),
        DiffFileStatus::Modified => ("M", p.accent_amber_ink),
        DiffFileStatus::Renamed => ("R", p.diff_renamed_ink),
        DiffFileStatus::Untracked => ("?", p.text_muted),
    }
}

fn is_unmerged_delete_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("not fully merged") || lower.contains("not merged")
}

fn small_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    primary: bool,
    danger: bool,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let (bg, border, fg) = if !enabled {
        (p.bg_raised, p.border_hairline, p.text_muted)
    } else if danger {
        (
            p.status_negative_surface,
            p.status_negative_border,
            p.status_negative_ink,
        )
    } else if primary {
        (p.btn_primary_bg, p.btn_primary_bg, p.btn_primary_ink)
    } else {
        (p.bg_raised, p.border_hairline, p.text_primary)
    };

    let mut btn = div()
        .id(id)
        .h(px(24.0))
        .px(px(8.0))
        .rounded(px(5.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .justify_center()
        .gap(px(4.0))
        .flex_shrink_0()
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .whitespace_nowrap()
        .child(label.into());

    if enabled {
        btn = btn.cursor_pointer().hover(|s| {
            if danger {
                s.opacity(0.9)
            } else if primary {
                s.bg(p.btn_primary_hover)
            } else {
                s.bg(p.bg_hover)
            }
        });
    }

    btn
}

fn inline_banner(
    icon_name: IconName,
    text: impl Into<SharedString>,
    bg: gpui::Rgba,
    border: gpui::Rgba,
    fg: gpui::Rgba,
) -> Div {
    div()
        .w_full()
        .px(px(12.0))
        .py(px(6.0))
        .bg(bg)
        .border_b_1()
        .border_color(border)
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(icon(icon_name, fg, px(13.0)))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(11.5))
                .text_color(fg)
                .child(text.into()),
        )
}

fn small_badge(
    label: impl Into<SharedString>,
    bg: gpui::Rgba,
    border: gpui::Rgba,
    fg: gpui::Rgba,
) -> Div {
    div()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(4.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .whitespace_nowrap()
        .child(label.into())
}

fn checkbox_row(
    id: impl Into<gpui::ElementId>,
    checked: bool,
    label: impl Into<SharedString>,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let mut box_el = div()
        .w(px(14.0))
        .h(px(14.0))
        .rounded(px(3.0))
        .border_1()
        .border_color(if checked {
            p.accent_primary
        } else {
            p.border_strong
        })
        .bg(if checked { p.accent_primary } else { p.bg_deep })
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0();

    if checked {
        box_el = box_el.child(icon(IconName::Check, p.btn_primary_ink, px(10.0)));
    }

    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(6.0))
        .cursor_pointer()
        .child(box_el)
        .child(
            div()
                .text_size(px(11.5))
                .text_color(p.text_primary)
                .child(label.into()),
        )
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
            GitSubTab::Changes => self.render_git_changes_sub_tab(surfaces, p, cx),
            GitSubTab::Branches => self.render_git_branches_sub_tab(surfaces, p, cx),
            GitSubTab::Stash => self.render_git_stash_sub_tab(surfaces, p, cx),
            GitSubTab::Graph => self.render_git_sub_tab_placeholder(active_tab, surfaces, p),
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
                        match tab {
                            GitSubTab::PullRequests => {
                                this.sync_gitforge_snapshot(cx);
                                this.load_gitforge_prs(false, cx);
                            }
                            GitSubTab::Changes => {
                                this.git_panel_refresh_changes(cx);
                            }
                            GitSubTab::Branches => {
                                this.git_panel_refresh_branches(cx);
                            }
                            GitSubTab::Stash => {
                                this.git_panel_refresh_stashes(cx);
                            }
                            GitSubTab::Graph => {}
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
                        this.git_commit_msg_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        this.git_branch_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        this.git_stash_msg_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        this.git_panel_refresh_active_tab(cx);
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

    fn render_git_no_project_state(
        &self,
        tab: GitSubTab,
        surfaces: &ContentSurfaces,
        p: &ThemeTokens,
    ) -> Div {
        div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .w_full()
            .bg(surfaces.col3_bg)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .p(px(24.0))
            .child(icon(sub_tab_icon(tab), p.text_muted, px(28.0)))
            .child(
                div()
                    .text_size(px(14.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(tab.label()),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child("Select a project from the sidebar to inspect its repository."),
            )
    }

    fn render_git_sub_tab_placeholder(
        &self,
        tab: GitSubTab,
        surfaces: &ContentSurfaces,
        p: &ThemeTokens,
    ) -> Div {
        let Some(root) = self.state.git_panel.selected_repo_root.as_deref() else {
            return self.render_git_no_project_state(tab, surfaces, p);
        };
        let description = match tab {
            GitSubTab::Graph => "Inspect commit history, branch lanes, and commit diffs.",
            _ => "",
        };

        div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .w_full()
            .bg(surfaces.col3_bg)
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
            )
            .child(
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
                    .child(root.to_string()),
            )
    }

    // -----------------------------------------------------------------------
    // Async / Background Handlers
    // -----------------------------------------------------------------------

    pub(crate) fn git_panel_refresh_active_tab(&mut self, cx: &mut Context<Self>) {
        match self.state.git_panel.active_tab {
            GitSubTab::Changes => self.git_panel_refresh_changes(cx),
            GitSubTab::Branches => self.git_panel_refresh_branches(cx),
            GitSubTab::Stash => self.git_panel_refresh_stashes(cx),
            GitSubTab::Graph | GitSubTab::PullRequests => {}
        }
    }

    pub(crate) fn git_panel_refresh_changes(&mut self, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        let path = PathBuf::from(&repo_root);
        self.state.git_panel.loading_status = true;
        self.state.git_panel.status_error = None;
        self.state.git_panel.changes.loading_files = true;
        self.state.git_panel.changes.files_error = None;
        let selected = self.state.git_panel.changes.selected_file.clone();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let status = read_repo_status(&path, None);
                    let summary =
                        compute_workspace_diff_summary("", &path, None, &TaskDiffScope::default());
                    (status, summary)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                let (status_res, summary_res) = result;
                match status_res {
                    Ok(status) => view.state.git_panel.apply_repo_status(status),
                    Err(err) => {
                        view.state.git_panel.loading_status = false;
                        view.state.git_panel.status_error = Some(err.to_string());
                    }
                }
                match summary_res {
                    Ok(summary) => view.state.git_panel.changes.set_files(summary.files),
                    Err(err) => {
                        view.state.git_panel.changes.loading_files = false;
                        view.state.git_panel.changes.files_error = Some(err.to_string());
                    }
                }
                if let Some((group, file_path, old_path)) = selected
                    && view.state.git_panel.changes.selected_file.is_some()
                {
                    view.git_panel_load_file_diff(group, file_path, old_path, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn git_panel_load_file_diff(
        &mut self,
        group: DiffFileGroup,
        file_path: String,
        old_path: String,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        let path = PathBuf::from(&repo_root);
        let req_path = file_path.clone();
        let req_old = if old_path.is_empty() {
            None
        } else {
            Some(old_path)
        };
        self.state.git_panel.changes.diff_loading = true;
        self.state.git_panel.changes.diff_error = None;

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    compute_workspace_file_diff_for_group(
                        &path,
                        None,
                        &req_path,
                        req_old.as_deref(),
                        None,
                        Some(group),
                    )
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                match result {
                    Ok(diff) => {
                        view.state
                            .git_panel
                            .changes
                            .set_diff(group, &file_path, diff);
                    }
                    Err(err) => {
                        view.state.git_panel.changes.set_diff_error(
                            group,
                            &file_path,
                            err.to_string(),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn git_panel_run_staging_op(
        &mut self,
        status_ok: &'static str,
        op: impl FnOnce(PathBuf) -> Result<(), GitOpsError> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        if self.state.git_panel.changes.busy_action {
            return;
        }
        let path = PathBuf::from(&repo_root);
        self.state.git_panel.changes.busy_action = true;
        self.state.git_panel.changes.action_error = None;
        self.state.git_panel.changes.action_status = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { op(path) })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                view.state.git_panel.changes.busy_action = false;
                match result {
                    Ok(()) => {
                        view.state.git_panel.changes.action_status = Some(status_ok.to_string());
                        view.state.git_panel.changes.confirm_discard = None;
                        view.git_panel_refresh_changes(cx);
                    }
                    Err(err) => {
                        view.state.git_panel.changes.action_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn git_panel_commit(&mut self, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        let form = &self.state.git_panel.commit_form;
        let staged_count = self.state.git_panel.changes.staged_count();
        if !form.can_submit_confirmed(staged_count) {
            return;
        }
        let message = form.message.clone();
        let amend = form.amend;
        let path = PathBuf::from(&repo_root);

        self.state.git_panel.commit_form.committing = true;
        self.state.git_panel.commit_form.error = None;
        self.state.git_panel.commit_form.status_message = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if amend {
                        amend_commit(&path, None, &message)
                            .map(|o| format!("Amended commit {}", o.short_hash))
                    } else {
                        commit_staged(&path, None, &message)
                            .map(|o| format!("Created commit {}", o.short_hash))
                    }
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                view.state.git_panel.commit_form.committing = false;
                match result {
                    Ok(msg) => {
                        view.state.git_panel.commit_form.clear_draft();
                        view.state.git_panel.commit_form.status_message = Some(msg);
                        view.git_commit_msg_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.git_panel_refresh_changes(cx);
                    }
                    Err(err) => {
                        view.state.git_panel.commit_form.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn git_panel_fetch(&mut self, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        if self.state.git_panel.commit_form.fetching {
            return;
        }
        let path = PathBuf::from(&repo_root);
        self.state.git_panel.commit_form.fetching = true;
        self.state.git_panel.commit_form.error = None;
        self.state.git_panel.commit_form.status_message = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { fetch(&path, None) })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                view.state.git_panel.commit_form.fetching = false;
                match result {
                    Ok(outcome) => {
                        let msg = if outcome.updated {
                            "Fetched updates from remote (--prune)."
                        } else {
                            "Already up to date with remote."
                        };
                        view.state.git_panel.commit_form.status_message = Some(msg.to_string());
                        view.git_panel_refresh_changes(cx);
                    }
                    Err(err) => {
                        view.state.git_panel.commit_form.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn git_panel_pull(&mut self, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        if self.state.git_panel.commit_form.pulling {
            return;
        }
        let path = PathBuf::from(&repo_root);
        self.state.git_panel.commit_form.pulling = true;
        self.state.git_panel.commit_form.error = None;
        self.state.git_panel.commit_form.status_message = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { pull(&path, None) })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                view.state.git_panel.commit_form.pulling = false;
                match result {
                    Ok(outcome) => {
                        let msg = if outcome.updated {
                            format!("Pulled {} (--ff-only).", outcome.upstream)
                        } else {
                            "Already up to date.".to_string()
                        };
                        view.state.git_panel.commit_form.status_message = Some(msg);
                        view.git_panel_refresh_changes(cx);
                    }
                    Err(err) => {
                        view.state.git_panel.commit_form.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn git_panel_push(&mut self, confirmed_protected: bool, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        if self.state.git_panel.commit_form.pushing {
            return;
        }
        if self.state.git_panel.commit_form.is_protected_branch && !confirmed_protected {
            self.state.git_panel.changes.push_protected_warning = true;
            cx.notify();
            return;
        }
        self.state.git_panel.changes.push_protected_warning = false;
        let path = PathBuf::from(&repo_root);
        self.state.git_panel.commit_form.pushing = true;
        self.state.git_panel.commit_form.error = None;
        self.state.git_panel.commit_form.status_message = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { push(&path, None) })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                view.state.git_panel.commit_form.pushing = false;
                match result {
                    Ok(outcome) => {
                        view.state.git_panel.commit_form.status_message =
                            Some(format!("Pushed {} to {}.", outcome.branch, outcome.remote));
                        view.git_panel_refresh_changes(cx);
                    }
                    Err(err) => {
                        view.state.git_panel.commit_form.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn git_panel_refresh_branches(&mut self, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        let path = PathBuf::from(&repo_root);
        self.state.git_panel.branches.loading = true;
        self.state.git_panel.branches.error = None;

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let status = read_repo_status(&path, None);
                    let branches = list_branches(&path, None);
                    (status, branches)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                let (status_res, branches_res) = result;
                if let Ok(status) = status_res {
                    view.state.git_panel.apply_repo_status(status);
                }
                match branches_res {
                    Ok(branches) => view.state.git_panel.branches.set_branches(branches),
                    Err(err) => {
                        view.state.git_panel.branches.loading = false;
                        view.state.git_panel.branches.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn git_panel_create_branch(&mut self, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        let name = self
            .state
            .git_panel
            .branches
            .new_branch_name
            .trim()
            .to_string();
        if name.is_empty() || self.state.git_panel.branches.creating {
            return;
        }
        let path = PathBuf::from(&repo_root);
        self.state.git_panel.branches.creating = true;
        self.state.git_panel.branches.error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { create_branch(&path, None, &name, None) })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                view.state.git_panel.branches.creating = false;
                match result {
                    Ok(_) => {
                        view.state.git_panel.branches.new_branch_name.clear();
                        view.state.git_panel.branches.filter.clear();
                        view.git_branch_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.git_panel_refresh_branches(cx);
                    }
                    Err(err) => {
                        view.state.git_panel.branches.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn git_panel_switch_branch(&mut self, target: String, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        if self.state.git_panel.branches.switching {
            return;
        }
        let path = PathBuf::from(&repo_root);
        self.state.git_panel.branches.switching = true;
        self.state.git_panel.branches.error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { switch_branch(&path, None, &target) })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                view.state.git_panel.branches.switching = false;
                match result {
                    Ok(SwitchBranchOutcome::Switched { .. }) => {
                        view.state.git_panel.branches.dismiss_dirty_tree_prompt();
                        view.git_panel_refresh_branches(cx);
                    }
                    Ok(SwitchBranchOutcome::DirtyTree(dirty)) => {
                        view.state.git_panel.branches.show_dirty_tree_prompt(dirty);
                    }
                    Err(err) => {
                        view.state.git_panel.branches.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn git_panel_stash_and_switch(&mut self, target: String, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        if self.state.git_panel.branches.switching {
            return;
        }
        let path = PathBuf::from(&repo_root);
        let msg = format!("auto-stash before switching to {target}");
        self.state.git_panel.branches.switching = true;
        self.state.git_panel.branches.error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    push_stash(&path, None, Some(&msg), true)?;
                    switch_branch(&path, None, &target)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                view.state.git_panel.branches.switching = false;
                match result {
                    Ok(SwitchBranchOutcome::Switched { .. }) => {
                        view.state.git_panel.branches.dismiss_dirty_tree_prompt();
                        view.git_panel_refresh_branches(cx);
                        view.git_panel_refresh_stashes(cx);
                    }
                    Ok(SwitchBranchOutcome::DirtyTree(dirty)) => {
                        view.state.git_panel.branches.show_dirty_tree_prompt(dirty);
                    }
                    Err(err) => {
                        view.state.git_panel.branches.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn git_panel_submit_rename_branch(&mut self, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        let Some(dialog) = self.state.git_panel.branches.rename_dialog.as_mut() else {
            return;
        };
        if !dialog.can_submit() {
            return;
        }
        let old_name = dialog.old_name.clone();
        let new_name = dialog.new_name.trim().to_string();
        dialog.submitting = true;
        dialog.error = None;
        let path = PathBuf::from(&repo_root);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { rename_branch(&path, None, &old_name, &new_name) })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                match result {
                    Ok(_) => {
                        view.state.git_panel.branches.dismiss_rename_dialog();
                        view.git_branch_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.git_panel_refresh_branches(cx);
                    }
                    Err(err) => {
                        if let Some(d) = view.state.git_panel.branches.rename_dialog.as_mut() {
                            d.submitting = false;
                            d.error = Some(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn git_panel_submit_delete_branch(&mut self, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        let Some(dialog) = self.state.git_panel.branches.delete_dialog.as_mut() else {
            return;
        };
        if !dialog.can_execute() {
            return;
        }
        let branch_name = dialog.branch_name.clone();
        let force = dialog.force && dialog.force_confirmed;
        dialog.submitting = true;
        dialog.error = None;
        let path = PathBuf::from(&repo_root);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { delete_branch(&path, None, &branch_name, force) })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                match result {
                    Ok(()) => {
                        view.state.git_panel.branches.dismiss_delete_dialog();
                        view.git_panel_refresh_branches(cx);
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        if let Some(d) = view.state.git_panel.branches.delete_dialog.as_mut() {
                            d.submitting = false;
                            if !force && is_unmerged_delete_error(&msg) {
                                d.request_force_delete(msg);
                            } else {
                                d.error = Some(msg);
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn git_panel_refresh_stashes(&mut self, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        let path = PathBuf::from(&repo_root);
        self.state.git_panel.stash.loading = true;
        self.state.git_panel.stash.error = None;

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { list_stashes(&path, None) })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                match result {
                    Ok(entries) => view.state.git_panel.stash.set_entries(entries),
                    Err(err) => {
                        view.state.git_panel.stash.loading = false;
                        view.state.git_panel.stash.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn git_panel_submit_stash_push(&mut self, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        let Some(StashDialog::Push(dialog)) = self.state.git_panel.stash.dialog.as_mut() else {
            return;
        };
        if dialog.submitting {
            return;
        }
        let message = {
            let trimmed = dialog.message.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };
        let include_untracked = dialog.include_untracked;
        dialog.submitting = true;
        dialog.error = None;
        let path = PathBuf::from(&repo_root);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { push_stash(&path, None, message.as_deref(), include_untracked) },
                )
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                match result {
                    Ok(Some(_)) => {
                        view.state.git_panel.stash.dismiss_dialog();
                        view.git_stash_msg_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.git_panel_refresh_stashes(cx);
                        view.git_panel_refresh_changes(cx);
                    }
                    Ok(None) => {
                        if let Some(StashDialog::Push(d)) =
                            view.state.git_panel.stash.dialog.as_mut()
                        {
                            d.submitting = false;
                            d.error = Some("No local changes to save.".to_string());
                        }
                    }
                    Err(err) => {
                        if let Some(StashDialog::Push(d)) =
                            view.state.git_panel.stash.dialog.as_mut()
                        {
                            d.submitting = false;
                            d.error = Some(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn git_panel_submit_stash_pop(&mut self, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        let Some(StashDialog::Pop(dialog)) = self.state.git_panel.stash.dialog.as_mut() else {
            return;
        };
        if dialog.submitting {
            return;
        }
        let reference = dialog.reference.clone();
        dialog.submitting = true;
        dialog.error = None;
        let path = PathBuf::from(&repo_root);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { pop_stash(&path, None, Some(&reference)) })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                match result {
                    Ok(()) => {
                        view.state.git_panel.stash.dismiss_dialog();
                        view.git_panel_refresh_stashes(cx);
                        view.git_panel_refresh_changes(cx);
                    }
                    Err(err) => {
                        if let Some(StashDialog::Pop(d)) =
                            view.state.git_panel.stash.dialog.as_mut()
                        {
                            d.submitting = false;
                            d.error = Some(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn git_panel_submit_stash_drop(&mut self, cx: &mut Context<Self>) {
        let Some(repo_root) = self.state.git_panel.selected_repo_root.clone() else {
            return;
        };
        if !self.state.git_panel.stash.can_execute_drop() {
            return;
        }
        let Some(StashDialog::Drop(dialog)) = self.state.git_panel.stash.dialog.as_mut() else {
            return;
        };
        let reference = dialog.reference.clone();
        dialog.submitting = true;
        dialog.error = None;
        let path = PathBuf::from(&repo_root);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { drop_stash(&path, None, &reference) })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.git_panel.selected_repo_root.as_deref() != Some(repo_root.as_str()) {
                    return;
                }
                match result {
                    Ok(()) => {
                        view.state.git_panel.stash.dismiss_dialog();
                        view.git_panel_refresh_stashes(cx);
                    }
                    Err(err) => {
                        if let Some(StashDialog::Drop(d)) =
                            view.state.git_panel.stash.dialog.as_mut()
                        {
                            d.submitting = false;
                            d.error = Some(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Changes Sub-tab
    // -----------------------------------------------------------------------

    fn render_git_changes_sub_tab(
        &self,
        surfaces: &ContentSurfaces,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.state.git_panel.selected_repo_root.is_none() {
            return self.render_git_no_project_state(GitSubTab::Changes, surfaces, p);
        }

        let gp = &self.state.git_panel;
        let form = &gp.commit_form;
        let changes = &gp.changes;
        let busy_net = form.fetching || form.pulling || form.pushing;

        let mut root = div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .w_full()
            .bg(surfaces.col3_bg)
            .flex()
            .flex_col();

        // Toolbar
        let mut toolbar = div()
            .w_full()
            .flex_shrink_0()
            .px(px(12.0))
            .py(px(8.0))
            .bg(p.bg_deep)
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0));

        let mut left_info = div().flex().items_center().gap(px(6.0)).min_w(px(0.0));
        if let Some(status) = gp.repo_status.as_ref() {
            if let Some(branch) = status.branch.as_deref() {
                left_info = left_info.child(small_badge(
                    branch.to_string(),
                    p.bg_raised,
                    p.border_hairline,
                    p.text_primary,
                ));
            } else if status.detached_head {
                let short: String = status.head_oid.chars().take(7).collect();
                left_info = left_info.child(small_badge(
                    format!("HEAD detached @ {short}"),
                    p.accent_amber_surface,
                    p.accent_amber_border,
                    p.accent_amber_ink,
                ));
            }
            if !form.has_head {
                left_info = left_info.child(small_badge(
                    "Unborn HEAD (no commits)",
                    p.accent_amber_surface,
                    p.accent_amber_border,
                    p.accent_amber_ink,
                ));
            }
            if status.is_protected_branch {
                left_info = left_info.child(small_badge(
                    "Protected",
                    p.accent_amber_surface,
                    p.accent_amber_border,
                    p.accent_amber_ink,
                ));
            }
            if status.upstream.is_some() {
                left_info = left_info.child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(11.0))
                        .text_color(p.text_secondary)
                        .child(format!(
                            "↑{} ↓{}",
                            status.ahead_behind.ahead, status.ahead_behind.behind
                        )),
                );
            }
            if status.conflicted_count > 0 {
                left_info = left_info.child(small_badge(
                    format!("{} conflicts", status.conflicted_count),
                    p.status_negative_surface,
                    p.status_negative_border,
                    p.status_negative_ink,
                ));
            }
        } else if gp.loading_status {
            left_info = left_info.child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .child("Loading repository status…"),
            );
        }

        let actions = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .flex_shrink_0()
            .child(
                small_button(
                    "git-changes-refresh",
                    "Refresh",
                    !gp.loading_status,
                    false,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.git_panel_refresh_changes(cx);
                })),
            )
            .child(
                small_button(
                    "git-changes-fetch",
                    if form.fetching {
                        "Fetching…"
                    } else {
                        "Fetch"
                    },
                    !busy_net,
                    false,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.git_panel_fetch(cx);
                })),
            )
            .child(
                small_button(
                    "git-changes-pull",
                    if form.pulling { "Pulling…" } else { "Pull" },
                    !busy_net && form.has_head && form.upstream.is_some(),
                    false,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.git_panel_pull(cx);
                })),
            )
            .child(
                small_button(
                    "git-changes-push",
                    if form.pushing { "Pushing…" } else { "Push" },
                    !busy_net && form.has_head && form.upstream.is_some(),
                    true,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.git_panel_push(false, cx);
                })),
            );

        toolbar = toolbar.child(left_info).child(actions);
        root = root.child(toolbar);

        // Banners: errors, status, protected push confirm, discard confirm
        if let Some(err) = gp
            .status_error
            .as_deref()
            .or(changes.files_error.as_deref())
            .or(changes.action_error.as_deref())
            .or(form.error.as_deref())
        {
            root = root.child(inline_banner(
                IconName::AlertTriangle,
                err.to_string(),
                p.status_negative_surface,
                p.status_negative_border,
                p.status_negative_ink,
            ));
        } else if let Some(msg) = form
            .status_message
            .as_deref()
            .or(changes.action_status.as_deref())
        {
            root = root.child(inline_banner(
                IconName::CheckCircle,
                msg.to_string(),
                p.status_positive_surface,
                p.status_positive_border,
                p.status_positive_ink,
            ));
        }

        if changes.push_protected_warning {
            let branch_label = form.branch.as_deref().unwrap_or("protected branch");
            root = root.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .bg(p.accent_amber_surface)
                    .border_b_1()
                    .border_color(p.accent_amber_border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(icon(IconName::AlertTriangle, p.accent_amber_ink, px(13.0)))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(p.accent_amber_ink)
                                    .child(format!(
                                        "You are about to push directly to protected branch '{branch_label}'."
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                small_button("git-push-protected-cancel", "Cancel", true, false, false, p)
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.state.git_panel.changes.push_protected_warning = false;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                small_button(
                                    "git-push-protected-confirm",
                                    "Push Anyway",
                                    true,
                                    false,
                                    true,
                                    p,
                                )
                                .on_click(cx.listener(|this, _e, _w, cx| {
                                    this.git_panel_push(true, cx);
                                })),
                            ),
                    ),
            );
        }

        if let Some(pending) = changes.confirm_discard.clone() {
            let pending_exec = pending.clone();
            root = root.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .bg(p.status_negative_surface)
                    .border_b_1()
                    .border_color(p.status_negative_border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.status_negative_ink)
                            .child(format!("{} This cannot be undone.", pending.label())),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                small_button("git-discard-cancel", "Cancel", true, false, false, p)
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.state.git_panel.changes.confirm_discard = None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                small_button(
                                    "git-discard-confirm",
                                    "Discard",
                                    !changes.busy_action,
                                    false,
                                    true,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _e, _w, cx| {
                                        let target = pending_exec.clone();
                                        match target {
                                            PendingDiscard::File { path: rel, .. } => {
                                                this.git_panel_run_staging_op(
                                                    "Discarded file changes.",
                                                    move |repo| discard_file(&repo, &rel),
                                                    cx,
                                                );
                                            }
                                            PendingDiscard::Hunk {
                                                path: rel, hunk, ..
                                            } => {
                                                this.git_panel_run_staging_op(
                                                    "Discarded hunk.",
                                                    move |repo| discard_hunk(&repo, &rel, &hunk),
                                                    cx,
                                                );
                                            }
                                        }
                                    },
                                )),
                            ),
                    ),
            );
        }

        // Main split: left file list + commit form, right diff preview
        let (staged, unstaged, untracked) = changes.grouped_files();
        let left_pane = div()
            .w(px(320.0))
            .flex_shrink_0()
            .h_full()
            .border_r_1()
            .border_color(p.border_hairline)
            .flex()
            .flex_col()
            .child(
                div()
                    .id("git-changes-file-list")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .p(px(10.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(self.render_changes_group(
                        "Staged",
                        DiffFileGroup::Staged,
                        &staged,
                        p,
                        cx,
                    ))
                    .child(self.render_changes_group(
                        "Unstaged",
                        DiffFileGroup::Unstaged,
                        &unstaged,
                        p,
                        cx,
                    ))
                    .child(self.render_changes_group(
                        "Untracked",
                        DiffFileGroup::Untracked,
                        &untracked,
                        p,
                        cx,
                    )),
            )
            .child(self.render_git_commit_form(staged.len(), p, cx));

        let right_pane = self.render_git_changes_diff_pane(p, cx);

        root.child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .flex()
                .flex_row()
                .child(left_pane)
                .child(right_pane),
        )
    }

    fn render_changes_group(
        &self,
        title: &'static str,
        group: DiffFileGroup,
        files: &[&DiffFileSummary],
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let busy = self.state.git_panel.changes.busy_action;
        let mut header = div()
            .flex()
            .items_center()
            .justify_between()
            .px(px(4.0))
            .py(px(2.0))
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
                            .child(title),
                    )
                    .child(
                        div()
                            .font_family("Menlo")
                            .text_size(px(10.5))
                            .text_color(p.text_muted)
                            .child(files.len().to_string()),
                    ),
            );

        if !files.is_empty() {
            let group_action = match group {
                DiffFileGroup::Staged => {
                    small_button("git-unstage-all", "Unstage all", !busy, false, false, p).on_click(
                        cx.listener(|this, _e, _w, cx| {
                            this.git_panel_run_staging_op(
                                "Unstaged all changes.",
                                |r| unstage_all(&r),
                                cx,
                            );
                        }),
                    )
                }
                DiffFileGroup::Unstaged => small_button(
                    "git-stage-all-unstaged",
                    "Stage all",
                    !busy,
                    false,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.git_panel_run_staging_op("Staged all changes.", |r| stage_all(&r), cx);
                })),
                DiffFileGroup::Untracked => small_button(
                    "git-stage-all-untracked",
                    "Stage all",
                    !busy,
                    false,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.git_panel_run_staging_op("Staged all changes.", |r| stage_all(&r), cx);
                })),
            };
            header = header.child(group_action);
        }

        let mut section = div().flex().flex_col().gap(px(2.0)).child(header);
        if files.is_empty() {
            section = section.child(
                div()
                    .px(px(6.0))
                    .py(px(4.0))
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .child("None"),
            );
            return section;
        }

        let selected = self.state.git_panel.changes.selected_file.as_ref();
        for (idx, file) in files.iter().enumerate() {
            let is_selected = selected.is_some_and(|(g, sp, _)| *g == group && sp == &file.path);
            let (badge_txt, badge_color) = file_status_badge(file.status, p);
            let rel_select = file.path.clone();
            let old_select = file.old_path.clone();
            let rel_stage = file.path.clone();
            let rel_discard = file.path.clone();

            let mut row = div()
                .id(SharedString::from(format!("git-change-file-{title}-{idx}")))
                .w_full()
                .px(px(6.0))
                .py(px(4.0))
                .rounded(px(5.0))
                .bg(if is_selected {
                    p.bg_raised
                } else {
                    gpui::rgba(0x0000_0000)
                })
                .hover(|s| if is_selected { s } else { s.bg(p.bg_hover) })
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(badge_color)
                        .w(px(12.0))
                        .child(badge_txt),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .font_family("Menlo")
                        .text_size(px(11.5))
                        .text_color(p.text_primary)
                        .child(file.path.clone()),
                )
                .on_click(cx.listener(move |this, _e, _w, cx| {
                    if this.state.git_panel.changes.select_file(
                        group,
                        rel_select.clone(),
                        old_select.clone(),
                    ) {
                        this.git_panel_load_file_diff(
                            group,
                            rel_select.clone(),
                            old_select.clone(),
                            cx,
                        );
                        cx.notify();
                    }
                }));

            match group {
                DiffFileGroup::Staged => {
                    row = row.child(
                        small_button(
                            SharedString::from(format!("git-file-unstage-{title}-{idx}")),
                            "−",
                            !busy,
                            false,
                            false,
                            p,
                        )
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            cx.stop_propagation();
                            let r = rel_stage.clone();
                            this.git_panel_run_staging_op(
                                "Unstaged file.",
                                move |repo| unstage_file(&repo, &r),
                                cx,
                            );
                        })),
                    );
                }
                DiffFileGroup::Unstaged | DiffFileGroup::Untracked => {
                    row = row
                        .child(
                            small_button(
                                SharedString::from(format!("git-file-stage-{title}-{idx}")),
                                "+",
                                !busy,
                                false,
                                false,
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _e, _w, cx| {
                                    cx.stop_propagation();
                                    let r = rel_stage.clone();
                                    this.git_panel_run_staging_op(
                                        "Staged file.",
                                        move |repo| stage_file(&repo, &r),
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            small_button(
                                SharedString::from(format!("git-file-discard-{title}-{idx}")),
                                "×",
                                !busy,
                                false,
                                true,
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _e, _w, cx| {
                                    cx.stop_propagation();
                                    this.state.git_panel.changes.confirm_discard =
                                        Some(PendingDiscard::File {
                                            path: rel_discard.clone(),
                                            group,
                                        });
                                    cx.notify();
                                },
                            )),
                        );
                }
            }

            section = section.child(row);
        }

        section
    }

    fn render_git_commit_form(
        &self,
        staged_count: usize,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let form = &self.state.git_panel.commit_form;
        let can_submit = form.can_submit_confirmed(staged_count);
        let amend_checked = form.amend;
        let protected_ack = form.protected_branch_acknowledged;
        let amend_ack = form.amend_pushed_acknowledged;

        let mut box_div = div()
            .w_full()
            .flex_shrink_0()
            .p(px(10.0))
            .bg(p.bg_deep)
            .border_t_1()
            .border_color(p.border_hairline)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .w_full()
                    .min_h(px(58.0))
                    .max_h(px(120.0))
                    .rounded(px(6.0))
                    .bg(p.bg_card)
                    .border_1()
                    .border_color(p.border_hairline)
                    .overflow_hidden()
                    .child(self.git_commit_msg_input.clone()),
            );

        if form.needs_protected_branch_warning() {
            let branch_label = form.branch.as_deref().unwrap_or("main");
            box_div = box_div.child(
                div()
                    .p(px(6.0))
                    .rounded(px(5.0))
                    .bg(p.accent_amber_surface)
                    .border_1()
                    .border_color(p.accent_amber_border)
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.accent_amber_ink)
                            .child(format!(
                                "Committing directly to protected branch '{branch_label}'."
                            )),
                    )
                    .child(
                        checkbox_row(
                            "git-commit-ack-protected",
                            protected_ack,
                            "Confirm commit on protected branch",
                            p,
                        )
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.state
                                .git_panel
                                .commit_form
                                .acknowledge_protected_branch(!protected_ack);
                            cx.notify();
                        })),
                    ),
            );
        }

        if form.needs_amend_pushed_warning() {
            box_div = box_div.child(
                div()
                    .p(px(6.0))
                    .rounded(px(5.0))
                    .bg(p.accent_amber_surface)
                    .border_1()
                    .border_color(p.accent_amber_border)
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.accent_amber_ink)
                            .child(
                                "HEAD is already pushed to upstream. Amending rewrites history.",
                            ),
                    )
                    .child(
                        checkbox_row(
                            "git-commit-ack-amend-pushed",
                            amend_ack,
                            "I understand, amend pushed commit",
                            p,
                        )
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.state
                                .git_panel
                                .commit_form
                                .acknowledge_amend_pushed(!amend_ack);
                            cx.notify();
                        })),
                    ),
            );
        }

        let controls = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                checkbox_row("git-commit-amend-toggle", amend_checked, "Amend", p).on_click(
                    cx.listener(move |this, _e, _w, cx| {
                        let _ = this.state.git_panel.commit_form.set_amend(!amend_checked);
                        cx.notify();
                    }),
                ),
            )
            .child(
                small_button(
                    "git-commit-submit",
                    if form.committing {
                        "Committing…"
                    } else if amend_checked {
                        "Amend"
                    } else {
                        "Commit"
                    },
                    can_submit,
                    true,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.git_panel_commit(cx);
                })),
            );

        box_div.child(controls)
    }

    fn render_git_changes_diff_pane(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let changes = &self.state.git_panel.changes;
        let Some((group, ref path, _)) = changes.selected_file else {
            return div()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.0))
                .text_color(p.text_muted)
                .child("Select a file to inspect its diff and stage or discard hunks.");
        };

        let mut container = div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(12.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_deep)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .font_family("Menlo")
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child(path.clone()),
                    )
                    .child(small_badge(
                        match group {
                            DiffFileGroup::Staged => "Staged",
                            DiffFileGroup::Unstaged => "Unstaged",
                            DiffFileGroup::Untracked => "Untracked",
                        },
                        p.bg_raised,
                        p.border_hairline,
                        p.text_secondary,
                    )),
            );

        if changes.diff_loading {
            return container.child(
                div()
                    .p(px(16.0))
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("Loading diff…"),
            );
        }

        if let Some(err) = changes.diff_error.as_deref() {
            return container.child(inline_banner(
                IconName::AlertTriangle,
                err.to_string(),
                p.status_negative_surface,
                p.status_negative_border,
                p.status_negative_ink,
            ));
        }

        let Some(diff) = changes.selected_diff.as_ref() else {
            return container;
        };

        if diff.is_binary {
            return container.child(
                div()
                    .p(px(16.0))
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("Binary file diff cannot be displayed."),
            );
        }

        if diff.hunks.is_empty() {
            return container.child(
                div()
                    .p(px(16.0))
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("No textual hunks to display."),
            );
        }

        let mut scroll = div()
            .id("git-changes-diff-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .overflow_x_scroll()
            .flex()
            .flex_col();

        for (hunk_idx, hunk) in diff.hunks.iter().enumerate() {
            scroll = scroll.child(self.render_diff_hunk(
                path,
                group,
                hunk_idx,
                hunk,
                changes.busy_action,
                p,
                cx,
            ));
        }

        container = container.child(scroll);
        container
    }

    #[allow(clippy::too_many_arguments)]
    fn render_diff_hunk(
        &self,
        rel_path: &str,
        group: DiffFileGroup,
        hunk_idx: usize,
        hunk: &DiffHunk,
        busy: bool,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut header = div()
            .w_full()
            .px(px(10.0))
            .py(px(4.0))
            .bg(p.diff_hunk_bg)
            .border_y_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .font_family("Menlo")
                    .text_size(px(11.0))
                    .text_color(p.diff_hunk_ink)
                    .child(hunk.header.clone()),
            );

        let mut btns = div().flex().items_center().gap(px(4.0)).flex_shrink_0();
        match group {
            DiffFileGroup::Staged => {
                let rel = rel_path.to_string();
                let h = hunk.clone();
                btns = btns.child(
                    small_button(
                        SharedString::from(format!("git-hunk-unstage-{hunk_idx}")),
                        "Unstage hunk",
                        !busy,
                        false,
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        let r = rel.clone();
                        let hk = h.clone();
                        this.git_panel_run_staging_op(
                            "Unstaged hunk.",
                            move |repo| unstage_hunk(&repo, &r, &hk),
                            cx,
                        );
                    })),
                );
            }
            DiffFileGroup::Unstaged => {
                let rel_s = rel_path.to_string();
                let h_s = hunk.clone();
                let rel_d = rel_path.to_string();
                let h_d = hunk.clone();
                btns = btns
                    .child(
                        small_button(
                            SharedString::from(format!("git-hunk-stage-{hunk_idx}")),
                            "Stage hunk",
                            !busy,
                            false,
                            false,
                            p,
                        )
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            let r = rel_s.clone();
                            let hk = h_s.clone();
                            this.git_panel_run_staging_op(
                                "Staged hunk.",
                                move |repo| stage_hunk(&repo, &r, &hk),
                                cx,
                            );
                        })),
                    )
                    .child(
                        small_button(
                            SharedString::from(format!("git-hunk-discard-{hunk_idx}")),
                            "Discard",
                            !busy,
                            false,
                            true,
                            p,
                        )
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.state.git_panel.changes.confirm_discard =
                                Some(PendingDiscard::Hunk {
                                    path: rel_d.clone(),
                                    hunk_index: hunk_idx,
                                    hunk: h_d.clone(),
                                });
                            cx.notify();
                        })),
                    );
            }
            DiffFileGroup::Untracked => {}
        }

        header = header.child(btns);

        let mut hunk_div = div().w_full().flex().flex_col().child(header);
        for line in &hunk.lines {
            let (bg, ink, prefix) = match line.line_type {
                DiffLineType::Add => (p.diff_add_bg, p.diff_add_ink, "+"),
                DiffLineType::Del => (p.diff_del_bg, p.diff_del_ink, "-"),
                DiffLineType::Context => (gpui::rgba(0x0000_0000), p.text_primary, " "),
            };
            let old_no = if line.old_line > 0 {
                line.old_line.to_string()
            } else {
                String::new()
            };
            let new_no = if line.new_line > 0 {
                line.new_line.to_string()
            } else {
                String::new()
            };
            hunk_div = hunk_div.child(
                div()
                    .w_full()
                    .px(px(8.0))
                    .py(px(1.0))
                    .bg(bg)
                    .font_family("Menlo")
                    .text_size(px(11.5))
                    .flex()
                    .items_start()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w(px(34.0))
                            .flex_shrink_0()
                            .text_color(p.text_muted)
                            .child(old_no),
                    )
                    .child(
                        div()
                            .w(px(34.0))
                            .flex_shrink_0()
                            .text_color(p.text_muted)
                            .child(new_no),
                    )
                    .child(div().flex_shrink_0().text_color(ink).child(prefix))
                    .child(
                        div()
                            .flex_1()
                            .text_color(ink)
                            .whitespace_nowrap()
                            .child(line.content.clone()),
                    ),
            );
        }

        hunk_div
    }

    // -----------------------------------------------------------------------
    // Branches Sub-tab
    // -----------------------------------------------------------------------

    fn render_git_branches_sub_tab(
        &self,
        surfaces: &ContentSurfaces,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.state.git_panel.selected_repo_root.is_none() {
            return self.render_git_no_project_state(GitSubTab::Branches, surfaces, p);
        }

        let state = &self.state.git_panel.branches;
        let busy = state.loading || state.switching || state.creating;

        let mut root = div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .w_full()
            .bg(surfaces.col3_bg)
            .flex()
            .flex_col();

        // Toolbar with filter/new-branch input
        root = root.child(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(12.0))
                .py(px(8.0))
                .bg(p.bg_deep)
                .border_b_1()
                .border_color(p.border_hairline)
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(140.0))
                        .h(px(28.0))
                        .rounded(px(6.0))
                        .bg(p.bg_card)
                        .border_1()
                        .border_color(p.border_hairline)
                        .overflow_hidden()
                        .child(self.git_branch_input.clone()),
                )
                .child(
                    small_button(
                        "git-branch-create",
                        if state.creating {
                            "Creating…"
                        } else {
                            "Create branch"
                        },
                        !busy && !state.new_branch_name.trim().is_empty(),
                        true,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.git_panel_create_branch(cx);
                    })),
                )
                .child(
                    small_button(
                        "git-branch-refresh",
                        "Refresh",
                        !state.loading,
                        false,
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.git_panel_refresh_branches(cx);
                    })),
                ),
        );

        if let Some(err) = state.error.as_deref() {
            root = root.child(inline_banner(
                IconName::AlertTriangle,
                err.to_string(),
                p.status_negative_surface,
                p.status_negative_border,
                p.status_negative_ink,
            ));
        }

        // Dirty-tree stash-and-switch prompt
        if let Some(dirty) = state.dirty_tree_prompt.clone() {
            let target = dirty.target_branch.clone();
            root = root.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(10.0))
                    .bg(p.accent_amber_surface)
                    .border_b_1()
                    .border_color(p.accent_amber_border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.accent_amber_ink)
                                    .child(format!(
                                        "Working tree has uncommitted changes — cannot switch to '{}'.",
                                        dirty.target_branch
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.accent_amber_ink)
                                    .child(format!(
                                        "{} staged, {} unstaged, {} untracked, {} conflicted",
                                        dirty.staged_count,
                                        dirty.unstaged_count,
                                        dirty.untracked_count,
                                        dirty.conflicted_count
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .child(
                                small_button("git-dirty-cancel", "Cancel", true, false, false, p)
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.state.git_panel.branches.dismiss_dirty_tree_prompt();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                small_button(
                                    "git-dirty-stash-switch",
                                    "Stash & Switch",
                                    !state.switching,
                                    true,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(move |this, _e, _w, cx| {
                                    this.git_panel_stash_and_switch(target.clone(), cx);
                                })),
                            ),
                    ),
            );
        }

        // Rename dialog banner
        if let Some(rename) = state.rename_dialog.as_ref() {
            let mut card = div()
                .w_full()
                .px(px(12.0))
                .py(px(8.0))
                .bg(p.bg_raised)
                .border_b_1()
                .border_color(p.border_strong)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(p.text_primary)
                                .child(format!(
                                    "Rename '{}' → '{}' (edit in input above)",
                                    rename.old_name, rename.new_name
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    small_button(
                                        "git-rename-cancel",
                                        "Cancel",
                                        true,
                                        false,
                                        false,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |this, _e, _w, cx| {
                                            this.state.git_panel.branches.dismiss_rename_dialog();
                                            this.git_branch_input.update(cx, |input, cx| {
                                                input.restore_text(String::new(), cx);
                                            });
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    small_button(
                                        "git-rename-submit",
                                        if rename.submitting {
                                            "Renaming…"
                                        } else {
                                            "Rename"
                                        },
                                        rename.can_submit(),
                                        true,
                                        false,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |this, _e, _w, cx| {
                                            this.git_panel_submit_rename_branch(cx);
                                        },
                                    )),
                                ),
                        ),
                );
            if let Some(err) = rename.error.as_deref() {
                card = card.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.status_negative_ink)
                        .child(err.to_string()),
                );
            }
            root = root.child(card);
        }

        // Delete dialog banner (-d default, explicit confirmation for -D)
        if let Some(del) = state.delete_dialog.as_ref() {
            let force_confirmed = del.force_confirmed;
            let mut card = div()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .bg(p.status_negative_surface)
                .border_b_1()
                .border_color(p.status_negative_border)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.status_negative_ink)
                                .child(if del.force {
                                    format!(
                                        "Branch '{}' is not fully merged. Force delete (-D)?",
                                        del.branch_name
                                    )
                                } else {
                                    format!("Delete local branch '{}' (-d)?", del.branch_name)
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    small_button(
                                        "git-delete-cancel",
                                        "Cancel",
                                        true,
                                        false,
                                        false,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |this, _e, _w, cx| {
                                            this.state.git_panel.branches.dismiss_delete_dialog();
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    small_button(
                                        "git-delete-confirm",
                                        if del.submitting {
                                            "Deleting…"
                                        } else if del.force {
                                            "Force Delete (-D)"
                                        } else {
                                            "Delete (-d)"
                                        },
                                        del.can_execute(),
                                        false,
                                        true,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |this, _e, _w, cx| {
                                            this.git_panel_submit_delete_branch(cx);
                                        },
                                    )),
                                ),
                        ),
                );
            if del.force {
                if let Some(reason) = del.unmerged_error.as_deref() {
                    card = card.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.status_negative_ink)
                            .child(reason.to_string()),
                    );
                }
                card = card.child(
                    checkbox_row(
                        "git-delete-force-confirm-check",
                        force_confirmed,
                        "I confirm permanent deletion of unmerged commits (-D)",
                        p,
                    )
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        if let Some(d) = this.state.git_panel.branches.delete_dialog.as_mut() {
                            d.confirm_force(!force_confirmed);
                            cx.notify();
                        }
                    })),
                );
            }
            if let Some(err) = del.error.as_deref() {
                card = card.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.status_negative_ink)
                        .child(err.to_string()),
                );
            }
            root = root.child(card);
        }

        // Branch lists
        let filtered = state.filtered_branches();
        let local: Vec<&BranchInfo> = filtered.iter().copied().filter(|b| !b.is_remote).collect();
        let remote: Vec<&BranchInfo> = filtered.iter().copied().filter(|b| b.is_remote).collect();

        let mut list = div()
            .id("git-branches-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .p(px(12.0))
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(self.render_branch_group("Local", &local, p, cx))
            .child(self.render_branch_group("Remote", &remote, p, cx));

        if state.loading && state.branches.is_empty() {
            list = div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.0))
                .text_color(p.text_muted)
                .child("Loading branches…");
        }

        root.child(list)
    }

    fn render_branch_group(
        &self,
        title: &'static str,
        branches: &[&BranchInfo],
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut group = div().flex().flex_col().gap(px(4.0)).child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .px(px(4.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_secondary)
                        .child(title),
                )
                .child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(10.5))
                        .text_color(p.text_muted)
                        .child(branches.len().to_string()),
                ),
        );

        if branches.is_empty() {
            return group.child(
                div()
                    .px(px(6.0))
                    .py(px(4.0))
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .child("No matching branches."),
            );
        }

        let switching = self.state.git_panel.branches.switching;
        for (idx, branch) in branches.iter().enumerate() {
            let short_oid: String = branch.last_commit_oid.chars().take(7).collect();
            let mut row = div()
                .id(SharedString::from(format!("git-branch-row-{title}-{idx}")))
                .w_full()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(6.0))
                .bg(if branch.is_current {
                    p.bg_raised
                } else {
                    p.bg_card
                })
                .border_1()
                .border_color(if branch.is_current {
                    p.border_strong
                } else {
                    p.border_hairline
                })
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0));

            let mut info = div().flex().flex_col().gap(px(2.0)).min_w(px(0.0)).flex_1();
            let mut top_line = div().flex().items_center().gap(px(6.0)).child(
                div()
                    .font_family("Menlo")
                    .text_size(px(12.0))
                    .font_weight(if branch.is_current {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(p.text_primary)
                    .child(branch.name.clone()),
            );

            if branch.is_current {
                top_line = top_line.child(small_badge(
                    "Current",
                    p.status_positive_surface,
                    p.status_positive_border,
                    p.status_positive_ink,
                ));
            }
            if branch.is_protected {
                top_line = top_line.child(small_badge(
                    "Protected",
                    p.accent_amber_surface,
                    p.accent_amber_border,
                    p.accent_amber_ink,
                ));
            }
            if let Some(upstream) = branch.upstream.as_deref() {
                top_line = top_line.child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(10.5))
                        .text_color(p.text_muted)
                        .child(format!(
                            "→ {upstream} (↑{} ↓{})",
                            branch.ahead_behind.ahead, branch.ahead_behind.behind
                        )),
                );
            }

            info = info.child(top_line).child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .font_family("Menlo")
                            .text_size(px(10.5))
                            .text_color(p.text_muted)
                            .child(short_oid),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child(branch.last_commit_subject.clone()),
                    ),
            );

            let mut actions = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
            if !branch.is_remote {
                if !branch.is_current {
                    let target = branch.name.clone();
                    actions = actions.child(
                        small_button(
                            SharedString::from(format!("git-branch-switch-{title}-{idx}")),
                            "Switch",
                            !switching,
                            false,
                            false,
                            p,
                        )
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.git_panel_switch_branch(target.clone(), cx);
                        })),
                    );
                }

                let rename_name = branch.name.clone();
                actions = actions.child(
                    small_button(
                        SharedString::from(format!("git-branch-rename-{title}-{idx}")),
                        "Rename",
                        !switching,
                        false,
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        if this
                            .state
                            .git_panel
                            .branches
                            .open_rename_dialog(&rename_name)
                            .is_ok()
                        {
                            this.git_branch_input.update(cx, |input, cx| {
                                input.restore_text(rename_name.clone(), cx);
                            });
                        }
                        cx.notify();
                    })),
                );

                if !branch.is_current {
                    let del_name = branch.name.clone();
                    actions = actions.child(
                        small_button(
                            SharedString::from(format!("git-branch-delete-{title}-{idx}")),
                            "Delete",
                            !switching,
                            false,
                            true,
                            p,
                        )
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            let _ = this.state.git_panel.branches.open_delete_dialog(&del_name);
                            cx.notify();
                        })),
                    );
                }
            }

            row = row.child(info).child(actions);
            group = group.child(row);
        }

        group
    }

    // -----------------------------------------------------------------------
    // Stash Sub-tab
    // -----------------------------------------------------------------------

    fn render_git_stash_sub_tab(
        &self,
        surfaces: &ContentSurfaces,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.state.git_panel.selected_repo_root.is_none() {
            return self.render_git_no_project_state(GitSubTab::Stash, surfaces, p);
        }

        let state = &self.state.git_panel.stash;

        let mut root = div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .w_full()
            .bg(surfaces.col3_bg)
            .flex()
            .flex_col();

        // Toolbar
        root = root.child(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(12.0))
                .py(px(8.0))
                .bg(p.bg_deep)
                .border_b_1()
                .border_color(p.border_hairline)
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child(format!("Stashes ({})", state.entries.len())),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            small_button("git-stash-new", "New Stash", !state.busy, true, false, p)
                                .on_click(cx.listener(|this, _e, _w, cx| {
                                    this.state.git_panel.stash.open_push_dialog();
                                    this.git_stash_msg_input.update(cx, |input, cx| {
                                        input.restore_text(String::new(), cx);
                                    });
                                    cx.notify();
                                })),
                        )
                        .child(
                            small_button(
                                "git-stash-refresh",
                                "Refresh",
                                !state.loading,
                                false,
                                false,
                                p,
                            )
                            .on_click(cx.listener(
                                |this, _e, _w, cx| {
                                    this.git_panel_refresh_stashes(cx);
                                },
                            )),
                        ),
                ),
        );

        if let Some(err) = state.error.as_deref() {
            root = root.child(inline_banner(
                IconName::AlertTriangle,
                err.to_string(),
                p.status_negative_surface,
                p.status_negative_border,
                p.status_negative_ink,
            ));
        }

        // Active stash dialog banner
        match state.dialog.as_ref() {
            Some(StashDialog::Push(dialog)) => {
                let include_untracked = dialog.include_untracked;
                let mut card = div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(10.0))
                    .bg(p.bg_raised)
                    .border_b_1()
                    .border_color(p.border_strong)
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Push working tree changes to stash"),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(28.0))
                            .rounded(px(6.0))
                            .bg(p.bg_card)
                            .border_1()
                            .border_color(p.border_hairline)
                            .overflow_hidden()
                            .child(self.git_stash_msg_input.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                checkbox_row(
                                    "git-stash-include-untracked",
                                    include_untracked,
                                    "Include untracked files (-u)",
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _e, _w, cx| {
                                        if let Some(StashDialog::Push(d)) =
                                            this.state.git_panel.stash.dialog.as_mut()
                                        {
                                            d.include_untracked = !include_untracked;
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        small_button(
                                            "git-stash-push-cancel",
                                            "Cancel",
                                            true,
                                            false,
                                            false,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _e, _w, cx| {
                                                this.state.git_panel.stash.dismiss_dialog();
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        small_button(
                                            "git-stash-push-submit",
                                            if dialog.submitting {
                                                "Saving…"
                                            } else {
                                                "Stash"
                                            },
                                            !dialog.submitting,
                                            true,
                                            false,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _e, _w, cx| {
                                                this.git_panel_submit_stash_push(cx);
                                            }),
                                        ),
                                    ),
                            ),
                    );
                if let Some(err) = dialog.error.as_deref() {
                    card = card.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.status_negative_ink)
                            .child(err.to_string()),
                    );
                }
                root = root.child(card);
            }
            Some(StashDialog::Pop(dialog)) => {
                let mut card =
                    div()
                        .w_full()
                        .px(px(12.0))
                        .py(px(10.0))
                        .bg(p.bg_raised)
                        .border_b_1()
                        .border_color(p.border_strong)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(div().text_size(px(12.0)).text_color(p.text_primary).child(
                                    format!("Pop {} ({})?", dialog.reference, dialog.summary),
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            small_button(
                                                "git-stash-pop-cancel",
                                                "Cancel",
                                                true,
                                                false,
                                                false,
                                                p,
                                            )
                                            .on_click(
                                                cx.listener(|this, _e, _w, cx| {
                                                    this.state.git_panel.stash.dismiss_dialog();
                                                    cx.notify();
                                                }),
                                            ),
                                        )
                                        .child(
                                            small_button(
                                                "git-stash-pop-confirm",
                                                if dialog.submitting {
                                                    "Popping…"
                                                } else {
                                                    "Pop"
                                                },
                                                !dialog.submitting,
                                                true,
                                                false,
                                                p,
                                            )
                                            .on_click(
                                                cx.listener(|this, _e, _w, cx| {
                                                    this.git_panel_submit_stash_pop(cx);
                                                }),
                                            ),
                                        ),
                                ),
                        );
                if let Some(err) = dialog.error.as_deref() {
                    card = card.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.status_negative_ink)
                            .child(err.to_string()),
                    );
                }
                root = root.child(card);
            }
            Some(StashDialog::Drop(dialog)) => {
                let confirmed = dialog.confirmed;
                let mut card = div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(10.0))
                    .bg(p.status_negative_surface)
                    .border_b_1()
                    .border_color(p.status_negative_border)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.status_negative_ink)
                                    .child(format!(
                                        "Drop {} ({})? This cannot be undone.",
                                        dialog.reference, dialog.summary
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        small_button(
                                            "git-stash-drop-cancel",
                                            "Cancel",
                                            true,
                                            false,
                                            false,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _e, _w, cx| {
                                                this.state.git_panel.stash.dismiss_dialog();
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        small_button(
                                            "git-stash-drop-confirm",
                                            if dialog.submitting {
                                                "Dropping…"
                                            } else {
                                                "Drop"
                                            },
                                            dialog.can_execute(),
                                            false,
                                            true,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _e, _w, cx| {
                                                this.git_panel_submit_stash_drop(cx);
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        checkbox_row(
                            "git-stash-drop-confirm-check",
                            confirmed,
                            "I confirm dropping this stash entry permanently",
                            p,
                        )
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.state.git_panel.stash.confirm_drop(!confirmed);
                            cx.notify();
                        })),
                    );
                if let Some(err) = dialog.error.as_deref() {
                    card = card.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.status_negative_ink)
                            .child(err.to_string()),
                    );
                }
                root = root.child(card);
            }
            None => {}
        }

        // Entries list
        if state.loading && state.entries.is_empty() {
            return root.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("Loading stashes…"),
            );
        }

        if state.entries.is_empty() {
            return root.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(6.0))
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("No stashes saved in this repository."),
            );
        }

        let mut list = div()
            .id("git-stash-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .p(px(12.0))
            .flex()
            .flex_col()
            .gap(px(6.0));

        for (idx, entry) in state.entries.iter().enumerate() {
            let short_oid: String = entry.oid.chars().take(7).collect();
            let pop_ref = entry.reference.clone();
            let drop_ref = entry.reference.clone();

            let mut top_row = div().flex().items_center().gap(px(6.0)).child(
                div()
                    .font_family("Menlo")
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(entry.reference.clone()),
            );
            if let Some(branch) = entry.branch.as_deref() {
                top_row = top_row.child(small_badge(
                    branch.to_string(),
                    p.bg_raised,
                    p.border_hairline,
                    p.text_secondary,
                ));
            }
            top_row = top_row.child(
                div()
                    .font_family("Menlo")
                    .text_size(px(10.5))
                    .text_color(p.text_muted)
                    .child(short_oid),
            );

            let row = div()
                .id(SharedString::from(format!("git-stash-row-{idx}")))
                .w_full()
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(6.0))
                .bg(p.bg_card)
                .border_1()
                .border_color(p.border_hairline)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .min_w(px(0.0))
                        .flex_1()
                        .child(top_row)
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(p.text_primary)
                                .child(entry.message.clone()),
                        )
                        .child(
                            div()
                                .font_family("Menlo")
                                .text_size(px(10.5))
                                .text_color(p.text_muted)
                                .child(entry.date.clone()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .flex_shrink_0()
                        .child(
                            small_button(
                                SharedString::from(format!("git-stash-pop-{idx}")),
                                "Pop",
                                !state.busy,
                                false,
                                false,
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _e, _w, cx| {
                                    let _ = this.state.git_panel.stash.open_pop_dialog(&pop_ref);
                                    cx.notify();
                                },
                            )),
                        )
                        .child(
                            small_button(
                                SharedString::from(format!("git-stash-drop-{idx}")),
                                "Drop",
                                !state.busy,
                                false,
                                true,
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _e, _w, cx| {
                                    let _ = this.state.git_panel.stash.open_drop_dialog(&drop_ref);
                                    cx.notify();
                                },
                            )),
                        ),
                );

            list = list.child(row);
        }

        root.child(list)
    }
}
