//! GPUI renderer and event handlers for the right-split Desktop Session Files
//! panel (`MarkdownPanel`, `CodeReadView`, File Browser, Conflict Banner,
//! Inline Review Comments, and Review Tray).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use agent_desk_core::gitdiff::{
    FileLineChanges, LineChangeKind, compute_workspace_file_line_changes,
};
use gpui::{
    AnyElement, ClipboardItem, Context, Div, FontWeight, Rgba, SharedString, Styled, StyledText,
    Window, div, prelude::*, px,
};

use crate::icons::{IconName, icon};
use crate::markdown::{MarkdownFileLinkCtx, render_markdown_with_file_links};
use crate::markdown_panel_state::{
    InlineCommentDraft, MarkdownPanelMode, MarkdownReviewBlock, ReviewComment,
    SaveSessionFileRequest, SessionFileError, SessionFileFilter, SessionFileKind, SessionFileScope,
    extract_code_lines_quote, format_language_label, format_notify_edits_prompt,
    load_session_file_for_panel, load_session_files_for_panel, save_session_file_for_panel,
    split_markdown_blocks_with_lines,
};
use crate::state::ChatViewMode;
use crate::syntax::{HighlightedLine, SyntaxHighlighter, SyntaxThemeTokens};
use crate::theme::{ThemeMode, ThemeTokens};
use crate::ui_kit::icon_button;
use crate::view::AgentDeskView;

const CODE_VIEW_WINDOW_LINES: usize = 600;

