use std::path::PathBuf;

use agent_desk_core::scripts::{
    ScriptDefinition, ScriptRunRequest, ScriptRunStatus, delete_script, list_scripts, run_script,
    upsert_script,
};
use gpui::{Context, Div, FontWeight, Stateful, Window, div, prelude::*, px, rgb};

use crate::composer::ComposerView;
use crate::state::ActiveModal;
use crate::view::AgentDeskView;

fn set_input_text(input: &gpui::Entity<ComposerView>, text: &str, cx: &mut Context<AgentDeskView>) {
    input.update(cx, |editor, cx| {
        let end = editor.content().len();
        editor.replace_byte_range(0..end, text, Some(text.len()), cx);
    });
}

impl AgentDeskView {
    pub(crate) fn open_scripts_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_scripts_from_store();
        self.state.open_modal(ActiveModal::Scripts);
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn reload_scripts_from_store(&mut self) {
        let Some(store) = self.settings_store.as_ref() else {
            return;
        };
        match list_scripts(store) {
            Ok(scripts) => {
                self.state.scripts.scripts = scripts;
                self.state.scripts.last_error = None;
            }
            Err(err) => {
                self.state.scripts.last_error = Some(err.to_string());
            }
        }
    }

    fn active_script_workspace_path(&self) -> String {
        self.state
            .active_session()
            .map(|s| s.workspace_path.clone())
            .filter(|p| !p.trim().is_empty())
            .or_else(|| {
                let dir = self.state.default_workspace_dir.trim();
                (!dir.is_empty()).then(|| dir.to_string())
            })
            .unwrap_or_default()
    }

    pub(crate) fn handle_scripts_begin_create(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_scripts_begin_create_with_scope(None, window, cx);
    }

    pub(crate) fn handle_scripts_begin_create_with_scope(
        &mut self,
        workspace_path: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.scripts.begin_create_with_scope(workspace_path);
        self.sync_script_inputs_from_form(cx);
        window.focus(self.script_name_input.read(cx).focus_handle());
        cx.notify();
    }

    pub(crate) fn handle_scripts_begin_edit(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.scripts.begin_edit(&id);
        self.sync_script_inputs_from_form(cx);
        window.focus(self.script_name_input.read(cx).focus_handle());
        cx.notify();
    }

    fn sync_script_inputs_from_form(&self, cx: &mut Context<Self>) {
        let name = self.state.scripts.form.name.clone();
        let command = self.state.scripts.form.command.clone();
        let timeout = self.state.scripts.form.timeout_secs_input.clone();
        set_input_text(&self.script_name_input, &name, cx);
        set_input_text(&self.script_command_input, &command, cx);
        set_input_text(&self.script_timeout_input, &timeout, cx);
    }

    pub(crate) fn handle_scripts_save_form(&mut self, cx: &mut Context<Self>) {
        let workspace_path = self.active_script_workspace_path();
        let def = match self.state.scripts.form.validate_and_build(&workspace_path) {
            Ok(d) => d,
            Err(_) => {
                cx.notify();
                return;
            }
        };
        let Some(store) = self.settings_store.as_ref() else {
            self.state.scripts.form.validation_error =
                Some("Settings store unavailable.".to_string());
            cx.notify();
            return;
        };
        match upsert_script(store, &def) {
            Ok(saved) => {
                self.state.scripts.selected_script_id = Some(saved.id);
                self.state.scripts.close_form();
                self.reload_scripts_from_store();
            }
            Err(err) => {
                self.state.scripts.form.validation_error = Some(err.to_string());
            }
        }
        cx.notify();
    }

    pub(crate) fn handle_scripts_delete(&mut self, id: String, cx: &mut Context<Self>) {
        if let Some(store) = self.settings_store.as_ref() {
            if let Err(err) = delete_script(store, &id) {
                self.state.scripts.last_error = Some(err.to_string());
            } else {
                if self.state.scripts.selected_script_id.as_deref() == Some(id.as_str()) {
                    self.state.scripts.selected_script_id = None;
                }
                if matches!(
                    &self.state.extensions.pending_delete,
                    Some(crate::extensions_state::PendingExtensionDelete::Script(pid))
                        if pid == &id
                ) {
                    self.state.extensions.pending_delete = None;
                }
                self.reload_scripts_from_store();
            }
        }
        cx.notify();
    }

