//! Themed Git Diff Viewer for Column 3 (Part 3).
//!
//! Uses `ThemeTokens` (`diff_add_*`, `diff_del_*`, `diff_hunk_*`,
//! `diff_renamed_ink`) exclusively, with Lucide SVG icons and English copy
//! aligned to `../agent-manager/web/src/components/chat/DiffPanel.tsx`.

use agent_desk_core::gitdiff::{DiffFileGroup, DiffFileStatus, DiffLineType, DiffSource};
use gpui::{
    AnyElement, Context, Div, Entity, FontWeight, Rgba, SharedString, Stateful, Styled, div, list,
    prelude::*, px,
};

use crate::git_workbench_state::DiscardTarget;
use crate::icons::{IconName, icon};
use crate::project_manager_state::ProjectManagerState;
use crate::state::{DiffFilter, DiffRow, WorkspaceState};
use crate::theme::ThemeTokens;
use crate::view::{AgentDeskView, split_diff_path};

fn tinted(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

/// Returns `(single_char_code, ink_color)` for a Git diff file status badge
/// derived from the active [`ThemeTokens`].
pub fn diff_status_badge_tokens(status: &DiffFileStatus, p: &ThemeTokens) -> (&'static str, Rgba) {
    match status {
        DiffFileStatus::Modified => ("M", p.accent_amber_ink),
        DiffFileStatus::Added => ("A", p.diff_add_ink),
        DiffFileStatus::Deleted => ("D", p.diff_del_ink),
        DiffFileStatus::Renamed => ("R", p.diff_renamed_ink),
        DiffFileStatus::Untracked => ("?", p.text_muted),
    }
}

/// Formats ahead/behind counts as `↑n ↓m` when either count is non-zero.
pub fn format_ahead_behind_badge(ahead: u32, behind: u32) -> Option<String> {
    if ahead == 0 && behind == 0 {
        None
    } else {
        Some(format!("↑{ahead} ↓{behind}"))
    }
}

/// Accent ink color for a working-tree [`DiffFileGroup`] header.
pub fn diff_group_accent_color(group: DiffFileGroup, p: &ThemeTokens) -> Rgba {
    match group {
        DiffFileGroup::Staged => p.diff_add_ink,
        DiffFileGroup::Unstaged => p.accent_amber_ink,
        DiffFileGroup::Untracked => p.text_muted,
    }
}

/// Which staging/discard actions should be displayed for a file/hunk in `source` & `group`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffGroupActions {
    pub can_stage: bool,
    pub can_unstage: bool,
    pub can_discard: bool,
    pub is_untracked_delete: bool,
}

/// Computes available file-level staging/discard actions for a diff entry.
pub fn file_group_actions(source: DiffSource, group: DiffFileGroup) -> DiffGroupActions {
    if source != DiffSource::WorkingTree {
        return DiffGroupActions {
            can_stage: false,
            can_unstage: false,
            can_discard: false,
            is_untracked_delete: false,
        };
    }
    match group {
        DiffFileGroup::Staged => DiffGroupActions {
            can_stage: false,
            can_unstage: true,
            can_discard: false,
            is_untracked_delete: false,
        },
        DiffFileGroup::Unstaged => DiffGroupActions {
            can_stage: true,
            can_unstage: false,
            can_discard: true,
            is_untracked_delete: false,
        },
        DiffFileGroup::Untracked => DiffGroupActions {
            can_stage: true,
            can_unstage: false,
            can_discard: true,
            is_untracked_delete: true,
        },
    }
}

/// Computes available hunk-level staging/discard actions for a diff hunk.
pub fn hunk_group_actions(source: DiffSource, group: DiffFileGroup) -> DiffGroupActions {
    if source != DiffSource::WorkingTree || group == DiffFileGroup::Untracked {
        return DiffGroupActions {
            can_stage: false,
            can_unstage: false,
            can_discard: false,
            is_untracked_delete: false,
        };
    }
    file_group_actions(source, group)
}

/// English empty-state copy for the Diff Viewer summary rows.
fn english_diff_empty_msg(raw: &str) -> SharedString {
    match raw {
        "Thư mục dự án này không phải Git repository." => {
            "This project directory is not a Git repository, so diffs cannot be viewed.".into()
        }
        "Không có thay đổi chưa commit nào." => {
            "No uncommitted changes in this project directory.".into()
        }
        "Chưa có tệp thay đổi nào trong phiên này." => {
            "No changed files in this task yet.".into()
        }
        "Chưa có dữ liệu Git diff." => "No Git diff data available yet.".into(),
        other => other.to_string().into(),
    }
}