fn tinted(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn format_line_badge(start: usize, end: usize) -> String {
    if end > start {
        format!("L{start}–L{end}")
    } else {
        format!("L{start}")
    }
}

/// Computes Git working-tree line changes for workspace-scoped files only.
/// Returns `None` for `@artifact` files, blank workspace paths, non-Git
/// folders, clean files, or Git errors so the file panel never fails to open.
fn load_workspace_git_line_changes(
    workspace_path: &str,
    scope: SessionFileScope,
    rel_path: &str,
) -> Option<FileLineChanges> {
    if scope != SessionFileScope::Workspace || workspace_path.trim().is_empty() {
        return None;
    }
    compute_workspace_file_line_changes(Path::new(workspace_path), None, rel_path)
        .ok()
        .flatten()
}

/// Computes the visible `[win_start, win_end)` line slice around `active_line`
/// capped at `CODE_VIEW_WINDOW_LINES`.
fn code_view_window_bounds(total_lines: usize, active_line: Option<usize>) -> (usize, usize) {
    if total_lines <= CODE_VIEW_WINDOW_LINES {
        return (0, total_lines);
    }
    let center = active_line.unwrap_or(1).saturating_sub(1);
    let half = CODE_VIEW_WINDOW_LINES / 2;
    let start = center.saturating_sub(half);
    let end = start
        .saturating_add(CODE_VIEW_WINDOW_LINES)
        .min(total_lines);
    let start = end.saturating_sub(CODE_VIEW_WINDOW_LINES);
    (start, end)
}

/// Highlights `lines[win_start..win_end]` while preserving multi-line syntax
/// state from line 1 using the active theme mode and palette.
fn highlight_code_view_window(
    lines: &[&str],
    win_start: usize,
    win_end: usize,
    language: &str,
    mode: ThemeMode,
    p: &ThemeTokens,
) -> Vec<HighlightedLine> {
    let highlighter = SyntaxHighlighter::new();
    let tokens = SyntaxThemeTokens::from_palette(mode, p);
    highlighter.highlight_window(lines, win_start, win_end, Some(language), &tokens)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CodeLineGutterStyle {
    bar_color: Option<Rgba>,
    del_tick_top: bool,
    del_tick_bottom: bool,
    row_bg: Rgba,
    line_num_color: Rgba,
}

/// Resolves gutter bar, deletion tick, subtle row tint, and line-number color
/// for a 1-based code line, composing cleanly with line-selection highlighting.
fn git_change_style_for_line(
    kind: Option<LineChangeKind>,
    has_deleted_marker: bool,
    is_selected: bool,
    p: &ThemeTokens,
) -> CodeLineGutterStyle {
    let bar_color = match kind {
        Some(LineChangeKind::Added) => Some(p.diff_add_ink),
        Some(LineChangeKind::Modified) => Some(p.accent_amber_ink),
        _ => None,
    };
    let del_tick_bottom = kind == Some(LineChangeKind::DeletedBelow);
    let del_tick_top =
        kind == Some(LineChangeKind::DeletedAbove) || (has_deleted_marker && !del_tick_bottom);

    let row_bg = if is_selected {
        tinted(p.accent_primary, 0.18)
    } else {
        match kind {
            Some(LineChangeKind::Added) => tinted(p.diff_add_ink, 0.08),
            Some(LineChangeKind::Modified) => tinted(p.accent_amber_ink, 0.08),
            _ => p.bg_deep,
        }
    };

    let line_num_color = if is_selected {
        p.accent_primary
    } else {
        match kind {
            Some(LineChangeKind::Added) => p.diff_add_ink,
            Some(LineChangeKind::Modified) => p.accent_amber_ink,
            _ => p.text_muted,
        }
    };

    CodeLineGutterStyle {
        bar_color,
        del_tick_top,
        del_tick_bottom,
        row_bg,
        line_num_color,
    }
}

impl AgentDeskView {
    fn session_for_files_panel(
        &self,
        session_id: &str,
    ) -> Option<agent_desk_core::models::Session> {
        self.state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .cloned()
            .or_else(|| self.state.active_session().cloned())
    }

    pub(crate) fn refresh_session_files_list(&mut self, session_id: &str) {
        let Some(session) = self.session_for_files_panel(session_id) else {
            return;
        };
        let msgs = self
            .state
            .messages_by_session
            .get(&session.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if let Ok(list) = load_session_files_for_panel(&self.paths, &session, msgs, None) {
            self.markdown_panel.set_files(&session.id, list.files);
        }
    }

    /// Opens a workspace or `@artifact` Markdown/Code file in the right-split panel,
    /// optionally jumping to and highlighting `#L<line>` or `#L<line>-L<end_line>`.
    pub(crate) fn handle_open_session_file(
        &mut self,
        session_id: String,
        raw_path: String,
        line: Option<usize>,
        end_line: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.right_pane_files_visible = true;
        self.right_pane_tab = crate::shell_layout::RightPaneTab::Files;
        if self.state.chat_view_mode == ChatViewMode::Diff {
            self.state.set_chat_view_mode(ChatViewMode::Chat);
            self.sync_chat_list_reset();
        }
        let Some(session) = self.session_for_files_panel(&session_id) else {
            self.markdown_panel.open_error(
                session_id,
                String::new(),
                raw_path,
                "Session is no longer available.".to_string(),
            );
            cx.notify();
            return;
        };
        let ws = session.workspace_path.clone();
        let effective_sid = session.id.clone();

        match load_session_file_for_panel(&self.paths, &session, &raw_path, None) {
            Ok(doc) => {
                let text = doc.content.clone();
                let is_editable = !doc.read_only && doc.kind == SessionFileKind::Markdown;
                let doc_scope = doc.scope;
                let doc_path = doc.path.clone();
                self.markdown_panel.open_doc(
                    effective_sid.clone(),
                    ws.clone(),
                    doc,
                    line,
                    end_line,
                );
                if let Some(changes) = load_workspace_git_line_changes(&ws, doc_scope, &doc_path) {
                    self.markdown_panel.set_git_line_changes(&doc_path, changes);
                }
                if is_editable {
                    self.markdown_panel_editor.update(cx, |editor, cx| {
                        editor.restore_text(text, cx);
                    });
                }
                self.refresh_session_files_list(&effective_sid);
            }
            Err(err) => {
                self.markdown_panel.open_error(
                    effective_sid.clone(),
                    ws,
                    raw_path,
                    err.to_string(),
                );
                self.refresh_session_files_list(&effective_sid);
            }
        }
        cx.notify();
    }

    /// Backwards-compatible alias for Markdown chip / diff entry points.
    pub(crate) fn handle_open_markdown_panel(
        &mut self,
        session_id: String,
        _workspace_path: String,
        rel_path: String,
        cx: &mut Context<Self>,
    ) {
        self.handle_open_session_file(session_id, rel_path, None, None, cx);
    }

    /// Toggles the Session Files right-split panel for the active session (header `Files` button).
    pub(crate) fn handle_toggle_files_panel(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.state.active_session().cloned() else {
            return;
        };
        if self.markdown_panel.is_open_for_session(&session.id) {
            if self.right_pane_files_visible
                && self.right_pane_tab == crate::shell_layout::RightPaneTab::Files
            {
                self.right_pane_files_visible = false;
                self.handle_close_markdown_panel(cx);
            } else {
                self.right_pane_files_visible = true;
                self.right_pane_tab = crate::shell_layout::RightPaneTab::Files;
                if self.state.chat_view_mode == ChatViewMode::Diff {
                    self.state.set_chat_view_mode(ChatViewMode::Chat);
                    self.sync_chat_list_reset();
                }
                cx.notify();
            }
            return;
        }
        self.right_pane_files_visible = true;
        self.right_pane_tab = crate::shell_layout::RightPaneTab::Files;
        if self.state.chat_view_mode == ChatViewMode::Diff {
            self.state.set_chat_view_mode(ChatViewMode::Chat);
            self.sync_chat_list_reset();
        }
        let msgs = self
            .state
            .messages_by_session
            .get(&session.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let files = load_session_files_for_panel(&self.paths, &session, msgs, None)
            .map(|r| r.files)
            .unwrap_or_default();
        let first_existing = files.iter().find(|f| f.exists).map(|f| f.path.clone());
        self.markdown_panel.open_files_browser(
            session.id.clone(),
            session.workspace_path.clone(),
            files,
        );
        if self.markdown_panel.doc.is_none()
            && let Some(first_path) = first_existing
        {
            self.handle_open_session_file(session.id, first_path, None, None, cx);
            return;
        }
        cx.notify();
    }

    pub(crate) fn handle_reload_markdown_panel(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.markdown_panel.session_id.clone() else {
            return;
        };
        let Some(rel_path) = self.markdown_panel.rel_path.clone() else {
            self.refresh_session_files_list(&session_id);
            cx.notify();
            return;
        };
        let line = self.markdown_panel.active_line;
        let end_line = self.markdown_panel.active_end_line;
        self.handle_open_session_file(session_id, rel_path, line, end_line, cx);
    }

    pub(crate) fn handle_set_markdown_panel_mode(
        &mut self,
        mode: MarkdownPanelMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.markdown_panel.mode == mode {
            return;
        }
        if mode == MarkdownPanelMode::Edit && self.markdown_panel.is_code_doc() {
            return;
        }
        if mode == MarkdownPanelMode::Edit
            && !self.markdown_panel.dirty
            && let Some(doc) = self.markdown_panel.doc.as_ref()
        {
            let text = doc.content.clone();
            self.markdown_panel_editor.update(cx, |editor, cx| {
                editor.restore_text(text, cx);
            });
        }
        self.markdown_panel.set_mode(mode);
        if mode == MarkdownPanelMode::Edit {
            let handle = self.markdown_panel_editor.read(cx).focus_handle().clone();
            window.focus(&handle);
        }
        cx.notify();
    }

    pub(crate) fn handle_save_markdown_panel(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(session_id) = self.markdown_panel.session_id.clone() else {
            return;
        };
        let Some(rel_path) = self.markdown_panel.rel_path.clone() else {
            return;
        };
        let Some(session) = self.session_for_files_panel(&session_id) else {
            return;
        };
        let expected_hash = self
            .markdown_panel
            .doc
            .as_ref()
            .map(|d| d.hash.clone())
            .unwrap_or_default();
        let content = self.markdown_panel_editor.read(cx).content().to_string();
        let req = SaveSessionFileRequest {
            path: rel_path,
            content: content.clone(),
            expected_hash,
            force,
        };
        match save_session_file_for_panel(&self.paths, &session, &req, None) {
            Ok(saved) => {
                self.markdown_panel.mark_saved(saved, content);
                self.refresh_session_files_list(&session_id);
            }
            Err(SessionFileError::Conflict { current }) => {
                self.markdown_panel.set_conflict(*current);
            }
            Err(err) => {
                self.markdown_panel.error = Some(err.to_string());
                self.markdown_panel.notice = None;
            }
        }
        cx.notify();
    }

    pub(crate) fn handle_resolve_markdown_conflict_reload(&mut self, cx: &mut Context<Self>) {
        if let Some(reloaded) = self.markdown_panel.resolve_conflict_reload() {
            self.markdown_panel_editor.update(cx, |editor, cx| {
                editor.restore_text(reloaded, cx);
            });
            cx.notify();
        }
    }

    pub(crate) fn handle_notify_agent_about_edits(&mut self, cx: &mut Context<Self>) {
        let Some(agent_path) = self.markdown_panel.last_saved_agent_path.clone() else {
            return;
        };
        let prompt = format_notify_edits_prompt(&agent_path);
        self.markdown_panel.last_saved_agent_path = None;
        self.markdown_panel.notice = Some("Notified agent".to_string());
        self.submit_prompt_with_optional_window(prompt, None, cx);
        cx.notify();
    }

    pub(crate) fn handle_begin_inline_comment(
        &mut self,
        draft: InlineCommentDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.markdown_panel.begin_comment(draft);
        self.markdown_comment_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        let handle = self.markdown_comment_input.read(cx).focus_handle().clone();
        window.focus(&handle);
        cx.notify();
    }

    pub(crate) fn handle_submit_inline_comment(&mut self, cx: &mut Context<Self>) {
        let body = self.markdown_comment_input.read(cx).content().to_string();
        if let Some(edit_id) = self.markdown_panel.editing_comment_id.clone() {
            if self.markdown_panel.update_comment(&edit_id, body) {
                self.markdown_comment_input.update(cx, |input, cx| {
                    input.restore_text(String::new(), cx);
                });
            }
        } else if self
            .markdown_panel
            .add_comment(body, now_epoch_ms())
            .is_some()
        {
            self.markdown_comment_input.update(cx, |input, cx| {
                input.restore_text(String::new(), cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn handle_start_edit_comment(
        &mut self,
        comment_id: String,
        existing_body: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.markdown_panel.comment_draft = None;
        self.markdown_panel.editing_comment_id = Some(comment_id);
        self.markdown_comment_input.update(cx, |input, cx| {
            input.restore_text(existing_body, cx);
        });
        let handle = self.markdown_comment_input.read(cx).focus_handle().clone();
        window.focus(&handle);
        cx.notify();
    }

    pub(crate) fn handle_cancel_inline_comment(&mut self, cx: &mut Context<Self>) {
        self.markdown_panel.comment_draft = None;
        self.markdown_panel.editing_comment_id = None;
        self.markdown_comment_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        cx.notify();
    }

    pub(crate) fn handle_delete_review_comment(
        &mut self,
        comment_id: String,
        cx: &mut Context<Self>,
    ) {
        self.markdown_panel.delete_comment(&comment_id);
        cx.notify();
    }

    pub(crate) fn handle_submit_review_tray(&mut self, cx: &mut Context<Self>) {
        let note = self
            .markdown_review_note_input
            .read(cx)
            .content()
            .to_string();
        let prompt = self.markdown_panel.build_review_prompt(Some(&note));
        if prompt.trim().is_empty() {
            return;
        }
        self.markdown_panel.clear_active_comments();
        self.markdown_review_note_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        self.markdown_panel.notice = Some("Review sent to chat".to_string());
        self.submit_prompt_with_optional_window(prompt, None, cx);
        cx.notify();
    }

    pub(crate) fn handle_close_markdown_panel(&mut self, cx: &mut Context<Self>) {
        if self.markdown_panel.is_open() {
            self.markdown_panel.close();
            cx.notify();
        }
    }

    pub(crate) fn render_markdown_panel(
        &self,
        p: &'static ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view_entity = cx.entity();
        let doc_opt = self.markdown_panel.doc.as_ref();
        let is_code = self.markdown_panel.is_code_doc();
        let is_edit = !is_code && self.markdown_panel.mode == MarkdownPanelMode::Edit;
        let is_dirty = self.markdown_panel.dirty;
        let has_doc = doc_opt.is_some();
        let is_artifact = doc_opt.is_some_and(|d| d.scope == SessionFileScope::Artifact);
        let display_title = doc_opt
            .map(|d| d.display_path.clone())
            .or_else(|| self.markdown_panel.rel_path.clone())
            .unwrap_or_else(|| "Workspace Files".to_string());
        let lang_badge = doc_opt.map(|d| {
            let label = format_language_label(Some(&d.language), Some(&d.path));
            if d.read_only {
                format!("{label} · Read-only")
            } else {
                label.to_string()
            }
        });
        let hover_bg = p.bg_hover;
        let files_count = self.markdown_panel.files.len();
        let show_file_list = self.markdown_panel.file_list_open || !has_doc;

        // Header toolbar
        let mut actions = div().flex().items_center().gap(px(4.0)).flex_shrink_0();

        // Session Files list toggle button
        actions = actions.child(
            div()
                .id("md-panel-files-drawer-btn")
                .px(px(7.0))
                .py(px(3.0))
                .rounded(px(5.0))
                .border_1()
                .border_color(if show_file_list {
                    p.accent_primary
                } else {
                    p.border_hairline
                })
                .bg(if show_file_list {
                    tinted(p.accent_primary, 0.14)
                } else {
                    p.bg_raised
                })
                .hover(move |s| s.bg(hover_bg))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if show_file_list {
                    p.text_primary
                } else {
                    p.text_secondary
                })
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.markdown_panel.file_list_open = !this.markdown_panel.file_list_open;
                    if let Some(sid) = this.markdown_panel.session_id.clone() {
                        this.refresh_session_files_list(&sid);
                    }
                    cx.notify();
                }))
                .child(icon(IconName::FolderOpen, p.text_muted, px(11.5)))
                .child(format!("Files ({files_count})")),
        );

        // Read / Edit toggle (Markdown only — hidden for read-only code docs)
        if has_doc && !is_code {
            actions = actions.child(
                div()
                    .flex()
                    .items_center()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .p(px(2.0))
                    .gap(px(2.0))
                    .child(
                        div()
                            .id("md-panel-mode-read")
                            .px(px(8.0))
                            .py(px(2.5))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .bg(if !is_edit { p.bg_raised } else { p.bg_card })
                            .text_size(px(11.0))
                            .font_weight(if !is_edit {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if !is_edit {
                                p.text_primary
                            } else {
                                p.text_muted
                            })
                            .on_click(cx.listener(|this, _e, window, cx| {
                                this.handle_set_markdown_panel_mode(
                                    MarkdownPanelMode::Read,
                                    window,
                                    cx,
                                );
                            }))
                            .child("Read"),
                    )
                    .child(
                        div()
                            .id("md-panel-mode-edit")
                            .px(px(8.0))
                            .py(px(2.5))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .bg(if is_edit { p.bg_raised } else { p.bg_card })
                            .text_size(px(11.0))
                            .font_weight(if is_edit {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if is_edit {
                                p.text_primary
                            } else {
                                p.text_muted
                            })
                            .on_click(cx.listener(|this, _e, window, cx| {
                                this.handle_set_markdown_panel_mode(
                                    MarkdownPanelMode::Edit,
                                    window,
                                    cx,
                                );
                            }))
                            .child("Edit"),
                    ),
            );
        }

        if is_edit && has_doc {
            let save_enabled = is_dirty;
            let save_bg = if save_enabled {
                p.accent_primary
            } else {
                p.bg_raised
            };
            let save_ink = if save_enabled {
                p.btn_primary_ink
            } else {
                p.text_muted
            };
            actions = actions.child(
                div()
                    .id("md-panel-save-btn")
                    .px(px(9.0))
                    .py(px(3.5))
                    .rounded(px(5.0))
                    .bg(save_bg)
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(save_ink)
                    .when(save_enabled, |el| {
                        el.cursor_pointer()
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.handle_save_markdown_panel(false, cx);
                            }))
                    })
                    .child("Save"),
            );
        }

        if self.markdown_panel.last_saved_agent_path.is_some() && !is_dirty {
            actions = actions.child(
                div()
                    .id("md-panel-notify-edits-btn")
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(p.accent_primary)
                    .bg(tinted(p.accent_primary, 0.14))
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.accent_primary)
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.handle_notify_agent_about_edits(cx);
                    }))
                    .child("Notify agent"),
            );
        }

        if let Some(doc) = doc_opt {
            let copy_text = if is_edit {
                self.markdown_panel_editor.read(cx).content().to_string()
            } else {
                doc.content.clone()
            };
            actions = actions.child(
                crate::ui_kit::with_tooltip(
                    icon_button(
                        "md-panel-copy-btn",
                        IconName::Copy,
                        px(24.0),
                        px(13.0),
                        false,
                        p,
                    ),
                    "Copy content",
                    p,
                )
                .on_click(cx.listener(move |this, _e, _w, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                    this.markdown_panel.notice = Some("Copied".to_string());
                    cx.notify();
                })),
            );
        }

        actions = actions.child(
            crate::ui_kit::with_tooltip(
                icon_button(
                    "md-panel-reload-btn",
                    IconName::RefreshCw,
                    px(24.0),
                    px(13.0),
                    false,
                    p,
                ),
                "Reload file",
                p,
            )
            .on_click(cx.listener(|this, _e, _w, cx| {
                this.handle_reload_markdown_panel(cx);
            })),
        );

        if !self.state.editors.editors.is_empty()
            && let Some(ws) = self.markdown_panel.workspace_path.clone()
            && !ws.trim().is_empty()
            && let Some(doc) = doc_opt
            && doc.scope == SessionFileScope::Workspace
        {
            let rel = doc.path.clone();
            let line_opt = self.markdown_panel.active_line;
            actions = actions.child(
                crate::ui_kit::with_tooltip(
                    icon_button(
                        "md-panel-open-editor-btn",
                        IconName::ExternalLink,
                        px(24.0),
                        px(13.0),
                        false,
                        p,
                    ),
                    "Open in editor",
                    p,
                )
                .on_click(cx.listener(move |this, _e, _w, cx| {
                    this.handle_open_file_in_editor(ws.clone(), rel.clone(), line_opt, None, cx);
                })),
            );
        }

        actions = actions.child(
            crate::ui_kit::with_tooltip(
                icon_button(
                    "md-panel-close-btn",
                    IconName::X,
                    px(24.0),
                    px(14.0),
                    false,
                    p,
                ),
                "Close panel",
                p,
            )
            .on_click(cx.listener(|this, _e, _w, cx| {
                this.handle_close_markdown_panel(cx);
            })),
        );

        let title_icon = if is_code {
            IconName::Code
        } else {
            IconName::Book
        };

        let mut header_left = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(icon(title_icon, p.accent_primary, px(14.0)).flex_shrink_0())
            .child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .font_family("Menlo")
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(display_title),
            );

        if is_artifact {
            header_left = header_left.child(
                div()
                    .px(px(5.0))
                    .py(px(1.5))
                    .rounded(px(4.0))
                    .bg(tinted(p.accent_primary, 0.14))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.accent_primary)
                    .flex_shrink_0()
                    .child("Artifact"),
            );
        }

        if let Some(badge) = lang_badge.filter(|_| is_code) {
            header_left = header_left.child(
                div()
                    .px(px(5.0))
                    .py(px(1.5))
                    .rounded(px(4.0))
                    .bg(p.bg_raised)
                    .border_1()
                    .border_color(p.border_hairline)
                    .text_size(px(10.0))
                    .text_color(p.text_muted)
                    .flex_shrink_0()
                    .child(badge),
            );
        }

        if let Some(changes) = self
            .markdown_panel
            .git_line_changes
            .as_ref()
            .filter(|c| c.additions > 0 || c.deletions > 0)
        {
            let mut diff_badge = div()
                .id("md-panel-git-diff-badge")
                .px(px(5.0))
                .py(px(1.5))
                .rounded(px(4.0))
                .bg(p.bg_raised)
                .border_1()
                .border_color(p.border_hairline)
                .flex()
                .items_center()
                .gap(px(4.0))
                .font_family("Menlo")
                .text_size(px(10.0))
                .font_weight(FontWeight::MEDIUM)
                .flex_shrink_0();
            if changes.additions > 0 {
                diff_badge = diff_badge.child(
                    div()
                        .text_color(p.diff_add_ink)
                        .child(format!("+{}", changes.additions)),
                );
            }
            if changes.deletions > 0 {
                diff_badge = diff_badge.child(
                    div()
                        .text_color(p.diff_del_ink)
                        .child(format!("-{}", changes.deletions)),
                );
            }
            header_left = header_left.child(diff_badge);
        }

        if is_dirty {
            header_left = header_left.child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(p.accent_amber_ink)
                    .flex_shrink_0()
                    .child("•"),
            );
        }

        let header = div()
            .w_full()
            .min_h(px(42.0))
            .px(px(12.0))
            .py(px(6.0))
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(header_left)
            .child(actions);

        let mut root = div()
            .id("markdown-split-panel")
            .flex_1()
            .w_full()
            .min_h(px(0.0))
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .bg(p.bg_session_detail)
            .child(header);

        // Recent file quick tabs
        if self.markdown_panel.recent_files.len() > 1 {
            let mut tabs = div()
                .w_full()
                .px(px(10.0))
                .py(px(5.0))
                .flex_shrink_0()
                .border_b_1()
                .border_color(p.border_hairline)
                .bg(p.bg_card)
                .flex()
                .flex_wrap()
                .gap(px(4.0));
            for (idx, recent) in self.markdown_panel.recent_files.iter().enumerate() {
                let active = self.markdown_panel.rel_path.as_deref() == Some(recent.as_str());
                let sid = self.markdown_panel.session_id.clone().unwrap_or_default();
                let target_rel = recent.clone();
                let short_name = recent.rsplit('/').next().unwrap_or(recent).to_string();
                tabs = tabs.child(
                    div()
                        .id(SharedString::from(format!("md-panel-recent-{idx}")))
                        .px(px(7.0))
                        .py(px(2.5))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(if active {
                            p.accent_primary
                        } else {
                            p.border_hairline
                        })
                        .bg(if active {
                            tinted(p.accent_primary, 0.14)
                        } else {
                            p.bg_raised
                        })
                        .hover(move |s| s.bg(hover_bg))
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .font_family("Menlo")
                        .text_color(if active {
                            p.text_primary
                        } else {
                            p.text_secondary
                        })
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.handle_open_session_file(
                                sid.clone(),
                                target_rel.clone(),
                                None,
                                None,
                                cx,
                            );
                        }))
                        .child(short_name),
                );
            }
            root = root.child(tabs);
        }

        // Conflict Banner (409 on Save)
        if self.markdown_panel.conflict.is_some() {
            root = root.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(p.accent_amber_ink)
                    .bg(tinted(p.accent_amber_ink, 0.12))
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
                            .text_size(px(11.5))
                            .text_color(p.accent_amber_ink)
                            .child(icon(IconName::AlertTriangle, p.accent_amber_ink, px(13.0)))
                            .child("File was modified on disk since you opened it."),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("md-conflict-reload-btn")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    .bg(p.bg_raised)
                                    .hover(move |s| s.bg(hover_bg))
                                    .cursor_pointer()
                                    .text_size(px(11.0))
                                    .text_color(p.text_primary)
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.handle_resolve_markdown_conflict_reload(cx);
                                    }))
                                    .child("Reload from disk"),
                            )
                            .child(
                                div()
                                    .id("md-conflict-overwrite-btn")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .bg(p.status_negative)
                                    .cursor_pointer()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.btn_primary_ink)
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.handle_save_markdown_panel(true, cx);
                                    }))
                                    .child("Overwrite anyway"),
                            ),
                    ),
            );
        }

        // Error or status notice banner
        if let Some(err) = self.markdown_panel.error.as_deref() {
            root = root.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(7.0))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .bg(tinted(p.status_negative, 0.12))
                    .text_size(px(11.5))
                    .text_color(p.status_negative_ink)
                    .child(err.to_string()),
            );
        } else if let Some(notice) = self.markdown_panel.notice.as_deref() {
            root = root.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(5.0))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .bg(tinted(p.status_positive, 0.10))
                    .text_size(px(11.0))
                    .text_color(p.status_positive_ink)
                    .child(notice.to_string()),
            );
        }

        // Main body: File browser drawer OR CodeReadView OR Markdown Edit/Read
        if show_file_list {
            root = root.child(self.render_session_files_browser(p, cx));
        } else if let Some(doc) = doc_opt {
            if is_code {
                root = root.child(self.render_code_read_view(doc, p, cx));
            } else if is_edit {
                root = root.child(
                    div()
                        .flex_1()
                        .min_h(px(0.0))
                        .p(px(12.0))
                        .flex()
                        .flex_col()
                        .child(self.markdown_panel_editor.clone()),
                );
            } else {
                root = root.child(self.render_markdown_read_review_view(doc, p, &view_entity, cx));
            }
        } else {
            root = root.child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .p(px(16.0))
                    .text_size(px(12.5))
                    .text_color(p.text_muted)
                    .child("Select a file from this session to view or review."),
            );
        }

        // Review Tray pinned at bottom when there are comments on the active file
        if has_doc
            && (!self.markdown_panel.comments_for_active().is_empty()
                || self.markdown_panel.tray_expanded)
        {
            root = root.child(self.render_review_tray(p, cx));
        }

        root.into_any_element()
    }

    fn render_session_files_browser(&self, p: &'static ThemeTokens, cx: &mut Context<Self>) -> Div {
        let hover_bg = p.bg_hover;
        let active_filter = self.markdown_panel.file_filter;
        let filtered = self.markdown_panel.filtered_files();
        let sid = self.markdown_panel.session_id.clone().unwrap_or_default();

        let mut filter_bar = div()
            .w_full()
            .px(px(12.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0));

        let mut pills = div().flex().items_center().gap(px(4.0));
        for filter in [
            SessionFileFilter::All,
            SessionFileFilter::Markdown,
            SessionFileFilter::Code,
        ] {
            let selected = active_filter == filter;
            pills = pills.child(
                div()
                    .id(SharedString::from(format!("md-filter-{:?}", filter)))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(if selected {
                        p.accent_primary
                    } else {
                        p.border_hairline
                    })
                    .bg(if selected {
                        tinted(p.accent_primary, 0.14)
                    } else {
                        p.bg_raised
                    })
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if selected {
                        p.text_primary
                    } else {
                        p.text_secondary
                    })
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.markdown_panel.file_filter = filter;
                        cx.notify();
                    }))
                    .child(filter.label()),
            );
        }
        filter_bar = filter_bar.child(pills);

        let mut list_col = div()
            .id("md-session-files-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(4.0));

        if filtered.is_empty() {
            list_col = list_col.child(
                div()
                    .p(px(14.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("No matching session files discovered yet. Click any file link in chat or 'Open & review' in Diff."),
            );
        } else {
            for (idx, file) in filtered.into_iter().enumerate() {
                let is_active = self.markdown_panel.rel_path.as_deref() == Some(file.path.as_str());
                let open_path = file.path.clone();
                let open_sid = sid.clone();
                let row_icon = if file.kind == SessionFileKind::Markdown {
                    IconName::Book
                } else {
                    IconName::Code
                };
                let lang = format_language_label(Some(&file.language), Some(&file.path));
                let mut row = div()
                    .id(SharedString::from(format!("md-file-row-{idx}")))
                    .w_full()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if is_active {
                        p.accent_primary
                    } else {
                        p.border_hairline
                    })
                    .bg(if is_active {
                        tinted(p.accent_primary, 0.12)
                    } else {
                        p.bg_card
                    })
                    .hover(move |s| s.bg(hover_bg))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .when(file.exists, |el| {
                        el.cursor_pointer()
                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                this.handle_open_session_file(
                                    open_sid.clone(),
                                    open_path.clone(),
                                    None,
                                    None,
                                    cx,
                                );
                            }))
                    })
                    .when(!file.exists, |el| el.opacity(0.55));

                let mut left = div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(icon(row_icon, p.accent_primary, px(12.5)).flex_shrink_0())
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .font_family("Menlo")
                            .text_size(px(11.5))
                            .text_color(p.text_primary)
                            .child(file.display_path.clone()),
                    );

                if file.scope == SessionFileScope::Artifact {
                    left = left.child(
                        div()
                            .px(px(4.5))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(tinted(p.accent_primary, 0.14))
                            .text_size(px(9.5))
                            .text_color(p.accent_primary)
                            .flex_shrink_0()
                            .child("Artifact"),
                    );
                }

                let mut right = div().flex().items_center().gap(px(5.0)).flex_shrink_0();
                if !file.exists {
                    right = right.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(p.status_negative_ink)
                            .child("Deleted"),
                    );
                } else {
                    right = right.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(p.text_muted)
                            .child(lang),
                    );
                }

                row = row.child(left).child(right);
                list_col = list_col.child(row);
            }
        }

        div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .child(filter_bar)
            .child(list_col)
    }

    fn render_code_read_view(
        &self,
        doc: &agent_desk_core::session_files::SessionFileContentResponse,
        p: &'static ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let normalized = doc.content.replace("\r\n", "\n").replace('\r', "\n");
        let lines: Vec<&str> = normalized.split('\n').collect();
        let total_lines = lines.len();
        let active_start = self.markdown_panel.active_line;
        let active_end = self.markdown_panel.active_end_line.or(active_start);
        let hover_bg = p.bg_hover;

        // Windowed slice around active_line for very large files so GPUI stays responsive.
        let (win_start, win_end) = code_view_window_bounds(total_lines, active_start);
        let highlighted_window = highlight_code_view_window(
            &lines,
            win_start,
            win_end,
            &doc.language,
            self.state.theme.mode,
            p,
        );
        let git_changes = self.markdown_panel.git_line_changes.as_ref();
        let deleted_marker_set: HashSet<usize> = git_changes
            .map(|c| c.deleted_markers.iter().copied().collect())
            .unwrap_or_default();

        let comments = self.markdown_panel.comments_for_active();
        let mut comments_by_end_line: HashMap<usize, Vec<&ReviewComment>> = HashMap::new();
        for c in comments {
            let anchor = c.end_line.max(c.start_line).min(total_lines.max(1));
            comments_by_end_line.entry(anchor).or_default().push(c);
        }

        let mut col = div()
            .id("code-read-view-scroll")
            .track_scroll(&self.markdown_panel_scroll)
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .bg(p.bg_deep)
            .py(px(8.0))
            .flex()
            .flex_col();

        // Compact selection action bar when a line or range is selected
        if let (Some(sel_s), Some(sel_e)) = (active_start, active_end) {
            let quote = extract_code_lines_quote(&doc.content, sel_s, sel_e);
            col = col.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(5.0))
                    .mb(px(4.0))
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .font_family("Menlo")
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child(format!(
                                "Selected {} (Shift+click another line for range)",
                                format_line_badge(sel_s, sel_e)
                            )),
                    )
                    .child(
                        div()
                            .id("code-add-comment-selection-btn")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(p.accent_primary)
                            .bg(tinted(p.accent_primary, 0.14))
                            .hover(move |s| s.bg(hover_bg))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.accent_primary)
                            .on_click(cx.listener(move |this, _e, window, cx| {
                                this.handle_begin_inline_comment(
                                    InlineCommentDraft {
                                        start_line: sel_s,
                                        end_line: sel_e,
                                        heading: None,
                                        quote: quote.clone(),
                                    },
                                    window,
                                    cx,
                                );
                            }))
                            .child(icon(IconName::MessageSquare, p.accent_primary, px(11.0)))
                            .child("Comment"),
                    ),
            );
        }

        if win_start > 0 {
            col = col.child(
                div()
                    .px(px(12.0))
                    .py(px(4.0))
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .child(format!("… {} lines above …", win_start)),
            );
        }

        for (offset, line_text) in lines[win_start..win_end].iter().enumerate() {
            let line_num = win_start.saturating_add(offset).saturating_add(1);
            let is_highlighted = active_start
                .zip(active_end)
                .is_some_and(|(s, e)| line_num >= s && line_num <= e);
            let change_kind = git_changes.and_then(|c| c.lines.get(&line_num).copied());
            let has_del_marker = deleted_marker_set.contains(&line_num);
            let gutter = git_change_style_for_line(change_kind, has_del_marker, is_highlighted, p);
            let highlighted_line = highlighted_window.get(offset);
            let (display_line, line_highlights) = if line_text.is_empty() {
                (" ".to_string(), Vec::new())
            } else if let Some(hl) = highlighted_line {
                (hl.text.clone(), hl.highlights.clone())
            } else {
                ((*line_text).to_string(), Vec::new())
            };
            let code_element = if line_highlights.is_empty() {
                StyledText::new(display_line)
            } else {
                StyledText::new(display_line).with_highlights(line_highlights)
            };

            let mut row = div()
                .id(SharedString::from(format!("code-line-{line_num}")))
                .relative()
                .w_full()
                .pl(px(10.0))
                .pr(px(10.0))
                .py(px(1.5))
                .bg(gutter.row_bg)
                .hover(move |s| s.bg(tinted(p.accent_primary, 0.10)))
                .cursor_pointer()
                .flex()
                .items_start()
                .gap(px(8.0))
                .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _w, cx| {
                    let shift = event.modifiers().shift;
                    this.markdown_panel.select_code_line(line_num, shift);
                    cx.notify();
                }));

            if let Some(bar_color) = gutter.bar_color {
                row = row.child(
                    div()
                        .absolute()
                        .top(px(0.0))
                        .bottom(px(0.0))
                        .left(px(0.0))
                        .w(px(3.0))
                        .bg(bar_color),
                );
            }
            if gutter.del_tick_top {
                row = row.child(
                    div()
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .w(px(10.0))
                        .h(px(2.0))
                        .bg(p.diff_del_ink),
                );
            }
            if gutter.del_tick_bottom {
                row = row.child(
                    div()
                        .absolute()
                        .bottom(px(0.0))
                        .left(px(0.0))
                        .w(px(10.0))
                        .h(px(2.0))
                        .bg(p.diff_del_ink),
                );
            }

            col = col.child(
                row.child(
                    div()
                        .w(px(40.0))
                        .flex_shrink_0()
                        .flex()
                        .justify_end()
                        .font_family("Menlo")
                        .text_size(px(11.0))
                        .text_color(gutter.line_num_color)
                        .child(line_num.to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .font_family("Menlo")
                        .text_size(px(12.0))
                        .line_height(px(18.0))
                        .text_color(p.text_primary)
                        .child(code_element),
                ),
            );

            // Inline comment composer anchored at end_line
            if let Some(draft) = self.markdown_panel.comment_draft.as_ref()
                && draft.end_line == line_num
            {
                col = col.child(self.render_inline_comment_composer(draft, p, cx));
            }

            // Existing review comments anchored at this line
            if let Some(line_comments) = comments_by_end_line.get(&line_num) {
                for comment in line_comments {
                    col = col.child(self.render_inline_comment_card(comment, p, cx));
                }
            }
        }

        if win_end < total_lines {
            col = col.child(
                div()
                    .px(px(12.0))
                    .py(px(4.0))
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .child(format!("… {} lines below …", total_lines - win_end)),
            );
        }

        col.into_any_element()
    }

    fn render_markdown_read_review_view(
        &self,
        doc: &agent_desk_core::session_files::SessionFileContentResponse,
        p: &'static ThemeTokens,
        view_entity: &gpui::Entity<Self>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let blocks = split_markdown_blocks_with_lines(&doc.content);
        let comments = self.markdown_panel.comments_for_active();
        let active_line = self.markdown_panel.active_line;
        let sid = self.markdown_panel.session_id.as_deref().unwrap_or("");
        let file_link_ctx = (!sid.is_empty()).then_some(MarkdownFileLinkCtx {
            view_entity,
            session_id: sid,
        });
        let hover_bg = p.bg_hover;

        let mut comments_by_block: HashMap<&str, Vec<&ReviewComment>> = HashMap::new();
        let mut unanchored: Vec<&ReviewComment> = Vec::new();
        for c in comments {
            if let Some(block) = blocks
                .iter()
                .find(|b| c.start_line >= b.start_line && c.start_line <= b.end_line)
            {
                comments_by_block
                    .entry(block.id.as_str())
                    .or_default()
                    .push(c);
            } else {
                unanchored.push(c);
            }
        }

        let mut scroll_col = div()
            .id("md-panel-read-scroll")
            .track_scroll(&self.markdown_panel_scroll)
            .flex_1()
            .w_full()
            .min_h(px(0.0))
            .min_w(px(0.0))
            .overflow_y_scroll()
            .px(px(16.0))
            .py(px(14.0))
            .flex()
            .flex_col()
            .gap(px(8.0));

        if blocks.is_empty() {
            scroll_col = scroll_col.child(
                div()
                    .text_size(px(12.5))
                    .text_color(p.text_muted)
                    .child("Empty Markdown document."),
            );
        } else {
            for (b_idx, block) in blocks.iter().enumerate() {
                let is_highlighted =
                    active_line.is_some_and(|l| l >= block.start_line && l <= block.end_line);
                let block_draft = InlineCommentDraft {
                    start_line: block.start_line,
                    end_line: block.end_line,
                    heading: block.heading.clone(),
                    quote: block.plain_excerpt.clone(),
                };
                let line_label = format_line_badge(block.start_line, block.end_line);

                let block_box = div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex_shrink_0()
                    .rounded(px(6.0))
                    .px(px(8.0))
                    .py(px(6.0))
                    .when(is_highlighted, |el| {
                        el.bg(tinted(p.accent_primary, 0.12))
                            .border_l_2()
                            .border_color(p.accent_primary)
                    })
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .flex()
                            .items_start()
                            .gap(px(8.0))
                            .child(div().flex_1().min_w(px(0.0)).flex().flex_col().child(
                                render_markdown_with_file_links(
                                    &block.raw_markdown,
                                    &format!("md-panel-blk-{b_idx}"),
                                    p,
                                    p.text_primary,
                                    file_link_ctx,
                                ),
                            ))
                            .child(
                                div()
                                    .id(SharedString::from(format!("md-blk-comment-btn-{b_idx}")))
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    .bg(p.bg_raised)
                                    .hover(move |s| s.bg(hover_bg))
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(3.0))
                                    .text_size(px(10.0))
                                    .text_color(p.text_muted)
                                    .on_click(cx.listener(move |this, _e, window, cx| {
                                        this.handle_begin_inline_comment(
                                            block_draft.clone(),
                                            window,
                                            cx,
                                        );
                                    }))
                                    .child(icon(IconName::MessageSquare, p.text_muted, px(10.0)))
                                    .child(line_label),
                            ),
                    );

                scroll_col = scroll_col.child(block_box);

                if let Some(draft) = self.markdown_panel.comment_draft.as_ref()
                    && draft.start_line == block.start_line
                    && draft.end_line == block.end_line
                {
                    scroll_col =
                        scroll_col.child(self.render_inline_comment_composer(draft, p, cx));
                }

                if let Some(b_comments) = comments_by_block.get(block.id.as_str()) {
                    for comment in b_comments {
                        scroll_col =
                            scroll_col.child(self.render_inline_comment_card(comment, p, cx));
                    }
                }
            }
        }

        if !unanchored.is_empty() {
            let mut sec = div()
                .mt(px(8.0))
                .pt(px(8.0))
                .border_t_1()
                .border_color(p.border_hairline)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_muted)
                        .child(format!("Unanchored comments ({})", unanchored.len())),
                );
            for comment in unanchored {
                sec = sec.child(self.render_inline_comment_card(comment, p, cx));
            }
            scroll_col = scroll_col.child(sec);
        }

        scroll_col.into_any_element()
    }

    fn render_inline_comment_composer(
        &self,
        draft: &InlineCommentDraft,
        p: &'static ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let hover_bg = p.bg_hover;
        let line_label = format_line_badge(draft.start_line, draft.end_line);
        div()
            .w_full()
            .my(px(4.0))
            .mx(px(8.0))
            .p(px(10.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.accent_primary)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.accent_primary)
                    .child(format!("Add comment on {line_label}")),
            )
            .child(
                div()
                    .w_full()
                    .min_h(px(44.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_page)
                    .px(px(6.0))
                    .py(px(4.0))
                    .child(self.markdown_comment_input.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("md-comment-cancel-btn")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_raised)
                            .hover(move |s| s.bg(hover_bg))
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.handle_cancel_inline_comment(cx);
                            }))
                            .child("Cancel"),
                    )
                    .child(
                        div()
                            .id("md-comment-save-btn")
                            .px(px(9.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .bg(p.accent_primary)
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.btn_primary_ink)
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.handle_submit_inline_comment(cx);
                            }))
                            .child("Add comment"),
                    ),
            )
    }

    fn render_inline_comment_card(
        &self,
        comment: &ReviewComment,
        p: &'static ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_editing = self.markdown_panel.editing_comment_id.as_deref() == Some(&comment.id);
        let line_label = format_line_badge(comment.start_line, comment.end_line);
        let edit_id = comment.id.clone();
        let edit_body = comment.body.clone();
        let del_id = comment.id.clone();

        let mut card = div()
            .w_full()
            .my(px(3.0))
            .p(px(9.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .font_family("Menlo")
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.accent_primary)
                            .child(line_label),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                crate::ui_kit::with_tooltip(
                                    icon_button(
                                        SharedString::from(format!("rc-edit-{}", comment.id)),
                                        IconName::Pencil,
                                        px(22.0),
                                        px(11.5),
                                        false,
                                        p,
                                    ),
                                    "Edit comment",
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _e, window, cx| {
                                        this.handle_start_edit_comment(
                                            edit_id.clone(),
                                            edit_body.clone(),
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                crate::ui_kit::with_tooltip(
                                    icon_button(
                                        SharedString::from(format!("rc-del-{}", comment.id)),
                                        IconName::Trash,
                                        px(22.0),
                                        px(11.5),
                                        false,
                                        p,
                                    ),
                                    "Delete comment",
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _e, _w, cx| {
                                        this.handle_delete_review_comment(del_id.clone(), cx);
                                    },
                                )),
                            ),
                    ),
            );

        if is_editing {
            card = card
                .child(
                    div()
                        .w_full()
                        .min_h(px(40.0))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(p.accent_primary)
                        .bg(p.bg_page)
                        .px(px(6.0))
                        .py(px(4.0))
                        .child(self.markdown_comment_input.clone()),
                )
                .child(
                    div()
                        .flex()
                        .justify_end()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id(SharedString::from(format!("rc-edit-cancel-{}", comment.id)))
                                .px(px(7.0))
                                .py(px(2.5))
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(p.border_hairline)
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .text_color(p.text_secondary)
                                .on_click(cx.listener(|this, _e, _w, cx| {
                                    this.handle_cancel_inline_comment(cx);
                                }))
                                .child("Cancel"),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("rc-edit-save-{}", comment.id)))
                                .px(px(8.0))
                                .py(px(2.5))
                                .rounded(px(4.0))
                                .bg(p.accent_primary)
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.btn_primary_ink)
                                .on_click(cx.listener(|this, _e, _w, cx| {
                                    this.handle_submit_inline_comment(cx);
                                }))
                                .child("Save"),
                        ),
                );
        } else {
            card = card.child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.text_primary)
                    .child(comment.body.clone()),
            );
        }

        card
    }

    fn render_review_tray(&self, p: &'static ThemeTokens, cx: &mut Context<Self>) -> Div {
        let comments = self.markdown_panel.comments_for_active();
        let count = comments.len();
        let expanded = self.markdown_panel.tray_expanded;
        let hover_bg = p.bg_hover;

        let header = div()
            .w_full()
            .px(px(12.0))
            .py(px(7.0))
            .bg(p.bg_card)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .id("md-review-tray-toggle")
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.markdown_panel.tray_expanded = !this.markdown_panel.tray_expanded;
                        cx.notify();
                    }))
                    .child(icon(
                        if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        },
                        p.text_muted,
                        px(12.0),
                    ))
                    .child(format!("Review Tray ({count})")),
            )
            .child(
                div()
                    .id("md-review-tray-send-btn")
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(5.0))
                    .bg(p.accent_primary)
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.btn_primary_ink)
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.handle_submit_review_tray(cx);
                    }))
                    .child(icon(IconName::ArrowUp, p.btn_primary_ink, px(11.0)))
                    .child("Send review"),
            );

        let mut tray = div()
            .w_full()
            .flex_shrink_0()
            .border_t_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .child(header);

        if expanded {
            let mut body = div()
                .w_full()
                .max_h(px(220.0))
                .px(px(12.0))
                .pb(px(10.0))
                .flex()
                .flex_col()
                .gap(px(6.0));

            let mut list = div()
                .id("md-review-tray-list")
                .max_h(px(120.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(4.0));

            for (idx, c) in comments.iter().enumerate() {
                let jump_s = c.start_line;
                let jump_e = (c.end_line > c.start_line).then_some(c.end_line);
                let del_id = c.id.clone();
                list = list.child(
                    div()
                        .id(SharedString::from(format!("md-tray-item-{idx}")))
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .hover(move |s| s.bg(hover_bg))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.markdown_panel.jump_to_line(jump_s, jump_e);
                            cx.notify();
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
                                        .font_family("Menlo")
                                        .text_size(px(10.5))
                                        .text_color(p.accent_primary)
                                        .flex_shrink_0()
                                        .child(format_line_badge(c.start_line, c.end_line)),
                                )
                                .child(
                                    div()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(11.5))
                                        .text_color(p.text_primary)
                                        .child(c.body.clone()),
                                ),
                        )
                        .child(
                            crate::ui_kit::with_tooltip(
                                icon_button(
                                    SharedString::from(format!("md-tray-del-{idx}")),
                                    IconName::Trash,
                                    px(20.0),
                                    px(11.0),
                                    false,
                                    p,
                                ),
                                "Delete comment",
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _e, _w, cx| {
                                    cx.stop_propagation();
                                    this.handle_delete_review_comment(del_id.clone(), cx);
                                },
                            )),
                        ),
                );
            }

            body = body.child(list).child(
                div()
                    .w_full()
                    .min_h(px(34.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_page)
                    .px(px(6.0))
                    .py(px(3.0))
                    .child(self.markdown_review_note_input.clone()),
            );

            tray = tray.child(body);
        }

        tray
    }
}

