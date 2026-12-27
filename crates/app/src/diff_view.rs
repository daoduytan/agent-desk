//! Themed Git Diff Viewer for Column 3 (Part 3).
//!
//! Uses `ThemeTokens` (`diff_add_*`, `diff_del_*`, `diff_hunk_*`,
//! `diff_renamed_ink`) exclusively, with Lucide SVG icons and English copy
//! aligned to `../agent-manager/web/src/components/chat/DiffPanel.tsx`.

use agent_desk_core::gitdiff::{DiffFileStatus, DiffLineType, DiffSource};
use gpui::{
    AnyElement, Context, Div, Entity, FontWeight, Rgba, SharedString, Styled, div, list,
    prelude::*, px,
};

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

        let view_entity = cx.entity().clone();
        div()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .px(px(16.0))
            .py(px(12.0))
            .flex()
            .flex_col()
            .child(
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
                        } => div()
                            .px(px(8.0))
                            .py(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_muted)
                            .child(if *collapsed { "▸" } else { "▾" })
                            .child(crate::git_workbench_state::diff_group_label(*group))
                            .child(format!("({count})"))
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
                        DiffRow::HunkHeader { path, header } => {
                            let is_last = view.is_last_row_for_diff_file(ix, path);
                            view.render_diff_hunk_header(header, is_last, p)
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

    fn render_diff_hunk_header(&self, header: &str, is_last: bool, p: &ThemeTokens) -> Div {
        div()
            .w_full()
            .min_w(px(0.0))
            .overflow_x_hidden()
            .px(px(10.0))
            .py(px(4.0))
            .border_x_1()
            .border_color(p.border_hairline)
            .bg(p.diff_hunk_bg)
            .when(is_last, |el| el.border_b_1().rounded_b(px(7.0)))
            .font_family("Menlo")
            .text_size(px(11.5))
            .text_color(p.diff_hunk_ink)
            .child(header.to_string())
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
}