    pub(crate) fn handle_scripts_run(&mut self, def: ScriptDefinition, cx: &mut Context<Self>) {
        if self.state.scripts.is_running {
            return;
        }
        let cwd_raw = if !def.workspace_path.trim().is_empty() {
            def.workspace_path.clone()
        } else {
            self.active_script_workspace_path()
        };
        if cwd_raw.trim().is_empty() {
            self.state.scripts.last_error =
                Some("No active workspace directory found to run script.".to_string());
            cx.notify();
            return;
        }

        self.state.scripts.mark_run_started(&def.id, &def.name);
        cx.notify();

        let req = ScriptRunRequest {
            script_id: Some(def.id),
            command_override: Some(def.command),
            cwd: PathBuf::from(cwd_raw),
            timeout_secs: def.timeout_secs,
            extra_env: def.env,
        };

        let task = cx
            .background_executor()
            .spawn(async move { run_script(&req) });

        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                view.state.scripts.mark_run_finished(result);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_scripts_handoff_to_agent(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.state.scripts.build_fix_handoff_prompt() else {
            return;
        };
        set_input_text(&self.composer, &prompt, cx);
        self.close_active_modal_without_focus(cx);
        window.focus(self.composer.read(cx).focus_handle());
        cx.notify();
    }

    pub(crate) fn render_scripts_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let ws = self.active_script_workspace_path();
        let visible = self.state.scripts.visible_scripts(&ws);
        let is_running = self.state.scripts.is_running;

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .pb_3()
            .border_b_1()
            .border_color(p.border_hairline)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Scripts (0-token)"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(if ws.is_empty() {
                                "Global scripts".to_string()
                            } else {
                                format!("Global + {ws}")
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("scripts-open-ext-btn")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(p.bg_raised)
                            .text_xs()
                            .text_color(p.text_secondary)
                            .cursor_pointer()
                            .child("Quản lý trong Extensions")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close_active_modal_without_focus(cx);
                                this.open_extensions_view(
                                    crate::extensions_state::ExtensionsTab::Scripts,
                                    false,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        div()
                            .id("scripts-new-btn")
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .bg(p.btn_primary_bg)
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.btn_primary_ink)
                            .cursor_pointer()
                            .child("+ Tạo script")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.handle_scripts_begin_create(window, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("scripts-close-btn")
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(p.bg_raised)
                            .text_xs()
                            .text_color(p.text_secondary)
                            .cursor_pointer()
                            .child("Đóng")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_active_modal_without_focus(cx);
                                this.restore_previous_focus(window, cx);
                            })),
                    ),
            );

        let mut list = div()
            .id("scripts-list-scroll")
            .flex()
            .flex_col()
            .gap_1p5()
            .max_h(px(240.0))
            .overflow_y_scroll();

        if visible.is_empty() {
            list = list.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(p.bg_raised)
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(
                        "Chưa có script nào. Bấm “+ Tạo script” để thêm tác vụ nhanh như check & push code.",
                    ),
            );
        } else {
            for def in visible {
                let def_run = def.clone();
                let id_edit = def.id.clone();
                let id_del = def.id.clone();
                let scope_label = if def.is_global() { "Global" } else { "Project" };
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2p5()
                        .py_2()
                        .rounded_md()
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_card)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.text_primary)
                                                .child(def.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .px_1p5()
                                                .py(px(1.0))
                                                .rounded_sm()
                                                .bg(p.bg_raised)
                                                .text_size(px(10.0))
                                                .text_color(p.text_muted)
                                                .child(scope_label),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(p.text_muted)
                                        .child(def.command.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .id(gpui::SharedString::from(format!(
                                            "script-run-{}",
                                            def.id
                                        )))
                                        .px_2()
                                        .py_1()
                                        .rounded_sm()
                                        .bg(if is_running {
                                            p.bg_raised
                                        } else {
                                            p.btn_primary_bg
                                        })
                                        .text_xs()
                                        .text_color(if is_running {
                                            p.text_muted
                                        } else {
                                            p.btn_primary_ink
                                        })
                                        .cursor_pointer()
                                        .child(if is_running { "..." } else { "Chạy" })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.handle_scripts_run(def_run.clone(), cx);
                                        })),
                                )
                                .child(
                                    div()
                                        .id(gpui::SharedString::from(format!(
                                            "script-edit-{}",
                                            def.id
                                        )))
                                        .px_1p5()
                                        .py_1()
                                        .rounded_sm()
                                        .bg(p.bg_raised)
                                        .text_xs()
                                        .text_color(p.text_secondary)
                                        .cursor_pointer()
                                        .child("Sửa")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.handle_scripts_begin_edit(
                                                id_edit.clone(),
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    div()
                                        .id(gpui::SharedString::from(format!(
                                            "script-del-{}",
                                            def.id
                                        )))
                                        .px_1p5()
                                        .py_1()
                                        .rounded_sm()
                                        .bg(p.bg_raised)
                                        .text_xs()
                                        .text_color(p.status_negative)
                                        .cursor_pointer()
                                        .child("Xoá")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.handle_scripts_delete(id_del.clone(), cx);
                                        })),
                                ),
                        ),
                );
            }
        }

        let mut body = div()
            .id("scripts-modal-card")
            .w(px(680.0))
            .max_h(px(640.0))
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded_xl()
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_page)
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(header)
            .child(list);

        if let Some(err) = self.state.scripts.last_error.as_ref() {
            body = body.child(
                div()
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .bg(p.status_negative_surface)
                    .text_xs()
                    .text_color(p.status_negative_ink)
                    .child(err.clone()),
            );
        }

        if self.state.scripts.form_open {
            body = body.child(self.render_scripts_form_box(cx));
        }

        if let Some(out_box) = self.render_scripts_output_box(cx) {
            body = body.child(out_box);
        }

        body
    }

    pub(crate) fn render_scripts_form_box(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let is_global = self.state.scripts.form.is_global;
        let scope_label = if is_global {
            "Phạm vi: Global".to_string()
        } else if let Some(target_ws) = self
            .state
            .scripts
            .form
            .workspace_path_override
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            let short = std::path::Path::new(target_ws)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(target_ws);
            format!("Phạm vi: Project ({short})")
        } else {
            "Phạm vi: Project hiện tại".to_string()
        };
        let form_err = self.state.scripts.form.validation_error.clone();
        let mut form_box = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(if self.state.scripts.form.editing_id.is_some() {
                        "Sửa script"
                    } else {
                        "Tạo script mới"
                    }),
            )
            .child(self.script_name_input.clone())
            .child(self.script_command_input.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(140.0)).child(self.script_timeout_input.clone()))
                    .child(
                        div()
                            .id("scripts-scope-toggle")
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_card)
                            .text_xs()
                            .text_color(p.text_primary)
                            .cursor_pointer()
                            .child(scope_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.scripts.form.is_global =
                                    !this.state.scripts.form.is_global;
                                cx.notify();
                            })),
                    ),
            );
        if let Some(err) = form_err {
            form_box = form_box.child(div().text_xs().text_color(p.status_negative).child(err));
        }
        form_box.child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap_2()
                .child(
                    div()
                        .id("scripts-form-cancel")
                        .px_2p5()
                        .py_1()
                        .rounded_sm()
                        .bg(p.bg_card)
                        .text_xs()
                        .text_color(p.text_secondary)
                        .cursor_pointer()
                        .child("Hủy")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.scripts.close_form();
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("scripts-form-save")
                        .px_2p5()
                        .py_1()
                        .rounded_sm()
                        .bg(p.btn_primary_bg)
                        .text_xs()
                        .text_color(p.btn_primary_ink)
                        .cursor_pointer()
                        .child("Lưu")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.handle_scripts_save_form(cx);
                        })),
                ),
        )
    }

    pub(crate) fn render_scripts_output_box(&self, cx: &mut Context<Self>) -> Option<Div> {
        let result = self.state.scripts.last_result.as_ref()?;
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let (badge, badge_color) = match result.status {
            ScriptRunStatus::Succeeded => ("PASS", p.status_positive),
            ScriptRunStatus::Failed => ("FAIL", p.status_negative),
            ScriptRunStatus::TimedOut => ("TIMEOUT", p.accent_amber),
            ScriptRunStatus::SpawnError => ("ERROR", p.status_negative),
        };
        let exit_label = result
            .exit_code
            .map_or_else(|| "none".to_string(), |c| c.to_string());

        let mut out_box = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_sm()
                                    .bg(badge_color)
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xffffff))
                                    .child(badge),
                            )
                            .child(div().text_xs().text_color(p.text_secondary).child(format!(
                                "{} • exit {exit_label} • {}ms",
                                self.state.scripts.last_run_script_name, result.duration_ms
                            ))),
                    )
                    .when(!result.is_success(), |el| {
                        el.child(
                            div()
                                .id("scripts-handoff-btn")
                                .px_2p5()
                                .py_1()
                                .rounded_sm()
                                .bg(p.btn_primary_bg)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.btn_primary_ink)
                                .cursor_pointer()
                                .child("Nhờ agent sửa")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.handle_scripts_handoff_to_agent(window, cx);
                                })),
                        )
                    }),
            );

        if !result.stdout.trim().is_empty() {
            out_box = out_box.child(
                div()
                    .id("scripts-stdout-scroll")
                    .text_size(px(11.0))
                    .text_color(p.text_primary)
                    .max_h(px(120.0))
                    .overflow_y_scroll()
                    .child(result.stdout.clone()),
            );
        }
        if !result.stderr.trim().is_empty() {
            out_box = out_box.child(
                div()
                    .id("scripts-stderr-scroll")
                    .text_size(px(11.0))
                    .text_color(p.status_negative)
                    .max_h(px(120.0))
                    .overflow_y_scroll()
                    .child(result.stderr.clone()),
            );
        }
        Some(out_box)
    }
}