#[allow(dead_code)]
fn _block_type_check(_b: &MarkdownReviewBlock) -> AnyElement {
    div().into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run_git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(dir)
            .args(args)
            .status()
            .expect("spawn git");
        assert!(status.success(), "git {args:?} failed");
    }

    fn init_temp_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent_desk_md_panel_git_{label}_{}_{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn load_workspace_git_line_changes_handles_workspace_artifact_and_non_git() {
        // Non-Git directory returns None without error.
        let plain_dir = init_temp_dir("plain");
        std::fs::write(plain_dir.join("note.md"), "hello\n").expect("write note.md");
        assert!(
            load_workspace_git_line_changes(
                plain_dir.to_str().expect("utf8 path"),
                SessionFileScope::Workspace,
                "note.md",
            )
            .is_none()
        );
        let _ = std::fs::remove_dir_all(&plain_dir);

        // Git repo with a modified file.
        let repo_dir = init_temp_dir("repo");
        run_git(&repo_dir, &["init"]);
        run_git(&repo_dir, &["config", "user.email", "test@example.com"]);
        run_git(&repo_dir, &["config", "user.name", "Test User"]);
        std::fs::write(repo_dir.join("a.rs"), "line1\nline2\n").expect("write a.rs");
        run_git(&repo_dir, &["add", "a.rs"]);
        run_git(&repo_dir, &["commit", "-m", "init"]);

        // Clean file returns None.
        let repo_str = repo_dir.to_str().expect("utf8 path");
        assert!(
            load_workspace_git_line_changes(repo_str, SessionFileScope::Workspace, "a.rs")
                .is_none()
        );

        // Modify file: workspace scope reports additions/deletions.
        std::fs::write(repo_dir.join("a.rs"), "line1\nchanged\nadded\n").expect("modify a.rs");
        let changes =
            load_workspace_git_line_changes(repo_str, SessionFileScope::Workspace, "a.rs")
                .expect("expected git line changes");
        assert_eq!(changes.additions, 2);
        assert_eq!(changes.deletions, 1);

        // Artifact scope always skips Git query even if path matches a modified file.
        assert!(
            load_workspace_git_line_changes(repo_str, SessionFileScope::Artifact, "a.rs").is_none()
        );

        // Reverting file clears changes on subsequent load/reload.
        run_git(&repo_dir, &["checkout", "--", "a.rs"]);
        assert!(
            load_workspace_git_line_changes(repo_str, SessionFileScope::Workspace, "a.rs")
                .is_none()
        );

        let _ = std::fs::remove_dir_all(&repo_dir);
    }

    #[test]
    fn highlight_code_view_window_preserves_multiline_state_and_theme_colors() {
        use crate::theme::{ColorSchemeId, palette};

        let mut lines: Vec<&str> = Vec::new();
        lines.push("/* header comment");
        lines.extend(std::iter::repeat_n(
            "   comment body line",
            CODE_VIEW_WINDOW_LINES + 50,
        ));
        lines.push("   end comment */");
        lines.push("fn target() { let n = 7; }");

        let total = lines.len();
        let active_line = Some(total);
        let (win_start, win_end) = code_view_window_bounds(total, active_line);
        assert!(win_start > 0, "large file should shift window start");
        assert_eq!(win_end - win_start, CODE_VIEW_WINDOW_LINES);

        let dark_p = palette(ColorSchemeId::Default, ThemeMode::Dark);
        let light_p = palette(ColorSchemeId::Gruvbox, ThemeMode::Light);

        let dark_hl =
            highlight_code_view_window(&lines, win_start, win_end, "rs", ThemeMode::Dark, dark_p);
        let light_hl =
            highlight_code_view_window(&lines, win_start, win_end, "rs", ThemeMode::Light, light_p);

        assert_eq!(dark_hl.len(), win_end - win_start);
        assert_eq!(light_hl.len(), win_end - win_start);

        let dark_tokens = SyntaxThemeTokens::from_palette(ThemeMode::Dark, dark_p);
        assert!(
            dark_hl[0]
                .highlights
                .iter()
                .all(|(_, s)| s.color == Some(dark_tokens.comment.into()))
                && !dark_hl[0].highlights.is_empty(),
            "first visible line inside multiline comment must stay comment-colored"
        );
        assert_ne!(
            dark_hl.last().expect("dark last").highlights,
            light_hl.last().expect("light last").highlights,
            "switching ColorSchemeId/ThemeMode must update code view syntax colors"
        );
    }

    #[test]
    fn git_change_style_for_line_maps_markers_and_selection() {
        use crate::theme::{ColorSchemeId, palette};

        let p = palette(ColorSchemeId::Default, ThemeMode::Dark);

        let added = git_change_style_for_line(Some(LineChangeKind::Added), false, false, p);
        assert_eq!(added.bar_color, Some(p.diff_add_ink));
        assert!(!added.del_tick_top && !added.del_tick_bottom);
        assert_eq!(added.row_bg, tinted(p.diff_add_ink, 0.08));
        assert_eq!(added.line_num_color, p.diff_add_ink);

        let modified = git_change_style_for_line(Some(LineChangeKind::Modified), false, false, p);
        assert_eq!(modified.bar_color, Some(p.accent_amber_ink));
        assert_eq!(modified.row_bg, tinted(p.accent_amber_ink, 0.08));
        assert_eq!(modified.line_num_color, p.accent_amber_ink);

        let del_above =
            git_change_style_for_line(Some(LineChangeKind::DeletedAbove), true, false, p);
        assert_eq!(del_above.bar_color, None);
        assert!(del_above.del_tick_top);
        assert!(!del_above.del_tick_bottom);

        let del_below =
            git_change_style_for_line(Some(LineChangeKind::DeletedBelow), true, false, p);
        assert!(!del_below.del_tick_top);
        assert!(del_below.del_tick_bottom);

        // Selected line preserves git gutter bar and deletion tick while using selection row tint.
        let added_selected = git_change_style_for_line(Some(LineChangeKind::Added), true, true, p);
        assert_eq!(added_selected.bar_color, Some(p.diff_add_ink));
        assert!(added_selected.del_tick_top);
        assert_eq!(added_selected.row_bg, tinted(p.accent_primary, 0.18));
        assert_eq!(added_selected.line_num_color, p.accent_primary);

        let clean = git_change_style_for_line(None, false, false, p);
        assert_eq!(clean.bar_color, None);
        assert!(!clean.del_tick_top && !clean.del_tick_bottom);
        assert_eq!(clean.row_bg, p.bg_deep);
        assert_eq!(clean.line_num_color, p.text_muted);
    }
}
