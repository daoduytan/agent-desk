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
                if let Some(session_id) = view.state.selected_session_id.clone()
                    && view.state.diff_by_session.contains_key(&session_id)
                {
                    view.request_diff_summary_load(session_id, true, cx);
                }
                view.request_uncommitted_files_refresh(cx);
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
            .gap_3()
            .pb_3()
            .border_b_1()
            .border_color(p.border_hairline)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .overflow_hidden()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .truncate()
                            .child("Scripts (0-token)"),
                    )
                    .child(div().text_xs().text_color(p.text_muted).truncate().child(
                        if ws.is_empty() {
                            "Global scripts".to_string()
                        } else {
                            format!("Global + {ws}")
                        },
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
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
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .child("Manage in Extensions")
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
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .child("+ New Script")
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
                            .whitespace_nowrap()
                            .cursor_pointer()
                            .child("Close")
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
                        "No scripts yet. Click “+ New Script” to add quick actions like check & push.",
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
                        .gap_3()
                        .px_2p5()
                        .py_2()
                        .rounded_md()
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_card)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .min_w_0()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.text_primary)
                                                .truncate()
                                                .child(def.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1p5()
                                                .py(px(1.0))
                                                .rounded_sm()
                                                .bg(p.bg_raised)
                                                .text_size(px(10.0))
                                                .text_color(p.text_muted)
                                                .whitespace_nowrap()
                                                .child(scope_label),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(p.text_muted)
                                        .truncate()
                                        .child(crate::scripts_state::command_preview_line(
                                            &def.command,
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_shrink_0()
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
                                        .whitespace_nowrap()
                                        .cursor_pointer()
                                        .child(if is_running { "..." } else { "Run" })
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
                                        .whitespace_nowrap()
                                        .cursor_pointer()
                                        .child("Edit")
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
                                        .whitespace_nowrap()
                                        .cursor_pointer()
                                        .child("Delete")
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
            .overflow_hidden()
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
            "Scope: Global".to_string()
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
            format!("Scope: Project ({short})")
        } else {
            "Scope: Current Project".to_string()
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
                        "Edit Script"
                    } else {
                        "New Script"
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
                        .child("Cancel")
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
                        .child("Save")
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
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_sm()
                                    .bg(badge_color)
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xffffff))
                                    .child(badge),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .truncate()
                                    .child(format!(
                                        "{} • exit {exit_label} • {}ms",
                                        self.state.scripts.last_run_script_name, result.duration_ms
                                    )),
                            ),
                    )
                    .when(!result.is_success(), |el| {
                        el.child(
                            div()
                                .id("scripts-handoff-btn")
                                .flex_shrink_0()
                                .px_2p5()
                                .py_1()
                                .rounded_sm()
                                .bg(p.btn_primary_bg)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.btn_primary_ink)
                                .whitespace_nowrap()
                                .cursor_pointer()
                                .child("Ask Agent to Fix")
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

    pub(crate) fn sync_inline_script_chat_rows(&mut self, scroll_to_bottom: bool) {
        self.chat_rows = self.state.build_chat_rows();
        self.chat_list.reset(self.chat_rows.len());
        if scroll_to_bottom && !self.chat_rows.is_empty() {
            self.chat_list
                .scroll_to_reveal_item(self.chat_rows.len().saturating_sub(1));
        }
    }

    pub(crate) fn handle_inline_script_run(
        &mut self,
        session_id: String,
        def: ScriptDefinition,
        cx: &mut Context<Self>,
    ) {
        let cwd_raw = if !def.workspace_path.trim().is_empty() {
            def.workspace_path.clone()
        } else {
            self.active_script_workspace_path()
        };
        let run_id = self
            .state
            .scripts
            .start_inline_run(&session_id, &def.id, &def.name, &cwd_raw);
        if cwd_raw.trim().is_empty() {
            self.state.scripts.fail_inline_run(
                &session_id,
                run_id,
                "No active workspace directory found to run script.".to_string(),
            );
            self.sync_inline_script_chat_rows(true);
            cx.notify();
            return;
        }

        self.sync_inline_script_chat_rows(true);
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
                view.state
                    .scripts
                    .finish_inline_run(&session_id, run_id, result);
                if view.state.diff_by_session.contains_key(&session_id) {
                    view.request_diff_summary_load(session_id.clone(), true, cx);
                }
                view.request_uncommitted_files_refresh(cx);
                if view.state.selected_session_id.as_deref() == Some(session_id.as_str()) {
                    view.sync_inline_script_chat_rows(true);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_inline_script_rerun(
        &mut self,
        session_id: String,
        script_id: String,
        cx: &mut Context<Self>,
    ) {
        self.reload_scripts_from_store();
        if let Some(def) = self
            .state
            .scripts
            .scripts
            .iter()
            .find(|s| s.id == script_id)
            .cloned()
        {
            self.handle_inline_script_run(session_id, def, cx);
        }
    }

    pub(crate) fn handle_inline_script_handoff(
        &mut self,
        session_id: &str,
        run_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self
            .state
            .scripts
            .find_inline_run(session_id, run_id)
            .and_then(|r| r.fix_handoff_prompt())
        else {
            return;
        };
        set_input_text(&self.composer, &prompt, cx);
        window.focus(self.composer.read(cx).focus_handle());
        cx.notify();
    }

    pub(crate) fn render_inline_script_run_card(
        &self,
        run_id: u64,
        p: &'static crate::theme::ThemeTokens,
        view_entity: gpui::Entity<AgentDeskView>,
    ) -> gpui::AnyElement {
        let Some(session_id) = self.state.selected_session_id.as_deref() else {
            return div().into_any_element();
        };
        let Some(run) = self.state.scripts.find_inline_run(session_id, run_id) else {
            return div().into_any_element();
        };

        let (badge, badge_color) = if run.is_running {
            ("RUNNING", p.accent_amber)
        } else if run.error.is_some() {
            ("ERROR", p.status_negative)
        } else if let Some(res) = run.result.as_ref() {
            match res.status {
                ScriptRunStatus::Succeeded => ("PASS", p.status_positive),
                ScriptRunStatus::Failed => ("FAIL", p.status_negative),
                ScriptRunStatus::TimedOut => ("TIMEOUT", p.accent_amber),
                ScriptRunStatus::SpawnError => ("ERROR", p.status_negative),
            }
        } else {
            ("DONE", p.text_muted)
        };

        let meta_text = if run.is_running {
            "0-token • running…".to_string()
        } else if let Some(res) = run.result.as_ref() {
            let exit_label = res
                .exit_code
                .map_or_else(|| "none".to_string(), |c| c.to_string());
            format!("0-token • exit {exit_label} • {}ms", res.duration_ms)
        } else {
            "0-token".to_string()
        };

        let has_failed = run.result.as_ref().is_some_and(|r| !r.is_success());
        let has_output = run.error.as_deref().is_some_and(|e| !e.trim().is_empty())
            || run
                .result
                .as_ref()
                .is_some_and(|r| !r.stdout.trim().is_empty() || !r.stderr.trim().is_empty());

        let sid_fix = run.session_id.clone();
        let sid_rerun = run.session_id.clone();
        let sid_toggle = run.session_id.clone();
        let sid_dismiss = run.session_id.clone();
        let script_id_rerun = run.script_id.clone();
        let v_fix = view_entity.clone();
        let v_rerun = view_entity.clone();
        let v_toggle = view_entity.clone();
        let v_dismiss = view_entity;

        let mut card = div()
            .id(gpui::SharedString::from(format!(
                "inline-script-run-{run_id}"
            )))
            .w_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap_1p5()
            .px_3()
            .py_2()
            .rounded_lg()
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_sm()
                                    .bg(badge_color)
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(0xffffff))
                                    .whitespace_nowrap()
                                    .child(badge),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .truncate()
                                    .child(run.script_name.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.0))
                                    .text_color(p.text_muted)
                                    .whitespace_nowrap()
                                    .child(meta_text),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1()
                            .when(has_failed, |el| {
                                el.child(
                                    div()
                                        .id(gpui::SharedString::from(format!(
                                            "inline-script-fix-{run_id}"
                                        )))
                                        .px_2()
                                        .py_1()
                                        .rounded_sm()
                                        .bg(p.btn_primary_bg)
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.btn_primary_ink)
                                        .whitespace_nowrap()
                                        .cursor_pointer()
                                        .child("Ask Agent to Fix")
                                        .on_click(move |_, window, cx| {
                                            let sid = sid_fix.clone();
                                            v_fix.update(cx, |this, cx| {
                                                this.handle_inline_script_handoff(
                                                    &sid, run_id, window, cx,
                                                );
                                            });
                                        }),
                                )
                            })
                            .when(!run.is_running, |el| {
                                el.child(
                                    div()
                                        .id(gpui::SharedString::from(format!(
                                            "inline-script-rerun-{run_id}"
                                        )))
                                        .px_1p5()
                                        .py_1()
                                        .rounded_sm()
                                        .bg(p.bg_raised)
                                        .text_size(px(11.0))
                                        .text_color(p.text_secondary)
                                        .whitespace_nowrap()
                                        .cursor_pointer()
                                        .child("Re-run")
                                        .on_click(move |_, _, cx| {
                                            let sid = sid_rerun.clone();
                                            let scid = script_id_rerun.clone();
                                            v_rerun.update(cx, |this, cx| {
                                                this.handle_inline_script_rerun(sid, scid, cx);
                                            });
                                        }),
                                )
                            })
                            .when(has_output, |el| {
                                el.child(
                                    div()
                                        .id(gpui::SharedString::from(format!(
                                            "inline-script-toggle-{run_id}"
                                        )))
                                        .px_1p5()
                                        .py_1()
                                        .rounded_sm()
                                        .bg(p.bg_raised)
                                        .text_size(px(11.0))
                                        .text_color(p.text_secondary)
                                        .whitespace_nowrap()
                                        .cursor_pointer()
                                        .child(if run.expanded { "Hide" } else { "Show" })
                                        .on_click(move |_, _, cx| {
                                            let sid = sid_toggle.clone();
                                            v_toggle.update(cx, |this, cx| {
                                                this.state
                                                    .scripts
                                                    .toggle_inline_run_expanded(&sid, run_id);
                                                this.sync_inline_script_chat_rows(false);
                                                cx.notify();
                                            });
                                        }),
                                )
                            })
                            .child(
                                div()
                                    .id(gpui::SharedString::from(format!(
                                        "inline-script-dismiss-{run_id}"
                                    )))
                                    .px_1p5()
                                    .py_1()
                                    .rounded_sm()
                                    .bg(p.bg_raised)
                                    .text_size(px(11.0))
                                    .text_color(p.text_muted)
                                    .whitespace_nowrap()
                                    .cursor_pointer()
                                    .child("×")
                                    .on_click(move |_, _, cx| {
                                        let sid = sid_dismiss.clone();
                                        v_dismiss.update(cx, |this, cx| {
                                            this.state.scripts.remove_inline_run(&sid, run_id);
                                            this.sync_inline_script_chat_rows(false);
                                            cx.notify();
                                        });
                                    }),
                            ),
                    ),
            );

        if run.expanded && has_output {
            let mut out = div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded_md()
                .bg(p.bg_raised);
            if let Some(err) = run.error.as_ref().filter(|e| !e.trim().is_empty()) {
                out = out.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.status_negative)
                        .child(err.clone()),
                );
            }
            if let Some(res) = run.result.as_ref() {
                if !res.stdout.trim().is_empty() {
                    out = out.child(
                        div()
                            .id(gpui::SharedString::from(format!(
                                "inline-script-stdout-{run_id}"
                            )))
                            .text_size(px(11.0))
                            .text_color(p.text_primary)
                            .max_h(px(160.0))
                            .overflow_y_scroll()
                            .child(res.stdout.clone()),
                    );
                }
                if !res.stderr.trim().is_empty() {
                    out = out.child(
                        div()
                            .id(gpui::SharedString::from(format!(
                                "inline-script-stderr-{run_id}"
                            )))
                            .text_size(px(11.0))
                            .text_color(p.status_negative)
                            .max_h(px(160.0))
                            .overflow_y_scroll()
                            .child(res.stderr.clone()),
                    );
                }
            }
            card = card.child(out);
        }

        card.into_any_element()
    }
}
