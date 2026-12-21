//! GPUI renderer and event handlers for the right-split Desktop `MarkdownPanel`
//! and `MarkdownFileChips` (Wave 4).

use gpui::{
    ClipboardItem, Context, Div, FontWeight, Rgba, SharedString, Styled, Window, div, prelude::*,
    px,
};

use crate::icons::{IconName, icon};
use crate::markdown::render_markdown;
use crate::markdown_panel_state::{
    MarkdownPanelMode, load_workspace_markdown_file, save_workspace_markdown_file,
};
use crate::state::ChatViewMode;
use crate::theme::ThemeTokens;
use crate::ui_kit::icon_button;
use crate::view::AgentDeskView;

fn tinted(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

impl AgentDeskView {
    /// Opens a workspace-contained Markdown document in the right-split panel.
    /// Switches out of `ChatViewMode::Diff` so only one panel owns the right split.
    pub(crate) fn handle_open_markdown_panel(
        &mut self,
        session_id: String,
        workspace_path: String,
        rel_path: String,
        cx: &mut Context<Self>,
    ) {
        if self.state.chat_view_mode == ChatViewMode::Diff {
            self.state.set_chat_view_mode(ChatViewMode::Chat);
            self.sync_chat_list_reset();
        }
        match load_workspace_markdown_file(&workspace_path, &rel_path) {
            Ok(doc) => {
                let text = doc.content.clone();
                self.markdown_panel
                    .open_doc(session_id, workspace_path, doc);
                self.markdown_panel_editor.update(cx, |editor, cx| {
                    editor.restore_text(text, cx);
                });
            }
            Err(err) => {
                self.markdown_panel
                    .open_error(session_id, workspace_path, rel_path, err);
            }
        }
        cx.notify();
    }

    pub(crate) fn handle_reload_markdown_panel(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.markdown_panel.session_id.clone() else {
            return;
        };
        let Some(workspace_path) = self.markdown_panel.workspace_path.clone() else {
            return;
        };
        let Some(rel_path) = self.markdown_panel.rel_path.clone() else {
            return;
        };
        self.handle_open_markdown_panel(session_id, workspace_path, rel_path, cx);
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

    pub(crate) fn handle_save_markdown_panel(&mut self, cx: &mut Context<Self>) {
        let Some(workspace_path) = self.markdown_panel.workspace_path.clone() else {
            return;
        };
        let Some(rel_path) = self.markdown_panel.rel_path.clone() else {
            return;
        };
        let content = self.markdown_panel_editor.read(cx).content().to_string();
        match save_workspace_markdown_file(&workspace_path, &rel_path, &content) {
            Ok(doc) => {
                self.markdown_panel.mark_saved(doc);
            }
            Err(err) => {
                self.markdown_panel.error = Some(err);
                self.markdown_panel.notice = None;
            }
        }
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
    ) -> Div {
        let rel_path = self
            .markdown_panel
            .rel_path
            .as_deref()
            .unwrap_or("Document.md");
        let is_edit = self.markdown_panel.mode == MarkdownPanelMode::Edit;
        let is_dirty = self.markdown_panel.dirty;
        let has_doc = self.markdown_panel.doc.is_some();
        let copy_key = format!("md-panel-copy-{rel_path}");
        let is_copied = self.copied_feedback_key.as_deref() == Some(copy_key.as_str());
        let hover_bg = p.bg_hover;

        let mut header_right = div().flex().items_center().gap(px(5.0)).flex_shrink_0();
        if has_doc {
            header_right = header_right.child(
                div()
                    .flex()
                    .items_center()
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .p(px(2.0))
                    .gap(px(2.0))
                    .child(
                        div()
                            .id("md-panel-mode-read")
                            .px(px(7.0))
                            .py(px(2.5))
                            .rounded(px(4.0))
                            .bg(if !is_edit { p.bg_card } else { p.bg_raised })
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if !is_edit {
                                p.text_primary
                            } else {
                                p.text_muted
                            })
                            .on_click(cx.listener(|this, _event, window, cx| {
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
                            .px(px(7.0))
                            .py(px(2.5))
                            .rounded(px(4.0))
                            .bg(if is_edit { p.bg_card } else { p.bg_raised })
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_edit {
                                p.text_primary
                            } else {
                                p.text_muted
                            })
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.handle_set_markdown_panel_mode(
                                    MarkdownPanelMode::Edit,
                                    window,
                                    cx,
                                );
                            }))
                            .child("Edit"),
                    ),
            );

            if is_edit {
                let save_bg = if is_dirty {
                    p.btn_primary_bg
                } else {
                    p.bg_raised
                };
                let save_ink = if is_dirty {
                    p.btn_primary_ink
                } else {
                    p.text_muted
                };
                let save_hover = if is_dirty {
                    p.btn_primary_hover
                } else {
                    p.bg_raised
                };
                let mut save_btn = div()
                    .id("md-panel-save-btn")
                    .h(px(24.0))
                    .px(px(9.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(if is_dirty {
                        p.btn_primary_bg
                    } else {
                        p.border_hairline
                    })
                    .bg(save_bg)
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(save_ink)
                    .child(icon(IconName::Check, save_ink, px(11.5)))
                    .child("Save");
                if is_dirty {
                    save_btn = save_btn
                        .hover(move |s| s.bg(save_hover))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.handle_save_markdown_panel(cx);
                        }));
                }
                header_right = header_right.child(save_btn);
            }

            if let Some(doc) = self.markdown_panel.doc.as_ref() {
                let text_to_copy = if is_edit {
                    self.markdown_panel_editor.read(cx).content().to_string()
                } else {
                    doc.content.clone()
                };
                let key_cb = copy_key.clone();
                let copy_btn = icon_button(
                    "md-panel-copy-btn",
                    if is_copied {
                        IconName::Check
                    } else {
                        IconName::Copy
                    },
                    px(26.0),
                    px(13.0),
                    is_copied,
                    p,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text_to_copy.clone()));
                    this.trigger_copied_feedback(key_cb.clone(), cx);
                }));
                header_right = header_right.child(if is_copied {
                    crate::motion::with_micro_enter(copy_btn, "anim-md-panel-copied")
                        .into_any_element()
                } else {
                    copy_btn.into_any_element()
                });
            }
        }

        header_right = header_right.child(
            icon_button(
                "md-panel-reload-btn",
                IconName::RefreshCw,
                px(26.0),
                px(13.0),
                false,
                p,
            )
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.handle_reload_markdown_panel(cx);
            })),
        );

        if !self.state.editors.editors.is_empty()
            && let (Some(ws), Some(rel)) = (
                self.markdown_panel.workspace_path.clone(),
                self.markdown_panel.rel_path.clone(),
            )
        {
            header_right = header_right.child(
                icon_button(
                    "md-panel-open-editor-btn",
                    IconName::ExternalLink,
                    px(26.0),
                    px(13.0),
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.handle_open_file_in_editor(ws.clone(), rel.clone(), None, None, cx);
                })),
            );
        }

        header_right = header_right.child(
            icon_button(
                "md-panel-close-btn",
                IconName::X,
                px(26.0),
                px(13.5),
                false,
                p,
            )
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.handle_close_markdown_panel(cx);
            })),
        );

        let header = div()
            .h(px(44.0))
            .flex_shrink_0()
            .px(px(12.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(p.bg_session_detail)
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
                    .gap(px(7.0))
                    .child(icon(IconName::Book, p.accent_primary, px(14.0)).flex_shrink_0())
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .font_family("Menlo")
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(rel_path.to_string()),
                    )
                    .when(is_dirty, |el| {
                        el.child(
                            div()
                                .w(px(6.0))
                                .h(px(6.0))
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(p.accent_amber_ink),
                        )
                    }),
            )
            .child(header_right);

        let mut panel = div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .h_full()
            .bg(p.bg_session_detail)
            .text_color(p.text_primary)
            .flex()
            .flex_col()
            .child(header);

        if self.markdown_panel.recent_files.len() > 1 {
            let mut strip = div()
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(6.0))
                .border_b_1()
                .border_color(p.border_hairline)
                .bg(p.bg_deep)
                .flex()
                .flex_wrap()
                .gap(px(5.0));
            for (idx, recent) in self.markdown_panel.recent_files.iter().enumerate() {
                let active = self.markdown_panel.rel_path.as_deref() == Some(recent.as_str());
                let name = recent.rsplit('/').next().unwrap_or(recent.as_str());
                let sid = self.markdown_panel.session_id.clone().unwrap_or_default();
                let ws = self
                    .markdown_panel
                    .workspace_path
                    .clone()
                    .unwrap_or_default();
                let target_rel = recent.clone();
                strip = strip.child(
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
                            p.bg_card
                        })
                        .hover(move |s| s.bg(hover_bg))
                        .cursor_pointer()
                        .font_family("Menlo")
                        .text_size(px(10.5))
                        .text_color(if active {
                            p.text_primary
                        } else {
                            p.text_secondary
                        })
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            if !sid.is_empty() && !ws.is_empty() {
                                this.handle_open_markdown_panel(
                                    sid.clone(),
                                    ws.clone(),
                                    target_rel.clone(),
                                    cx,
                                );
                            }
                        }))
                        .child(name.to_string()),
                );
            }
            panel = panel.child(strip);
        }

        if let Some(err) = self.markdown_panel.error.as_deref() {
            panel = panel.child(
                div()
                    .flex_shrink_0()
                    .px(px(12.0))
                    .py(px(7.0))
                    .border_b_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .text_size(px(11.5))
                    .text_color(p.status_negative_ink)
                    .child(err.to_string()),
            );
        } else if let Some(notice) = self.markdown_panel.notice.as_deref() {
            panel = panel.child(
                div()
                    .flex_shrink_0()
                    .px(px(12.0))
                    .py(px(5.0))
                    .border_b_1()
                    .border_color(p.status_positive_border)
                    .bg(p.status_positive_surface)
                    .text_size(px(11.0))
                    .text_color(p.status_positive_ink)
                    .child(notice.to_string()),
            );
        }

        if let Some(doc) = self.markdown_panel.doc.as_ref() {
            if is_edit {
                panel = panel.child(
                    div()
                        .id("markdown-panel-edit-scroll")
                        .flex_1()
                        .min_h(px(0.0))
                        .w_full()
                        .overflow_y_scroll()
                        .bg(p.bg_card)
                        .p(px(12.0))
                        .child(self.markdown_panel_editor.clone()),
                );
            } else {
                panel = panel.child(
                    div()
                        .id("markdown-panel-read-scroll")
                        .flex_1()
                        .min_h(px(0.0))
                        .w_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.markdown_panel_scroll)
                        .px(px(20.0))
                        .py(px(16.0))
                        .flex()
                        .justify_center()
                        .child(div().w_full().max_w(px(760.0)).child(render_markdown(
                            &doc.content,
                            "md-panel-doc",
                            p,
                            p.text_primary,
                        ))),
                );
            }
        } else {
            panel = panel.child(
                div()
                    .flex_1()
                    .p(px(20.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.5))
                    .text_color(p.text_muted)
                    .child("Unable to display this Markdown file."),
            );
        }

        panel
    }
}