impl AgentDeskView {
    pub(crate) fn render_diff_body(
        &self,
        p: &'static ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.diff_rows.is_empty() {
            return div()
                .flex_1()
                .min_h(px(0.0))
                .p(px(16.0))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .px(px(18.0))
                        .py(px(14.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_card)
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(13.0))
                        .text_color(p.text_muted)
                        .child(icon(IconName::FileDiff, p.text_muted, px(16.0)))
                        .child("Preparing Git diff..."),
                )
                .into_any_element();
        }

        let show_workbench = self
            .state
            .active_diff_state()
            .and_then(|diff| diff.summary.as_ref())
            .is_some_and(|summary| summary.is_git_repo);

        let view_entity = cx.entity().clone();
        let mut root = div()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .px(px(16.0))
            .py(px(12.0))
            .flex()
            .flex_col();

        if show_workbench {
            root = root.child(self.render_git_workbench_header(p, cx));
        }

        root.child(
            list(self.diff_list.clone(), move |ix, _window, cx| {
                let view = view_entity.read(cx);
                let Some(row) = view.diff_rows.get(ix) else {
                    return div().into_any_element();
                };
                match row {
                    DiffRow::SummaryBar => view.render_diff_summary_bar(p).into_any_element(),
                    DiffRow::InlineError(err) => view
                        .render_diff_inline_error(ix, err, p, view_entity.clone())
                        .into_any_element(),
                    DiffRow::TruncatedSummary { shown, total } => view
                        .render_diff_truncated_summary(*shown, *total, p)
                        .into_any_element(),
                    DiffRow::FilterBar {
                        task_count,
                        all_count,
                        active_filter,
                    } => view
                        .render_diff_filter_bar(
                            *task_count,
                            *all_count,
                            *active_filter,
                            p,
                            view_entity.clone(),
                        )
                        .into_any_element(),
                    DiffRow::EmptyState(msg) => {
                        view.render_diff_empty_state(msg, p).into_any_element()
                    }
                    DiffRow::GroupHeader {
                        group,
                        count,
                        collapsed,
                    } => view
                        .render_diff_group_header(
                            ix,
                            *group,
                            *count,
                            *collapsed,
                            p,
                            view_entity.clone(),
                        )
                        .into_any_element(),
                    DiffRow::FileHeader { path } => view
                        .render_diff_file_header(ix, path, p, view_entity.clone())
                        .into_any_element(),
                    DiffRow::FileStatus {
                        path,
                        message,
                        is_error,
                    } => {
                        let is_last = view.is_last_row_for_diff_file(ix, path);
                        view.render_diff_file_status(
                            ix,
                            path,
                            message,
                            *is_error,
                            is_last,
                            p,
                            view_entity.clone(),
                        )
                        .into_any_element()
                    }
                    DiffRow::HunkHeader {
                        path,
                        hunk_idx,
                        header,
                    } => {
                        let is_last = view.is_last_row_for_diff_file(ix, path);
                        view.render_diff_hunk_header(
                            ix,
                            path,
                            *hunk_idx,
                            header,
                            is_last,
                            p,
                            view_entity.clone(),
                        )
                        .into_any_element()
                    }
                    DiffRow::DiffLine {
                        path,
                        hunk_idx,
                        line_idx,
                    } => {
                        let is_last = view.is_last_row_for_diff_file(ix, path);
                        view.render_diff_line(
                            path,
                            *hunk_idx,
                            *line_idx,
                            is_last,
                            p,
                            view_entity.clone(),
                        )
                        .into_any_element()
                    }
                    DiffRow::FileTruncated { path } => {
                        let is_last = view.is_last_row_for_diff_file(ix, path);
                        view.render_diff_file_truncated(is_last, p)
                            .into_any_element()
                    }
                }
            })
            .flex_1()
            .min_h(px(0.0))
            .size_full(),
        )
        .into_any_element()
    }

    fn render_git_workbench_header(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let Some(diff) = self.state.active_diff_state() else {
            return div();
        };
        let branch_label = diff
            .summary
            .as_ref()
            .map(|s| s.branch.as_str())
            .filter(|b| !b.trim().is_empty())
            .unwrap_or("HEAD")
            .to_string();
        let is_protected = diff.workbench.commit_bar.is_protected_branch;
        let branch_open = diff.workbench.branch_switcher.open;
        let stash_open = diff.workbench.stash_list.open;
        let stash_count = diff.workbench.stash_list.entries.len();
        let log_open = diff.workbench.commit_log.open;
        let inspecting_commit = diff.inspected_commit.is_some();

        type ToggleHandler = Box<dyn Fn(&mut AgentDeskView, &mut Context<AgentDeskView>)>;
        let make_toggle_btn = |id: &'static str,
                               active: bool,
                               ic: IconName,
                               label: String,
                               badge: Option<String>,
                               on_click: ToggleHandler| {
            let bg = if active {
                tinted(p.accent_primary, 0.16)
            } else {
                p.bg_raised
            };
            let hover = if active {
                tinted(p.accent_primary, 0.24)
            } else {
                p.bg_hover
            };
            let border = if active {
                p.accent_primary
            } else {
                p.border_hairline
            };
            let ink = if active {
                p.text_primary
            } else {
                p.text_secondary
            };
            let mut btn = div()
                .id(id)
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(border)
                .bg(bg)
                .hover(move |s| s.bg(hover))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ink)
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    on_click(this, cx);
                }))
                .child(icon(
                    ic,
                    if active {
                        p.accent_primary
                    } else {
                        p.text_muted
                    },
                    px(12.5),
                ))
                .child(label);
            if let Some(badge_text) = badge {
                btn = btn.child(
                    div()
                        .px(px(5.0))
                        .py(px(0.5))
                        .rounded(px(999.0))
                        .bg(tinted(p.accent_primary, 0.18))
                        .font_family("Menlo")
                        .text_size(px(10.0))
                        .text_color(p.link_ink)
                        .child(badge_text),
                );
            }
            btn
        };

        let toolbar = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.0))
                    .child(make_toggle_btn(
                        "git-branch-switcher-btn",
                        branch_open,
                        IconName::GitBranch,
                        if is_protected {
                            format!("{branch_label} (protected)")
                        } else {
                            branch_label
                        },
                        None,
                        Box::new(|this, cx| this.handle_toggle_branch_switcher(cx)),
                    ))
                    .child(make_toggle_btn(
                        "git-stash-drawer-btn",
                        stash_open,
                        IconName::Layers,
                        "Stash".to_string(),
                        (stash_count > 0).then(|| stash_count.to_string()),
                        Box::new(|this, cx| this.handle_toggle_stash_drawer(cx)),
                    ))
                    .child(make_toggle_btn(
                        "git-commit-log-btn",
                        log_open,
                        IconName::Clock,
                        "Log".to_string(),
                        None,
                        Box::new(|this, cx| this.handle_toggle_commit_log(cx)),
                    )),
            );

        let mut wrapper = div()
            .w_full()
            .pb(px(8.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(toolbar);

        if branch_open {
            wrapper = wrapper.child(self.render_branch_switcher_panel(p, cx));
        }
        if stash_open {
            wrapper = wrapper.child(self.render_stash_drawer(p, cx));
        }
        if log_open {
            wrapper = wrapper.child(self.render_commit_log_panel(p, cx));
        }
        if inspecting_commit {
            wrapper = wrapper.child(self.render_commit_inspection_banner(p, cx));
        } else {
            wrapper = wrapper.child(self.render_git_commit_bar(p, cx));
        }

        wrapper
    }

    fn render_git_commit_bar(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let Some(diff) = self.state.active_diff_state() else {
            return div();
        };
        let bar = &diff.workbench.commit_bar;
        let staged_count = diff.staged_file_count();
        let can_commit = bar.can_commit(staged_count);
        let can_push = bar.can_commit_and_push(staged_count);
        let generating = bar.generating_message;
        let committing = bar.committing;
        let pushing = bar.pushing;
        let pending_protected = bar.pending_protected_action;
        let branch_name = bar.branch.as_deref().unwrap_or("main").to_string();

        let ai_btn = div()
            .id("git-ai-commit-msg-btn")
            .flex_shrink_0()
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(tinted(p.accent_primary, 0.45))
            .bg(tinted(p.accent_primary, 0.12))
            .when(!generating, |el| {
                el.hover(|s| s.bg(tinted(p.accent_primary, 0.22)))
                    .cursor_pointer()
            })
            .when(generating, |el| el.opacity(0.6))
            .flex()
            .items_center()
            .gap(px(4.0))
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.link_ink)
            .when(!generating, |el| {
                el.on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_git_ai_generate_commit_message(cx);
                }))
            })
            .child(icon(IconName::Bot, p.link_ink, px(12.0)))
            .child(if generating {
                "Generating..."
            } else {
                "AI Message"
            });

        let commit_btn = div()
            .id("git-commit-btn")
            .flex_shrink_0()
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if can_commit {
                tinted(p.diff_add_ink, 0.5)
            } else {
                p.border_hairline
            })
            .bg(if can_commit {
                tinted(p.diff_add_ink, 0.16)
            } else {
                p.bg_raised
            })
            .when(can_commit, |el| {
                el.hover(|s| s.bg(tinted(p.diff_add_ink, 0.26)))
                    .cursor_pointer()
            })
            .when(!can_commit, |el| el.opacity(0.5))
            .text_size(px(11.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if can_commit {
                p.diff_add_ink
            } else {
                p.text_muted
            })
            .when(can_commit, |el| {
                el.on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_git_commit(false, cx);
                }))
            })
            .child(if committing && !pushing {
                "Committing..."
            } else {
                "Commit"
            });

        let commit_push_btn = div()
            .id("git-commit-and-push-btn")
            .flex_shrink_0()
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if can_push {
                p.accent_primary
            } else {
                p.border_hairline
            })
            .bg(if can_push {
                tinted(p.accent_primary, 0.18)
            } else {
                p.bg_raised
            })
            .when(can_push, |el| {
                el.hover(|s| s.bg(tinted(p.accent_primary, 0.28)))
                    .cursor_pointer()
            })
            .when(!can_push, |el| el.opacity(0.5))
            .text_size(px(11.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if can_push {
                p.text_primary
            } else {
                p.text_muted
            })
            .when(can_push, |el| {
                el.on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_git_commit(true, cx);
                }))
            })
            .child(if pushing {
                "Pushing..."
            } else {
                "Commit & Push"
            });

        let mut panel = div()
            .w_full()
            .p(px(8.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.git_commit_msg_input.clone()),
                    )
                    .child(ai_btn)
                    .child(commit_btn)
                    .child(commit_push_btn),
            );

        if let Some(action) = pending_protected {
            let action_label = match action {
                crate::git_workbench_state::PendingProtectedAction::Commit => "commit directly to",
                crate::git_workbench_state::PendingProtectedAction::CommitAndPush => {
                    "commit and push directly to"
                }
            };
            panel = panel.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.accent_amber_border)
                    .bg(p.accent_amber_surface)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(11.5))
                            .text_color(p.accent_amber_ink)
                            .child(icon(IconName::AlertTriangle, p.accent_amber_ink, px(13.0)))
                            .child(format!(
                                "Protected branch `{branch_name}`: confirm {action_label} `{branch_name}`? (Force-push is disabled.)"
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("git-protected-cancel-btn")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    .bg(p.bg_raised)
                                    .hover(|s| s.bg(p.bg_hover))
                                    .cursor_pointer()
                                    .text_size(px(11.0))
                                    .text_color(p.text_primary)
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.handle_git_cancel_protected_commit(cx);
                                    }))
                                    .child("Cancel"),
                            )
                            .child(
                                div()
                                    .id("git-protected-confirm-btn")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .border_1()
                                    .border_color(p.accent_amber_border)
                                    .bg(tinted(p.accent_amber_ink, 0.2))
                                    .hover(|s| s.bg(tinted(p.accent_amber_ink, 0.3)))
                                    .cursor_pointer()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.accent_amber_ink)
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.handle_git_confirm_protected_commit(cx);
                                    }))
                                    .child("Confirm"),
                            ),
                    ),
            );
        }

        if let Some(err) = &bar.error {
            panel = panel.child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.status_negative_ink)
                    .child(err.clone()),
            );
        } else if let Some(msg) = &bar.status_message {
            panel = panel.child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.diff_add_ink)
                    .child(msg.clone()),
            );
        }

        panel
    }

    fn render_branch_switcher_panel(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let Some(diff) = self.state.active_diff_state() else {
            return div();
        };
        let switcher = &diff.workbench.branch_switcher;
        let filtered = switcher.filtered_branches();
        let can_create = !switcher.creating && !switcher.new_branch_name.trim().is_empty();

        let mut panel = div()
            .w_full()
            .p(px(8.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.git_branch_input.clone()),
                    )
                    .child(
                        div()
                            .id("git-create-branch-btn")
                            .flex_shrink_0()
                            .px(px(9.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_raised)
                            .when(can_create, |el| {
                                el.hover(|s| s.bg(p.bg_hover)).cursor_pointer()
                            })
                            .when(!can_create, |el| el.opacity(0.5))
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .when(can_create, |el| {
                                el.on_click(cx.listener(|this, _event, _window, cx| {
                                    this.handle_create_branch(cx);
                                }))
                            })
                            .child(icon(IconName::GitBranchPlus, p.text_muted, px(12.0)))
                            .child(if switcher.creating {
                                "Creating..."
                            } else {
                                "Create"
                            }),
                    ),
            );

        if let Some(dirty) = &switcher.dirty_tree_prompt {
            let prompt_msg = crate::git_workbench_state::format_dirty_tree_summary(dirty);
            panel = panel.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.accent_amber_border)
                    .bg(p.accent_amber_surface)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(11.5))
                            .text_color(p.accent_amber_ink)
                            .child(icon(IconName::AlertTriangle, p.accent_amber_ink, px(13.0)))
                            .child(prompt_msg),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("git-dirty-switch-cancel-btn")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    .bg(p.bg_raised)
                                    .hover(|s| s.bg(p.bg_hover))
                                    .cursor_pointer()
                                    .text_size(px(11.0))
                                    .text_color(p.text_primary)
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.handle_dismiss_dirty_tree_prompt(cx);
                                    }))
                                    .child("Cancel"),
                            )
                            .child(
                                div()
                                    .id("git-stash-and-switch-btn")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .border_1()
                                    .border_color(p.accent_amber_border)
                                    .bg(tinted(p.accent_amber_ink, 0.2))
                                    .hover(|s| s.bg(tinted(p.accent_amber_ink, 0.3)))
                                    .cursor_pointer()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.accent_amber_ink)
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.handle_stash_and_switch_branch(cx);
                                    }))
                                    .child("Stash & Switch"),
                            ),
                    ),
            );
        }

        if let Some(err) = &switcher.error {
            panel = panel.child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.status_negative_ink)
                    .child(err.clone()),
            );
        }

        if switcher.loading {
            panel = panel.child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .child("Loading branches..."),
            );
        } else if filtered.is_empty() {
            panel = panel.child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .child("No matching branches."),
            );
        } else {
            let mut rows = div()
                .id("git-branch-list-scroll")
                .w_full()
                .max_h(px(180.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(2.0));
            for (idx, branch) in filtered.iter().enumerate() {
                let target_name = branch.name.clone();
                let is_current = branch.is_current;
                let is_remote = branch.is_remote;
                let is_protected = branch.is_protected;
                rows = rows.child(
                    div()
                        .id(SharedString::from(format!("git-branch-item-{idx}")))
                        .w_full()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(if is_current {
                            tinted(p.accent_primary, 0.14)
                        } else {
                            p.bg_card
                        })
                        .hover(|s| s.bg(p.bg_hover))
                        .when(!is_current && !is_remote, |el| el.cursor_pointer())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .when(!is_current && !is_remote, |el| {
                            el.on_click(cx.listener(move |this, _event, _window, cx| {
                                this.handle_switch_branch(target_name.clone(), cx);
                            }))
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .min_w(px(0.0))
                                .font_family("Menlo")
                                .text_size(px(11.5))
                                .text_color(if is_current {
                                    p.text_primary
                                } else {
                                    p.text_secondary
                                })
                                .child(icon(
                                    IconName::GitBranch,
                                    if is_current {
                                        p.accent_primary
                                    } else {
                                        p.text_muted
                                    },
                                    px(11.5),
                                ))
                                .child(branch.name.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .flex_shrink_0()
                                .when(is_protected, |el| {
                                    el.child(
                                        div()
                                            .px(px(5.0))
                                            .py(px(0.5))
                                            .rounded(px(999.0))
                                            .bg(p.accent_amber_surface)
                                            .text_size(px(10.0))
                                            .text_color(p.accent_amber_ink)
                                            .child("protected"),
                                    )
                                })
                                .when(is_remote, |el| {
                                    el.child(
                                        div()
                                            .px(px(5.0))
                                            .py(px(0.5))
                                            .rounded(px(999.0))
                                            .bg(p.bg_raised)
                                            .text_size(px(10.0))
                                            .text_color(p.text_muted)
                                            .child("remote"),
                                    )
                                })
                                .when(is_current, |el| {
                                    el.child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(p.link_ink)
                                            .child("current"),
                                    )
                                }),
                        ),
                );
            }
            panel = panel.child(rows);
        }

        panel
    }

    fn render_stash_drawer(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let Some(diff) = self.state.active_diff_state() else {
            return div();
        };
        let stashes = &diff.workbench.stash_list;
        let include_untracked = stashes.include_untracked;
        let busy = stashes.busy;

        let mut panel = div()
            .w_full()
            .p(px(8.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.git_stash_msg_input.clone()),
                    )
                    .child(
                        div()
                            .id("git-stash-untracked-toggle")
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(if include_untracked {
                                p.accent_primary
                            } else {
                                p.border_hairline
                            })
                            .bg(if include_untracked {
                                tinted(p.accent_primary, 0.14)
                            } else {
                                p.bg_raised
                            })
                            .hover(|s| s.bg(p.bg_hover))
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .text_color(if include_untracked {
                                p.text_primary
                            } else {
                                p.text_secondary
                            })
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.handle_toggle_stash_include_untracked(cx);
                            }))
                            .child("Untracked"),
                    )
                    .child(
                        div()
                            .id("git-stash-push-btn")
                            .flex_shrink_0()
                            .px(px(9.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_raised)
                            .when(!busy, |el| el.hover(|s| s.bg(p.bg_hover)).cursor_pointer())
                            .when(busy, |el| el.opacity(0.5))
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .when(!busy, |el| {
                                el.on_click(cx.listener(|this, _event, _window, cx| {
                                    this.handle_push_stash(cx);
                                }))
                            })
                            .child("Push"),
                    ),
            );

        if let Some(err) = &stashes.error {
            panel = panel.child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.status_negative_ink)
                    .child(err.clone()),
            );
        }

        if stashes.loading {
            panel = panel.child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .child("Loading stashes..."),
            );
        } else if stashes.entries.is_empty() {
            panel = panel.child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .child("No stashes saved yet."),
            );
        } else {
            let mut rows = div()
                .id("git-stash-list-scroll")
                .w_full()
                .max_h(px(180.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(4.0));
            for (idx, entry) in stashes.entries.iter().enumerate() {
                let reference = entry.reference.clone();
                let branch_tag = entry.branch.clone().unwrap_or_default();
                rows = rows.child(
                    div()
                        .w_full()
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .font_family("Menlo")
                                        .text_size(px(10.5))
                                        .text_color(p.link_ink)
                                        .child(entry.reference.clone()),
                                )
                                .when(!branch_tag.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .font_family("Menlo")
                                            .text_size(px(10.5))
                                            .text_color(p.text_muted)
                                            .child(branch_tag),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .overflow_x_hidden()
                                        .text_size(px(11.5))
                                        .text_color(p.text_primary)
                                        .child(entry.message.clone()),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("git-stash-pop-{idx}")))
                                .flex_shrink_0()
                                .px(px(7.0))
                                .py(px(2.5))
                                .rounded(px(5.0))
                                .border_1()
                                .border_color(p.border_hairline)
                                .bg(p.bg_card)
                                .when(!busy, |el| el.hover(|s| s.bg(p.bg_hover)).cursor_pointer())
                                .when(busy, |el| el.opacity(0.5))
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .when(!busy, |el| {
                                    el.on_click(cx.listener(move |this, _event, _window, cx| {
                                        this.handle_pop_stash(Some(reference.clone()), cx);
                                    }))
                                })
                                .child("Pop"),
                        ),
                );
            }
            panel = panel.child(rows);
        }

        panel
    }

    fn render_commit_log_panel(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let Some(diff) = self.state.active_diff_state() else {
            return div();
        };
        let log = &diff.workbench.commit_log;

        let mut panel = div()
            .w_full()
            .p(px(8.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Recent commits"),
                    )
                    .child(
                        div()
                            .id("git-commit-log-refresh-btn")
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .hover(|s| s.bg(p.bg_hover))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.handle_refresh_commit_log(cx);
                            }))
                            .child(icon(IconName::RefreshCw, p.text_muted, px(11.0)))
                            .child("Refresh"),
                    ),
            );

        if let Some(err) = &log.error {
            panel = panel.child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.status_negative_ink)
                    .child(err.clone()),
            );
        }

        if log.loading {
            panel = panel.child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .child("Loading commits..."),
            );
        } else if log.entries.is_empty() {
            panel = panel.child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .child("No commits yet."),
            );
        } else {
            let mut rows = div()
                .id("git-commit-log-scroll")
                .w_full()
                .max_h(px(200.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(2.0));
            for (idx, entry) in log.entries.iter().enumerate() {
                let is_selected = log.selected_sha.as_deref() == Some(entry.sha.as_str());
                let entry_clone = entry.clone();
                rows = rows.child(
                    div()
                        .id(SharedString::from(format!("git-commit-log-item-{idx}")))
                        .w_full()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(if is_selected {
                            tinted(p.accent_primary, 0.16)
                        } else {
                            p.bg_card
                        })
                        .hover(|s| s.bg(p.bg_hover))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.handle_inspect_commit(entry_clone.clone(), cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family("Menlo")
                                        .text_size(px(11.0))
                                        .text_color(p.link_ink)
                                        .child(entry.short_sha.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .overflow_x_hidden()
                                        .text_size(px(11.5))
                                        .text_color(p.text_primary)
                                        .child(entry.subject.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.5))
                                .text_color(p.text_muted)
                                .child(entry.author.clone()),
                        ),
                );
            }
            panel = panel.child(rows);
        }

        panel
    }

    fn render_commit_inspection_banner(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let Some(entry) = self
            .state
            .active_diff_state()
            .and_then(|d| d.inspected_commit.as_ref())
        else {
            return div();
        };

        div()
            .w_full()
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(tinted(p.link_ink, 0.45))
            .bg(p.diff_hunk_bg)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .font_family("Menlo")
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.diff_hunk_ink)
                            .child(entry.short_sha.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_x_hidden()
                            .text_size(px(12.0))
                            .text_color(p.text_primary)
                            .child(entry.subject.clone()),
                    ),
            )
            .child(
                div()
                    .id("git-exit-commit-inspect-btn")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(3.5))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(|s| s.bg(p.bg_hover))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_primary)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_exit_commit_inspection(cx);
                    }))
                    .child(icon(IconName::ArrowLeft, p.text_muted, px(11.0)))
                    .child("Back to working tree"),
            )
    }

    fn is_last_row_for_diff_file(&self, ix: usize, path: &str) -> bool {
        match self.diff_rows.get(ix.saturating_add(1)) {
            Some(
                DiffRow::FileStatus { path: next, .. }
                | DiffRow::HunkHeader { path: next, .. }
                | DiffRow::DiffLine { path: next, .. }
                | DiffRow::FileTruncated { path: next },
            ) => next != path,
            _ => true,
        }
    }

    fn render_diff_summary_bar(&self, p: &ThemeTokens) -> Div {
        let Some(diff) = self.state.active_diff_state() else {
            return div();
        };
        let Some(summary) = &diff.summary else {
            return div();
        };

        let branch_name = if summary.branch.trim().is_empty() {
            "HEAD"
        } else {
            summary.branch.as_str()
        };
        let files_noun = if summary.total_files == 1 {
            "file"
        } else {
            "files"
        };

        let mut left = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(8.0))
            .min_w(px(0.0))
            .child(
                div()
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .font_family("Menlo")
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_primary)
                    .child(icon(IconName::GitBranch, p.text_muted, px(12.0)))
                    .child(branch_name.to_string()),
            );

        if let Some(ab_text) = format_ahead_behind_badge(summary.ahead, summary.behind) {
            left = left.child(
                div()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .font_family("Menlo")
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if summary.behind > 0 {
                        p.accent_amber_ink
                    } else {
                        p.diff_add_ink
                    })
                    .child(ab_text),
            );
        }

        if summary.source == DiffSource::Committed {
            left = left.child(
                div()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(tinted(p.link_ink, 0.45))
                    .bg(p.diff_hunk_bg)
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.diff_hunk_ink)
                    .child("Committed"),
            );
        }

        left = left
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child(format!("{} {files_noun}", summary.total_files)),
            )
            .child(
                div()
                    .font_family("Menlo")
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.diff_add_ink)
                    .child(format!("+{}", summary.total_additions)),
            )
            .child(
                div()
                    .font_family("Menlo")
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.diff_del_ink)
                    .child(format!("-{}", summary.total_deletions)),
            );

        let mut bar = div()
            .w_full()
            .px(px(12.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(left);

        if diff.loading {
            bar = bar.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.5))
                    .text_color(p.link_ink)
                    .child("Refreshing..."),
            );
        }

        div().w_full().pb(px(8.0)).child(bar)
    }

    fn render_diff_inline_error(
        &self,
        ix: usize,
        err: &str,
        p: &ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Div {
        let active_id = self.state.selected_session_id.clone();
        let retry_hover = tinted(p.status_negative, 0.25);
        let retry_btn = div()
            .id(SharedString::from(format!("diff-inline-retry-{ix}")))
            .flex_shrink_0()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(p.status_negative_border)
            .bg(p.status_negative_surface)
            .hover(move |style| style.bg(retry_hover))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(4.0))
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.status_negative_ink)
            .on_click(move |_event, _window, cx| {
                if let Some(session_id) = active_id.clone() {
                    view_entity.update(cx, |this, cx| {
                        this.request_diff_summary_load(session_id, true, cx);
                    });
                }
            })
            .child(icon(IconName::RefreshCw, p.status_negative_ink, px(12.0)))
            .child("Retry");

        div().w_full().pb(px(8.0)).child(
            div()
                .w_full()
                .min_w(px(0.0))
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(p.status_negative_border)
                .bg(p.status_negative_surface)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(12.0))
                        .text_color(p.status_negative_ink)
                        .child(err.to_string()),
                )
                .child(retry_btn),
        )
    }

    fn render_diff_truncated_summary(&self, shown: usize, total: usize, p: &ThemeTokens) -> Div {
        div().w_full().pb(px(8.0)).child(
            div()
                .w_full()
                .min_w(px(0.0))
                .px(px(12.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(p.accent_amber_border)
                .bg(p.accent_amber_surface)
                .text_size(px(12.0))
                .text_color(p.accent_amber_ink)
                .child(format!(
                    "Showing {shown} of {total} changed files (capped to keep smooth)."
                )),
        )
    }

    fn render_diff_filter_bar(
        &self,
        task_count: usize,
        all_count: usize,
        active_filter: DiffFilter,
        p: &ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Div {
        let task_active = active_filter == DiffFilter::Task;
        let all_active = active_filter == DiffFilter::All;

        let make_chip = |id: &'static str,
                         label: String,
                         active: bool,
                         target: DiffFilter,
                         entity: Entity<Self>| {
            let idle_bg = if active {
                tinted(p.accent_primary, 0.16)
            } else {
                p.bg_card
            };
            let hover_bg = if active {
                tinted(p.accent_primary, 0.24)
            } else {
                p.bg_hover
            };
            let border = if active {
                p.accent_primary
            } else {
                p.border_hairline
            };
            let ink = if active {
                p.text_primary
            } else {
                p.text_secondary
            };
            div()
                .id(id)
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(999.0))
                .border_1()
                .border_color(border)
                .bg(idle_bg)
                .hover(move |style| style.bg(hover_bg))
                .cursor_pointer()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ink)
                .on_click(move |_event, _window, cx| {
                    entity.update(cx, |this, cx| {
                        this.handle_set_diff_filter(target, cx);
                    });
                })
                .child(label)
        };

        div()
            .w_full()
            .pb(px(4.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(make_chip(
                "diff-filter-task-btn",
                format!("This session ({task_count})"),
                task_active,
                DiffFilter::Task,
                view_entity.clone(),
            ))
            .child(make_chip(
                "diff-filter-all-btn",
                format!("All changes ({all_count})"),
                all_active,
                DiffFilter::All,
                view_entity,
            ))
    }

    fn render_diff_empty_state(&self, msg: &'static str, p: &ThemeTokens) -> Div {
        div()
            .w_full()
            .py(px(28.0))
            .px(px(16.0))
            .flex()
            .justify_center()
            .items_center()
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(p.text_muted)
                    .child(english_diff_empty_msg(msg)),
            )
    }

    fn render_diff_group_header(
        &self,
        ix: usize,
        group: DiffFileGroup,
        count: usize,
        collapsed: bool,
        p: &ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Div {
        let accent = diff_group_accent_color(group, p);
        let label = crate::git_workbench_state::diff_group_label(group);
        let is_working_tree = self
            .state
            .active_diff_state()
            .and_then(|diff| diff.summary.as_ref())
            .is_some_and(|summary| summary.source == DiffSource::WorkingTree);

        let left = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .min_w(px(0.0))
            .child(icon(
                if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                },
                p.text_muted,
                px(13.0),
            ))
            .child(
                div()
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded(px(999.0))
                    .bg(accent)
                    .flex_shrink_0(),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(label),
            )
            .child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(tinted(accent, 0.35))
                    .bg(tinted(accent, 0.12))
                    .font_family("Menlo")
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(accent)
                    .child(count.to_string()),
            );

        let mut right = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
        if is_working_tree {
            let hover_bg = p.bg_hover;
            let action_entity = view_entity.clone();
            let (btn_id, btn_label, btn_icon, is_unstage) = match group {
                DiffFileGroup::Staged => (
                    format!("diff-group-unstage-all-{ix}"),
                    "Unstage all",
                    IconName::RotateCcw,
                    true,
                ),
                DiffFileGroup::Unstaged | DiffFileGroup::Untracked => (
                    format!("diff-group-stage-all-{ix}"),
                    "Stage all",
                    IconName::Plus,
                    false,
                ),
            };
            right = right.child(
                div()
                    .id(SharedString::from(btn_id))
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        action_entity.update(cx, |this, cx| {
                            if is_unstage {
                                this.handle_git_unstage_all(cx);
                            } else {
                                this.handle_git_stage_all(cx);
                            }
                        });
                    })
                    .child(icon(btn_icon, accent, px(10.5)))
                    .child(btn_label),
            );
        }

        let toggle_entity = view_entity;
        let hover_bg = p.bg_hover;
        div().w_full().pt(px(10.0)).pb(px(2.0)).child(
            div()
                .id(SharedString::from(format!("diff-group-hdr-{ix}")))
                .w_full()
                .px(px(8.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .hover(move |s| s.bg(hover_bg))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .on_click(move |_event, _window, cx| {
                    toggle_entity.update(cx, |this, cx| {
                        this.handle_toggle_diff_group(group, cx);
                    });
                })
                .child(left)
                .child(right),
        )
    }

    fn render_diff_file_header(
        &self,
        ix: usize,
        path: &str,
        p: &ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Div {
        let Some(diff) = self.state.active_diff_state() else {
            return div();
        };
        let Some(summary) = &diff.summary else {
            return div();
        };
        let Some(file) = summary.files.iter().find(|item| item.path == path) else {
            return div();
        };

        let expanded = diff.expanded_files.contains(path);
        let (status_code, status_color) = diff_status_badge_tokens(&file.status, p);
        let (dir_prefix, file_name) = split_diff_path(&file.path);
        let show_task_chip = summary.has_task_filter
            && WorkspaceState::effective_diff_filter(summary, diff.filter) == DiffFilter::All
            && file.touched_by_task;

        let mut path_row = div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_x_hidden()
            .flex()
            .items_center()
            .gap(px(0.0))
            .font_family("Menlo")
            .text_size(px(12.0));

        if file.status == DiffFileStatus::Renamed && !file.old_path.is_empty() {
            path_row = path_row.child(
                div()
                    .text_color(p.text_muted)
                    .child(format!("{} -> ", file.old_path)),
            );
        }
        if !dir_prefix.is_empty() {
            path_row = path_row.child(
                div()
                    .text_color(p.text_secondary)
                    .child(dir_prefix.to_string()),
            );
        }
        path_row = path_row.child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_primary)
                .child(file_name.to_string()),
        );

        let mut left = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(20.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(tinted(status_color, 0.40))
                    .bg(tinted(status_color, 0.14))
                    .flex()
                    .justify_center()
                    .font_family("Menlo")
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(status_color)
                    .child(status_code),
            )
            .child(path_row);

        if show_task_chip {
            left = left.child(
                div()
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(tinted(p.accent_primary, 0.35))
                    .bg(tinted(p.accent_primary, 0.14))
                    .text_size(px(10.5))
                    .text_color(p.link_ink)
                    .child("This session"),
            );
        }

        let mut right = div().flex().items_center().gap(px(8.0)).flex_shrink_0();
        if file.is_binary {
            right = right.child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(p.bg_raised)
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .child("Binary"),
            );
        } else {
            right = right
                .child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(11.5))
                        .text_color(p.diff_add_ink)
                        .child(format!("+{}", file.additions)),
                )
                .child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(11.5))
                        .text_color(p.diff_del_ink)
                        .child(format!("-{}", file.deletions)),
                );
        }
        let actions = file_group_actions(summary.source, file.group);
        if actions.can_stage {
            let stage_path = path.to_string();
            let stage_entity = view_entity.clone();
            let hover_bg = tinted(p.diff_add_ink, 0.16);
            right = right.child(
                div()
                    .id(SharedString::from(format!("diff-file-stage-{ix}")))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(tinted(p.diff_add_ink, 0.35))
                    .bg(p.bg_raised)
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.diff_add_ink)
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let target = stage_path.clone();
                        stage_entity.update(cx, |this, cx| {
                            this.handle_git_stage_file(target, cx);
                        });
                    })
                    .child(icon(IconName::Plus, p.diff_add_ink, px(10.5)))
                    .child("Stage"),
            );
        }
        if actions.can_unstage {
            let unstage_path = path.to_string();
            let unstage_entity = view_entity.clone();
            let hover_bg = p.bg_hover;
            right = right.child(
                div()
                    .id(SharedString::from(format!("diff-file-unstage-{ix}")))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let target = unstage_path.clone();
                        unstage_entity.update(cx, |this, cx| {
                            this.handle_git_unstage_file(target, cx);
                        });
                    })
                    .child(icon(IconName::RotateCcw, p.text_muted, px(10.5)))
                    .child("Unstage"),
            );
        }
        if actions.can_discard {
            let discard_path = path.to_string();
            let is_untracked = actions.is_untracked_delete;
            let discard_entity = view_entity.clone();
            let hover_bg = tinted(p.status_negative, 0.2);
            right = right.child(
                div()
                    .id(SharedString::from(format!("diff-file-discard-{ix}")))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.status_negative_ink)
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let target = discard_path.clone();
                        discard_entity.update(cx, |this, cx| {
                            this.handle_request_discard_file(target, is_untracked, cx);
                        });
                    })
                    .child(icon(
                        if is_untracked {
                            IconName::Trash
                        } else {
                            IconName::RotateCcw
                        },
                        p.status_negative_ink,
                        px(10.5),
                    ))
                    .child(if is_untracked { "Delete" } else { "Discard" }),
            );
        }
        if file.status != DiffFileStatus::Deleted
            && !file.is_binary
            && let Some(sess) = self.state.active_session()
            && !sess.workspace_path.trim().is_empty()
        {
            let sid = sess.id.clone();
            let rel_c = path.to_string();
            let is_md = crate::markdown_panel_state::is_markdown_path(path);
            let view_ent = view_entity.clone();
            let hover_bg = p.bg_hover;
            right = right.child(
                div()
                    .id(SharedString::from(format!("diff-file-view-md-{ix}")))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .text_color(p.text_secondary)
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let s = sid.clone();
                        let r = rel_c.clone();
                        view_ent.update(cx, |this, cx| {
                            this.handle_open_session_file(s, r, None, None, cx);
                        });
                    })
                    .child(icon(
                        if is_md {
                            IconName::Book
                        } else {
                            IconName::Code
                        },
                        p.accent_primary,
                        px(11.0),
                    ))
                    .child("Open & review"),
            );
        }
        let actions = file_group_actions(summary.source, file.group);
        if actions.can_stage {
            let stage_path = path.to_string();
            let stage_entity = view_entity.clone();
            let hover_bg = tinted(p.diff_add_ink, 0.16);
            right = right.child(
                div()
                    .id(SharedString::from(format!("diff-file-stage-{ix}")))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(tinted(p.diff_add_ink, 0.35))
                    .bg(p.bg_raised)
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.diff_add_ink)
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let target = stage_path.clone();
                        stage_entity.update(cx, |this, cx| {
                            this.handle_git_stage_file(target, cx);
                        });
                    })
                    .child(icon(IconName::Plus, p.diff_add_ink, px(10.5)))
                    .child("Stage"),
            );
        }
        if actions.can_unstage {
            let unstage_path = path.to_string();
            let unstage_entity = view_entity.clone();
            let hover_bg = p.bg_hover;
            right = right.child(
                div()
                    .id(SharedString::from(format!("diff-file-unstage-{ix}")))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let target = unstage_path.clone();
                        unstage_entity.update(cx, |this, cx| {
                            this.handle_git_unstage_file(target, cx);
                        });
                    })
                    .child(icon(IconName::RotateCcw, p.text_muted, px(10.5)))
                    .child("Unstage"),
            );
        }
        if actions.can_discard {
            let discard_path = path.to_string();
            let is_untracked = actions.is_untracked_delete;
            let discard_entity = view_entity.clone();
            let hover_bg = tinted(p.status_negative, 0.2);
            right = right.child(
                div()
                    .id(SharedString::from(format!("diff-file-discard-{ix}")))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.status_negative_ink)
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let target = discard_path.clone();
                        discard_entity.update(cx, |this, cx| {
                            this.handle_request_discard_file(target, is_untracked, cx);
                        });
                    })
                    .child(icon(
                        if is_untracked {
                            IconName::Trash
                        } else {
                            IconName::RotateCcw
                        },
                        p.status_negative_ink,
                        px(10.5),
                    ))
                    .child(if is_untracked { "Delete" } else { "Discard" }),
            );
        }
        if file.status != DiffFileStatus::Deleted
            && !self.state.editors.editors.is_empty()
            && let Some(ws) = self
                .state
                .active_session()
                .map(|s| s.workspace_path.clone())
                .filter(|p| !p.trim().is_empty())
        {
            let open_rel = path.to_string();
            let open_entity = view_entity.clone();
            let hover_bg = p.bg_hover;
            right = right.child(
                div()
                    .id(SharedString::from(format!("diff-file-open-{ix}")))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .text_color(p.text_secondary)
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let ws_c = ws.clone();
                        let rel_c = open_rel.clone();
                        open_entity.update(cx, |this, cx| {
                            this.handle_open_file_in_editor(ws_c, rel_c, None, None, cx);
                        });
                    })
                    .child(icon(IconName::ExternalLink, p.text_muted, px(11.0)))
                    .child("Open"),
            );
        }
        right = right.child(icon(
            if expanded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            },
            p.text_muted,
            px(14.0),
        ));

        let toggle_path = path.to_string();
        let hover_bg = p.bg_hover;
        let header_card = div()
            .id(SharedString::from(format!("diff-file-hdr-{ix}-{path}")))
            .w_full()
            .min_w(px(0.0))
            .px(px(10.0))
            .py(px(8.0))
            .border_1()
            .border_color(if expanded {
                p.border_strong
            } else {
                p.border_hairline
            })
            .bg(p.bg_raised)
            .hover(move |style| style.bg(hover_bg))
            .cursor_pointer()
            .when(expanded, |el| el.rounded_t(px(7.0)))
            .when(!expanded, |el| el.rounded(px(7.0)))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .on_click(move |_event, _window, cx| {
                let target = toggle_path.clone();
                view_entity.update(cx, |this, cx| {
                    this.handle_toggle_diff_file(target, cx);
                });
            })
            .child(left)
            .child(right);

        div().w_full().pt(px(8.0)).child(header_card)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_diff_file_status(
        &self,
        ix: usize,
        path: &str,
        message: &str,
        is_error: bool,
        is_last: bool,
        p: &ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Div {
        let mut row = div()
            .w_full()
            .min_w(px(0.0))
            .px(px(14.0))
            .py(px(8.0))
            .border_x_1()
            .border_color(p.border_hairline)
            .bg(if is_error {
                p.status_negative_surface
            } else {
                p.bg_card
            })
            .when(is_last, |el| el.border_b_1().rounded_b(px(7.0)))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(12.0))
                    .text_color(if is_error {
                        p.status_negative_ink
                    } else {
                        p.text_muted
                    })
                    .child(message.to_string()),
            );

        if is_error {
            let retry_path = path.to_string();
            let hover_bg = tinted(p.status_negative, 0.25);
            row = row.child(
                div()
                    .id(SharedString::from(format!("diff-file-retry-{ix}-{path}")))
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .hover(move |style| style.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.status_negative_ink)
                    .on_click(move |_event, _window, cx| {
                        let target = retry_path.clone();
                        view_entity.update(cx, |this, cx| {
                            this.handle_retry_diff_file(target, cx);
                        });
                    })
                    .child(icon(IconName::RefreshCw, p.status_negative_ink, px(11.0)))
                    .child("Retry"),
            );
        }

        row
    }

    #[allow(clippy::too_many_arguments)]
    fn render_diff_hunk_header(
        &self,
        ix: usize,
        path: &str,
        hunk_idx: usize,
        header: &str,
        is_last: bool,
        p: &ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Div {
        let actions = self
            .state
            .active_diff_state()
            .and_then(|diff| {
                let summary = diff.summary.as_ref()?;
                let file = summary.files.iter().find(|f| f.path == path)?;
                Some(hunk_group_actions(summary.source, file.group))
            })
            .unwrap_or(DiffGroupActions {
                can_stage: false,
                can_unstage: false,
                can_discard: false,
                is_untracked_delete: false,
            });

        let mut right = div().flex().items_center().gap(px(5.0)).flex_shrink_0();
        if actions.can_stage {
            let stage_path = path.to_string();
            let stage_entity = view_entity.clone();
            let hover_bg = tinted(p.diff_add_ink, 0.16);
            right = right.child(
                div()
                    .id(SharedString::from(format!("diff-hunk-stage-{ix}")))
                    .px(px(6.0))
                    .py(px(1.5))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(tinted(p.diff_add_ink, 0.35))
                    .bg(p.bg_raised)
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.diff_add_ink)
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let target = stage_path.clone();
                        stage_entity.update(cx, |this, cx| {
                            this.handle_git_stage_hunk(target, hunk_idx, cx);
                        });
                    })
                    .child("Stage"),
            );
        }
        if actions.can_unstage {
            let unstage_path = path.to_string();
            let unstage_entity = view_entity.clone();
            let hover_bg = p.bg_hover;
            right = right.child(
                div()
                    .id(SharedString::from(format!("diff-hunk-unstage-{ix}")))
                    .px(px(6.0))
                    .py(px(1.5))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let target = unstage_path.clone();
                        unstage_entity.update(cx, |this, cx| {
                            this.handle_git_unstage_hunk(target, hunk_idx, cx);
                        });
                    })
                    .child("Unstage"),
            );
        }
        if actions.can_discard {
            let discard_path = path.to_string();
            let discard_header = header.to_string();
            let discard_entity = view_entity;
            let hover_bg = tinted(p.status_negative, 0.2);
            right = right.child(
                div()
                    .id(SharedString::from(format!("diff-hunk-discard-{ix}")))
                    .px(px(6.0))
                    .py(px(1.5))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.status_negative_ink)
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let target = discard_path.clone();
                        let hdr = discard_header.clone();
                        discard_entity.update(cx, |this, cx| {
                            this.handle_request_discard_hunk(target, hunk_idx, hdr, cx);
                        });
                    })
                    .child("Discard"),
            );
        }

        div()
            .w_full()
            .min_w(px(0.0))
            .px(px(10.0))
            .py(px(4.0))
            .border_x_1()
            .border_color(p.border_hairline)
            .bg(p.diff_hunk_bg)
            .when(is_last, |el| el.border_b_1().rounded_b(px(7.0)))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_x_hidden()
                    .font_family("Menlo")
                    .text_size(px(11.5))
                    .text_color(p.diff_hunk_ink)
                    .child(header.to_string()),
            )
            .child(right)
    }

    fn render_diff_line(
        &self,
        path: &str,
        hunk_idx: usize,
        line_idx: usize,
        is_last: bool,
        p: &ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Div {
        let Some(line) = self
            .state
            .active_diff_state()
            .and_then(|diff| diff.file_patches.get(path))
            .and_then(|patch| patch.hunks.get(hunk_idx))
            .and_then(|hunk| hunk.lines.get(line_idx))
        else {
            return div();
        };
        let is_deleted = self
            .state
            .active_diff_state()
            .and_then(|diff| diff.summary.as_ref())
            .and_then(|sum| sum.files.iter().find(|f| f.path == path))
            .is_some_and(|f| f.status == DiffFileStatus::Deleted);
        let can_jump_line = !is_deleted
            && line.new_line > 0
            && ProjectManagerState::resolve_default_editor(&self.state.editors)
                .is_some_and(|e| e.supports_line_jump);
        let jump_ws = self
            .state
            .active_session()
            .map(|s| s.workspace_path.clone())
            .filter(|p| !p.trim().is_empty());

        let (row_bg, gutter_bg, sign, sign_color, content_color) = match line.line_type {
            DiffLineType::Add => (
                p.diff_add_bg,
                p.diff_add_gutter_bg,
                "+",
                p.diff_add_ink,
                p.diff_add_ink,
            ),
            DiffLineType::Del => (
                p.diff_del_bg,
                p.diff_del_gutter_bg,
                "-",
                p.diff_del_ink,
                p.diff_del_ink,
            ),
            DiffLineType::Context => (p.bg_card, p.bg_card, " ", p.text_muted, p.text_secondary),
        };

        let old_num = if line.old_line > 0 {
            line.old_line.to_string()
        } else {
            String::new()
        };
        let new_num = if line.new_line > 0 {
            line.new_line.to_string()
        } else {
            String::new()
        };
        let content_text = if line.content.is_empty() {
            " ".to_string()
        } else {
            line.content.clone()
        };

        div()
            .w_full()
            .min_w(px(0.0))
            .min_h(px(19.0))
            .border_x_1()
            .border_color(p.border_hairline)
            .bg(row_bg)
            .when(is_last, |el| el.border_b_1().rounded_b(px(7.0)))
            .flex()
            .items_start()
            .font_family("Menlo")
            .text_size(px(11.5))
            .child(
                div()
                    .w(px(40.0))
                    .flex_shrink_0()
                    .pr(px(6.0))
                    .py(px(1.0))
                    .bg(gutter_bg)
                    .flex()
                    .justify_end()
                    .text_color(p.text_muted)
                    .child(old_num),
            )
            .child(if let Some(ws) = jump_ws.filter(|_| can_jump_line) {
                let rel = path.to_string();
                let line_no = line.new_line;
                div()
                    .id(SharedString::from(format!(
                        "diff-ln-{hunk_idx}-{line_idx}-{line_no}"
                    )))
                    .w(px(40.0))
                    .flex_shrink_0()
                    .pr(px(6.0))
                    .py(px(1.0))
                    .bg(gutter_bg)
                    .flex()
                    .justify_end()
                    .cursor_pointer()
                    .text_color(p.link_ink)
                    .hover(|s| s.underline())
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let ws_c = ws.clone();
                        let rel_c = rel.clone();
                        view_entity.update(cx, |this, cx| {
                            this.handle_open_file_in_editor(
                                ws_c,
                                rel_c,
                                usize::try_from(line_no).ok(),
                                None,
                                cx,
                            );
                        });
                    })
                    .child(new_num)
                    .into_any_element()
            } else {
                div()
                    .w(px(40.0))
                    .flex_shrink_0()
                    .pr(px(6.0))
                    .py(px(1.0))
                    .bg(gutter_bg)
                    .flex()
                    .justify_end()
                    .text_color(p.text_muted)
                    .child(new_num)
                    .into_any_element()
            })
            .child(
                div()
                    .w(px(18.0))
                    .flex_shrink_0()
                    .py(px(1.0))
                    .flex()
                    .justify_center()
                    .text_color(sign_color)
                    .child(sign),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .py(px(1.0))
                    .pr(px(8.0))
                    .overflow_x_hidden()
                    .text_color(content_color)
                    .child(content_text),
            )
    }

    /// Renders the mandatory confirmation modal before discarding tracked changes or deleting untracked files.
    pub(crate) fn render_git_discard_confirm_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let dialog = self
            .state
            .active_diff_state()
            .and_then(|diff| diff.workbench.discard_dialog.as_ref());

        let (title, description, confirm_label, hunk_header, submitting, error) = match dialog {
            Some(d) => (
                d.title(),
                d.description(),
                d.confirm_label(),
                match &d.target {
                    DiscardTarget::Hunk { header, .. } => Some(header.clone()),
                    _ => None,
                },
                d.submitting,
                d.error.clone(),
            ),
            None => (
                "Discard changes?".to_string(),
                "This action cannot be undone.",
                "Discard",
                None,
                false,
                None,
            ),
        };

        let header = div()
            .px(px(14.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(icon(
                        IconName::AlertTriangle,
                        p.status_negative_ink,
                        px(15.0),
                    ))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Confirm Discard"),
                    ),
            )
            .child(
                div()
                    .id("git-discard-close-btn")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .hover(|style| style.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(p.text_muted)
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.handle_cancel_git_discard(window, cx);
                    }))
                    .child("✕"),
            );

        let mut body = div()
            .p(px(14.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_primary)
                    .child(title),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(p.text_secondary)
                    .child(description),
            );

        if let Some(hunk_hdr) = hunk_header {
            body = body.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.diff_hunk_bg)
                    .font_family("Menlo")
                    .text_size(px(11.0))
                    .text_color(p.diff_hunk_ink)
                    .child(hunk_hdr),
            );
        }

        if let Some(err) = error {
            body = body.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .text_xs()
                    .text_color(p.status_negative_ink)
                    .child(err),
            );
        }

        let confirm_hover = tinted(p.status_negative, 0.25);
        let footer = div()
            .px(px(14.0))
            .py(px(10.0))
            .border_t_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .child(
                div()
                    .id("git-discard-cancel-btn")
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(|s| s.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_primary)
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.handle_cancel_git_discard(window, cx);
                    }))
                    .child("Cancel"),
            )
            .child(
                div()
                    .id("git-discard-confirm-btn")
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .when(!submitting, |el| {
                        el.hover(move |s| s.bg(confirm_hover)).cursor_pointer()
                    })
                    .when(submitting, |el| el.opacity(0.6))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.status_negative_ink)
                    .when(!submitting, |el| {
                        el.on_click(cx.listener(|this, _event, _window, cx| {
                            this.handle_confirm_git_discard(cx);
                        }))
                    })
                    .child(if submitting {
                        "Discarding..."
                    } else {
                        confirm_label
                    }),
            );

        div()
            .id("git-discard-confirm-modal")
            .w(px(440.0))
            .max_w(px(480.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .on_click(|_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(header)
            .child(body)
            .child(footer)
    }

    fn render_diff_file_truncated(&self, is_last: bool, p: &ThemeTokens) -> Div {
        div()
            .w_full()
            .min_w(px(0.0))
            .px(px(12.0))
            .py(px(6.0))
            .border_x_1()
            .border_color(p.border_hairline)
            .bg(p.accent_amber_surface)
            .when(is_last, |el| el.border_b_1().rounded_b(px(7.0)))
            .text_size(px(11.5))
            .text_color(p.accent_amber_ink)
            .child("Diff content truncated because this file is large.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{ColorSchemeId, ThemeMode, palette};

    #[test]
    fn diff_status_badge_tokens_cover_all_statuses_with_theme_colors() {
        let dark = palette(ColorSchemeId::Default, ThemeMode::Dark);
        let light = palette(ColorSchemeId::Default, ThemeMode::Light);

        assert_eq!(
            diff_status_badge_tokens(&DiffFileStatus::Modified, dark),
            ("M", dark.accent_amber_ink)
        );
        assert_eq!(
            diff_status_badge_tokens(&DiffFileStatus::Added, dark),
            ("A", dark.diff_add_ink)
        );
        assert_eq!(
            diff_status_badge_tokens(&DiffFileStatus::Deleted, dark),
            ("D", dark.diff_del_ink)
        );
        assert_eq!(
            diff_status_badge_tokens(&DiffFileStatus::Renamed, light),
            ("R", light.diff_renamed_ink)
        );
        assert_eq!(
            diff_status_badge_tokens(&DiffFileStatus::Untracked, light),
            ("?", light.text_muted)
        );
    }

    #[test]
    fn english_diff_empty_msg_translates_legacy_strings() {
        assert_eq!(
            english_diff_empty_msg("Thư mục dự án này không phải Git repository.").as_ref(),
            "This project directory is not a Git repository, so diffs cannot be viewed."
        );
        assert_eq!(
            english_diff_empty_msg("Chưa có tệp thay đổi nào trong phiên này.").as_ref(),
            "No changed files in this task yet."
        );
        assert_eq!(
            english_diff_empty_msg("Custom message").as_ref(),
            "Custom message"
        );
    }

    #[test]
    fn format_ahead_behind_badge_omits_when_synced_and_formats_counts() {
        assert_eq!(format_ahead_behind_badge(0, 0), None);
        assert_eq!(format_ahead_behind_badge(2, 0).as_deref(), Some("↑2 ↓0"));
        assert_eq!(format_ahead_behind_badge(0, 3).as_deref(), Some("↑0 ↓3"));
        assert_eq!(format_ahead_behind_badge(4, 1).as_deref(), Some("↑4 ↓1"));
    }

    #[test]
    fn file_and_hunk_group_actions_respect_source_and_group() {
        assert_eq!(
            file_group_actions(DiffSource::WorkingTree, DiffFileGroup::Staged),
            DiffGroupActions {
                can_stage: false,
                can_unstage: true,
                can_discard: false,
                is_untracked_delete: false,
            }
        );
        assert_eq!(
            file_group_actions(DiffSource::WorkingTree, DiffFileGroup::Unstaged),
            DiffGroupActions {
                can_stage: true,
                can_unstage: false,
                can_discard: true,
                is_untracked_delete: false,
            }
        );
        assert_eq!(
            file_group_actions(DiffSource::WorkingTree, DiffFileGroup::Untracked),
            DiffGroupActions {
                can_stage: true,
                can_unstage: false,
                can_discard: true,
                is_untracked_delete: true,
            }
        );
        // Untracked files do not expose hunk-level actions.
        assert_eq!(
            hunk_group_actions(DiffSource::WorkingTree, DiffFileGroup::Untracked),
            DiffGroupActions {
                can_stage: false,
                can_unstage: false,
                can_discard: false,
                is_untracked_delete: false,
            }
        );
        // Committed diffs are read-only.
        assert_eq!(
            file_group_actions(DiffSource::Committed, DiffFileGroup::Unstaged),
            DiffGroupActions {
                can_stage: false,
                can_unstage: false,
                can_discard: false,
                is_untracked_delete: false,
            }
        );
    }
}
