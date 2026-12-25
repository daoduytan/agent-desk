//! GPUI layout, actions, and background-executor wiring for the Desktop
//! `Features` screen (`ChatViewMode::Features`).

use agent_desk_core::acp::AgentModelInfo;
use agent_desk_core::coding_agents::INTEGRATED_CODING_AGENTS;
use agent_desk_core::feature::{
    CreateTaskInput, FeatureAdvanceMode, FeatureError, FeatureManager, FeatureStartMode,
    FeatureStatus, FeatureTask, FeatureTaskStatus, FeatureView, UpdateFeatureInput,
    UpdateTaskInput,
};
use agent_desk_core::models::AgentType;
use agent_desk_core::workflow::{
    CancelRunInput, CheckpointDecisionAction, CheckpointDecisionInput, ResumeRunAction,
    ResumeRunInput, WorkflowEngine, WorkflowError, WorkflowRetrySessionMode, WorkflowRunStatus,
};
use gpui::{
    Context, Div, ElementId, FontWeight, MouseButton, Rgba, SharedString, Stateful, Window, div,
    prelude::*, px,
};

use crate::feature_state::{
    FeatureBannerEntry, FeatureMenuState, FeatureProjectFilter, FeatureStatusFilter,
    active_checkpoint_review_task_id, can_edit_task_status_row, can_run_task_row,
    effective_task_editor_agent, feature_offline_banner_text, feature_pre_confirm_step,
    feature_status_label, feature_task_status_label, format_feature_error, format_model_label,
    format_progress_summary, swap_task_order, task_row_primary_run_label,
    top_bar_feature_indicators,
};
use crate::icons::{IconName, agent_logo, icon};
use crate::state::ChatViewMode;
use crate::theme::ThemeTokens;
use crate::ui_kit;
use crate::view::{AgentDeskView, now_epoch_ms};

const FEATURE_LIST_WIDTH_PX: f32 = 280.0;

#[derive(Clone, Copy)]
enum FeatureTone {
    Neutral,
    Positive,
    Amber,
    Negative,
    Accent,
}

fn feature_status_tone(status: FeatureStatus) -> FeatureTone {
    match status {
        FeatureStatus::WaitingConfirm | FeatureStatus::Paused | FeatureStatus::SpecReview => {
            FeatureTone::Amber
        }
        FeatureStatus::Running | FeatureStatus::Done => FeatureTone::Positive,
        FeatureStatus::PlanFailed => FeatureTone::Negative,
        FeatureStatus::Planning | FeatureStatus::Brainstorming => FeatureTone::Accent,
        FeatureStatus::Draft | FeatureStatus::Ready => FeatureTone::Neutral,
    }
}

fn task_status_tone(status: FeatureTaskStatus) -> FeatureTone {
    match status {
        FeatureTaskStatus::Review => FeatureTone::Amber,
        FeatureTaskStatus::Doing | FeatureTaskStatus::Done => FeatureTone::Positive,
        FeatureTaskStatus::Failed => FeatureTone::Negative,
        FeatureTaskStatus::Reopen => FeatureTone::Accent,
        FeatureTaskStatus::Draft | FeatureTaskStatus::Todo => FeatureTone::Neutral,
    }
}

fn tone_colors(tone: FeatureTone, p: &ThemeTokens) -> (Rgba, Rgba, Rgba) {
    match tone {
        FeatureTone::Positive => (
            p.status_positive_surface,
            p.status_positive_border,
            p.status_positive_ink,
        ),
        FeatureTone::Amber => (
            p.accent_amber_surface,
            p.accent_amber_border,
            p.accent_amber_ink,
        ),
        FeatureTone::Negative => (
            p.status_negative_surface,
            p.status_negative_border,
            p.status_negative_ink,
        ),
        FeatureTone::Accent => (
            Rgba {
                a: 0.14,
                ..p.accent_primary
            },
            Rgba {
                a: 0.40,
                ..p.accent_primary
            },
            p.accent_primary,
        ),
        FeatureTone::Neutral => (p.bg_raised, p.border_strong, p.text_secondary),
    }
}

fn status_badge(label: impl Into<SharedString>, tone: FeatureTone, p: &ThemeTokens) -> Div {
    let (bg, border, ink) = tone_colors(tone, p);
    div()
        .flex_shrink_0()
        .px(px(7.0))
        .py(px(2.0))
        .rounded_full()
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .child(label.into())
}

fn compact_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
    danger: bool,
    disabled: bool,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let (bg, hover_bg, border, ink) = if primary {
        (
            p.btn_primary_bg,
            p.btn_primary_hover,
            p.btn_primary_bg,
            p.btn_primary_ink,
        )
    } else if danger {
        (
            p.status_negative_surface,
            p.status_negative_surface,
            p.status_negative_border,
            p.status_negative_ink,
        )
    } else {
        (p.bg_raised, p.bg_hover, p.border_strong, p.text_secondary)
    };
    div()
        .id(id)
        .flex_shrink_0()
        .px(px(9.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .when(!disabled, |el| {
            el.cursor_pointer().hover(move |s| s.bg(hover_bg))
        })
        .when(disabled, |el| el.opacity(0.45))
        .child(label.into())
}

fn segment_chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    p: &ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_shrink_0()
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(5.0))
        .bg(if active {
            p.bg_card
        } else {
            Rgba {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }
        })
        .border_1()
        .border_color(if active {
            p.border_strong
        } else {
            Rgba {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }
        })
        .text_size(px(11.5))
        .font_weight(if active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(if active { p.text_primary } else { p.text_muted })
        .cursor_pointer()
        .hover(move |s| s.text_color(p.text_primary))
        .child(label.into())
}

fn progress_bar(percent: u8, tone: FeatureTone, p: &ThemeTokens) -> Div {
    let pct = f32::from(percent.min(100)) / 100.0;
    let fill = match tone {
        FeatureTone::Amber => p.accent_amber,
        FeatureTone::Negative => p.status_negative,
        FeatureTone::Accent => p.accent_primary,
        FeatureTone::Positive | FeatureTone::Neutral => p.status_positive,
    };
    div()
        .w_full()
        .h(px(3.0))
        .rounded_full()
        .bg(p.bg_hover)
        .overflow_hidden()
        .child(div().h_full().w(gpui::relative(pct)).bg(fill))
}

fn dropdown_trigger(
    id: impl Into<ElementId>,
    leading_icon: gpui::AnyElement,
    label: impl Into<SharedString>,
    open: bool,
    disabled: bool,
    p: &ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_shrink_0()
        .h(px(28.0))
        .px(px(9.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(if open {
            p.accent_primary
        } else {
            p.border_strong
        })
        .bg(if open { p.bg_hover } else { p.bg_raised })
        .flex()
        .items_center()
        .gap(px(6.0))
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text_primary)
        .when(!disabled, |el| {
            el.cursor_pointer().hover(move |s| s.bg(p.bg_hover))
        })
        .when(disabled, |el| el.opacity(0.45))
        .child(leading_icon)
        .child(div().max_w(px(190.0)).truncate().child(label.into()))
        .child(icon(IconName::ChevronDown, p.text_muted, px(12.0)))
}

fn picker_panel(id: impl Into<ElementId>, p: &ThemeTokens) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .max_h(px(240.0))
        .overflow_y_scroll()
        .p(px(4.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(p.border_strong)
        .bg(ui_kit::popover_menu_bg(p))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn picker_option_row(
    id: impl Into<ElementId>,
    leading: Option<gpui::AnyElement>,
    label: impl Into<SharedString>,
    sublabel: Option<String>,
    selected: bool,
    p: &ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(5.0))
        .bg(if selected {
            Rgba {
                a: 0.12,
                ..p.accent_primary
            }
        } else {
            Rgba {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }
        })
        .hover(move |s| s.bg(p.bg_hover))
        .cursor_pointer()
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
                .when_some(leading, |el, l| el.child(l))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(
                            div()
                                .text_size(px(12.0))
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
                                .truncate()
                                .child(label.into()),
                        )
                        .when_some(sublabel, |el, sub| {
                            el.child(
                                div()
                                    .text_size(px(10.5))
                                    .font_family("Menlo")
                                    .text_color(p.text_muted)
                                    .truncate()
                                    .child(sub),
                            )
                        }),
                ),
        )
        .when(selected, |el| {
            el.child(icon(IconName::Check, p.accent_primary, px(13.0)))
        })
}

fn task_menu_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    ic: IconName,
    danger: bool,
    disabled: bool,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let ink = if danger {
        p.status_negative_ink
    } else {
        p.text_primary
    };
    let icon_ink = if danger {
        p.status_negative_ink
    } else {
        p.text_secondary
    };
    div()
        .id(id)
        .w_full()
        .px(px(8.0))
        .py(px(5.0))
        .rounded(px(5.0))
        .flex()
        .items_center()
        .gap(px(7.0))
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .when(!disabled, |el| {
            el.cursor_pointer().hover(move |s| s.bg(p.bg_hover))
        })
        .when(disabled, |el| el.opacity(0.4))
        .child(icon(ic, icon_ink, px(13.0)))
        .child(label.into())
}

fn resolve_selected_model_label(model_id: &str, models: &[AgentModelInfo]) -> String {
    let trimmed = model_id.trim();
    if trimmed.is_empty() {
        return "Default model".to_string();
    }
    if let Some(found) = models.iter().find(|m| m.id == trimmed) {
        return format_model_label(&found.id, &found.name);
    }
    format_model_label(trimmed, "")
}

fn active_project_context(view: &AgentDeskView) -> (Option<String>, Option<String>) {
    let active_session = view.state.active_session();
    let active_path = active_session
        .map(|s| s.workspace_path.trim().to_string())
        .filter(|s| !s.is_empty());
    let active_name = view.state.selected_project.clone().or_else(|| {
        active_session
            .map(|s| s.project_name.trim().to_string())
            .filter(|s| !s.is_empty())
    });
    (active_path, active_name)
}

fn project_choices(view: &AgentDeskView) -> Vec<(String, String)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for proj in &view.state.snapshot.projects {
        let path = proj.path.trim().trim_end_matches('/').to_string();
        if path.is_empty() || !seen.insert(path.clone()) {
            continue;
        }
        let name = if proj.name.trim().is_empty() {
            path.rsplit('/').next().unwrap_or(&path).to_string()
        } else {
            proj.name.trim().to_string()
        };
        out.push((name, path));
    }
    for sess in &view.state.snapshot.sessions {
        let path = sess.workspace_path.trim().trim_end_matches('/').to_string();
        if path.is_empty() || !seen.insert(path.clone()) {
            continue;
        }
        let name = if sess.project_name.trim().is_empty() {
            path.rsplit('/').next().unwrap_or(&path).to_string()
        } else {
            sess.project_name.trim().to_string()
        };
        out.push((name, path));
    }
    out.sort_by_key(|a| a.0.to_lowercase());
    out
}

fn short_model_label(model_id: &str) -> String {
    format_model_label(model_id, "")
}

impl AgentDeskView {
    /// Refreshes feature views from `EmbeddedServerHandle::feature_manager()` on a background thread.
    pub(crate) fn refresh_features_from_manager(&mut self, cx: &mut Context<Self>) {
        self.feature_refresh_generation = self.feature_refresh_generation.saturating_add(1);
        let generation = self.feature_refresh_generation;

        let Some(fm) = self
            .server_handle
            .as_ref()
            .and_then(|h| h.feature_manager())
        else {
            self.state.features.set_offline_unavailable(true);
            cx.notify();
            return;
        };

        self.state.features.set_offline_unavailable(false);
        self.state.features.loading = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { fm.list_views(None) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if generation != view.feature_refresh_generation {
                    return;
                }
                view.state.features.loading = false;
                match result {
                    Ok(views) => {
                        view.state.features.set_features(views);
                        view.sync_feature_checkpoint_note_input(cx);
                        view.refresh_spotlight_if_open();
                    }
                    Err(err) => {
                        view.state.features.action_error = Some(format_feature_error(&err));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_checkpoint_note(&mut self, cx: &mut Context<Self>) {
        self.state.features.checkpoint_note.clear();
        self.feat_checkpoint_note_input
            .update(cx, |input, cx| input.restore_text(String::new(), cx));
    }

    fn sync_feature_checkpoint_note_input(&mut self, cx: &mut Context<Self>) {
        let current_key = self.state.features.selected_feature().and_then(|v| {
            active_checkpoint_review_task_id(v).map(|tid| format!("{}:{tid}", v.feature.id))
        });
        if self.state.features.checkpoint_note_feature_id != current_key {
            self.state.features.checkpoint_note_feature_id = current_key;
            self.clear_checkpoint_note(cx);
        }
    }

    pub(crate) fn handle_open_features(
        &mut self,
        feature_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.open_features(feature_id);
        self.sync_feature_checkpoint_note_input(cx);
        self.sync_composer_state(cx);
        self.handle_voice_target_changed(cx);
        self.refresh_features_from_manager(cx);
        window.focus(&self.focus_handle);
        cx.notify();
    }

    fn handle_open_feature_session(
        &mut self,
        session_id: &str,
        open_diff: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sid = session_id.trim().to_string();
        if sid.is_empty() {
            return;
        }
        self.state.select_session_from_spotlight(&sid);
        if open_diff {
            self.state.set_chat_view_mode(ChatViewMode::Diff);
            self.sync_diff_list(true);
            self.request_diff_summary_load(sid, false, cx);
        } else {
            self.ensure_active_session_messages();
            self.sync_chat_list_reset();
        }
        self.sync_composer_state(cx);
        self.handle_voice_target_changed(cx);
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn run_feature_manager_action<F, S>(
        &mut self,
        action: F,
        on_success: S,
        cx: &mut Context<Self>,
    ) where
        F: FnOnce(&FeatureManager, i64) -> Result<Option<String>, FeatureError> + Send + 'static,
        S: FnOnce(&mut Self, Option<String>, &mut Context<Self>) + 'static,
    {
        let Some(fm) = self
            .server_handle
            .as_ref()
            .and_then(|h| h.feature_manager())
        else {
            self.state.features.set_offline_unavailable(true);
            self.state.features.action_error = Some(feature_offline_banner_text().to_string());
            cx.notify();
            return;
        };

        self.state.features.set_offline_unavailable(false);
        self.state.features.action_pending = true;
        self.state.features.action_error = None;
        self.feature_refresh_generation = self.feature_refresh_generation.saturating_add(1);
        let now_ms = now_epoch_ms();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let selected_id = action(&fm, now_ms)?;
                    let views = fm.list_views(None)?;
                    Ok::<_, FeatureError>((selected_id, views))
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.features.action_pending = false;
                view.feature_refresh_generation = view.feature_refresh_generation.saturating_add(1);
                match result {
                    Ok((selected_id, views)) => {
                        view.state.features.set_features(views);
                        if let Some(ref fid) = selected_id {
                            view.state.features.selected_feature_id = Some(fid.clone());
                        }
                        view.sync_feature_checkpoint_note_input(cx);
                        view.refresh_spotlight_if_open();
                        on_success(view, selected_id, cx);
                    }
                    Err(err) => {
                        view.state.features.action_error = Some(format_feature_error(&err));
                        view.refresh_features_from_manager(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_feature_workflow_action<F, S>(
        &mut self,
        action: F,
        on_success: S,
        cx: &mut Context<Self>,
    ) where
        F: FnOnce(&WorkflowEngine, i64) -> Result<(), WorkflowError> + Send + 'static,
        S: FnOnce(&mut Self, &mut Context<Self>) + 'static,
    {
        let Some(handle) = self.server_handle.as_ref() else {
            self.state.features.set_offline_unavailable(true);
            self.state.features.action_error = Some(feature_offline_banner_text().to_string());
            cx.notify();
            return;
        };
        let Some(fm) = handle.feature_manager() else {
            self.state.features.set_offline_unavailable(true);
            self.state.features.action_error = Some(feature_offline_banner_text().to_string());
            cx.notify();
            return;
        };
        let engine = handle.workflow_engine();

        self.state.features.set_offline_unavailable(false);
        self.state.features.action_pending = true;
        self.state.features.action_error = None;
        self.feature_refresh_generation = self.feature_refresh_generation.saturating_add(1);
        let now_ms = now_epoch_ms();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    action(&engine, now_ms).map_err(FeatureError::from)?;
                    fm.list_views(None)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.features.action_pending = false;
                view.feature_refresh_generation = view.feature_refresh_generation.saturating_add(1);
                match result {
                    Ok(views) => {
                        view.state.features.set_features(views);
                        view.sync_feature_checkpoint_note_input(cx);
                        view.refresh_spotlight_if_open();
                        on_success(view, cx);
                    }
                    Err(err) => {
                        view.state.features.action_error = Some(format_feature_error(&err));
                        view.refresh_features_from_manager(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_new_feature_panel(&mut self, cx: &mut Context<Self>) {
        let (active_path, active_name) = active_project_context(self);
        let choices = project_choices(self);
        let (project_name, workspace_path) = match (active_name, active_path) {
            (Some(name), Some(path)) => (name, path),
            (_, Some(path)) => {
                let name = path.rsplit('/').next().unwrap_or(&path).to_string();
                (name, path)
            }
            _ => choices.into_iter().next().unwrap_or_default(),
        };
        let default_agent = self.state.active_composer_agent_type();
        self.state.features.open_new_draft(
            workspace_path,
            project_name,
            default_agent,
            String::new(),
        );
        self.feat_title_input
            .update(cx, |input, cx| input.restore_text(String::new(), cx));
        self.feat_req_input
            .update(cx, |input, cx| input.restore_text(String::new(), cx));
        cx.notify();
    }

    fn submit_new_feature_with_mode(&mut self, cx: &mut Context<Self>) {
        self.state.features.new_draft.title = self.feat_title_input.read(cx).content().to_string();
        self.state.features.new_draft.requirement =
            self.feat_req_input.read(cx).content().to_string();
        let input = match self.state.features.new_draft.build_create_input_with_mode() {
            Ok(inp) => inp,
            Err(msg) => {
                self.state.features.action_error = Some(msg);
                cx.notify();
                return;
            }
        };
        self.run_feature_manager_action(
            move |fm, now_ms| fm.create_feature(input, now_ms).map(|v| Some(v.feature.id)),
            |view, _id, cx| {
                view.state.features.new_modal_open = false;
                view.state.features.requirement_expanded = true;
                view.feat_title_input
                    .update(cx, |input, cx| input.restore_text(String::new(), cx));
                view.feat_req_input
                    .update(cx, |input, cx| input.restore_text(String::new(), cx));
            },
            cx,
        );
    }

    fn submit_new_feature(&mut self, auto_plan: bool, cx: &mut Context<Self>) {
        self.state.features.new_draft.title = self.feat_title_input.read(cx).content().to_string();
        self.state.features.new_draft.requirement =
            self.feat_req_input.read(cx).content().to_string();
        let input = match self.state.features.new_draft.build_create_input(auto_plan) {
            Ok(inp) => inp,
            Err(msg) => {
                self.state.features.action_error = Some(msg);
                cx.notify();
                return;
            }
        };
        self.run_feature_manager_action(
            move |fm, now_ms| fm.create_feature(input, now_ms).map(|v| Some(v.feature.id)),
            |view, _id, cx| {
                view.state.features.new_modal_open = false;
                view.state.features.requirement_expanded = true;
                view.feat_title_input
                    .update(cx, |input, cx| input.restore_text(String::new(), cx));
                view.feat_req_input
                    .update(cx, |input, cx| input.restore_text(String::new(), cx));
            },
            cx,
        );
    }

    fn open_task_editor_for_new(&mut self, feature_id: String, cx: &mut Context<Self>) {
        self.state.features.open_new_task(feature_id);
        self.feat_task_title_input
            .update(cx, |input, cx| input.restore_text(String::new(), cx));
        self.feat_task_desc_input
            .update(cx, |input, cx| input.restore_text(String::new(), cx));
        cx.notify();
    }

    fn open_task_editor_for_edit(
        &mut self,
        feature_id: String,
        task: &FeatureTask,
        cx: &mut Context<Self>,
    ) {
        self.state.features.open_edit_task(feature_id, task);
        let title = task.title.clone();
        let desc = task.description.clone();
        self.feat_task_title_input
            .update(cx, |input, cx| input.restore_text(title, cx));
        self.feat_task_desc_input
            .update(cx, |input, cx| input.restore_text(desc, cx));
        cx.notify();
    }

    fn submit_task_editor(&mut self, cx: &mut Context<Self>) {
        let title = self.feat_task_title_input.read(cx).content().to_string();
        let desc = self.feat_task_desc_input.read(cx).content().to_string();
        let Some(ref mut draft) = self.state.features.task_editor else {
            return;
        };
        draft.title = title;
        draft.description = desc;
        if let Err(msg) = draft.validate() {
            self.state.features.action_error = Some(msg);
            cx.notify();
            return;
        }
        let feature_id = draft.feature_id.clone();
        let task_id = draft.task_id.clone();
        let title = draft.title.clone();
        let description = draft.description.clone();
        let agent_type = draft.agent_type.clone();
        let model = draft.model.clone();

        self.run_feature_manager_action(
            move |fm, now_ms| {
                if let Some(tid) = task_id {
                    fm.update_task(
                        &feature_id,
                        &tid,
                        UpdateTaskInput {
                            title: Some(title),
                            description: Some(description),
                            agent_type: Some(agent_type),
                            model: Some(model),
                            ..Default::default()
                        },
                        now_ms,
                    )?;
                } else {
                    fm.add_task(
                        &feature_id,
                        CreateTaskInput {
                            title,
                            description,
                            agent_type,
                            model,
                            ..Default::default()
                        },
                        now_ms,
                    )?;
                }
                Ok(Some(feature_id))
            },
            |view, _id, cx| {
                view.state.features.close_task_editor();
                view.feat_task_title_input
                    .update(cx, |input, cx| input.restore_text(String::new(), cx));
                view.feat_task_desc_input
                    .update(cx, |input, cx| input.restore_text(String::new(), cx));
            },
            cx,
        );
    }

    fn handle_feature_confirm_next(
        &mut self,
        feature_id: String,
        task_id: String,
        active_run_id: String,
        is_checkpoint_task: bool,
        cx: &mut Context<Self>,
    ) {
        if is_checkpoint_task && !active_run_id.trim().is_empty() {
            let note = self
                .feat_checkpoint_note_input
                .read(cx)
                .content()
                .to_string();
            let fid = feature_id.clone();
            self.run_feature_manager_action(
                move |fm, now_ms| {
                    fm.decide_checkpoint(
                        &active_run_id,
                        CheckpointDecisionInput {
                            action: CheckpointDecisionAction::Continue,
                            target_step_index: None,
                            retry_session_mode: None,
                            note,
                        },
                        now_ms,
                    )
                    .map_err(FeatureError::from)
                    .map(|_| Some(fid))
                },
                |view, _, cx| {
                    view.clear_checkpoint_note(cx);
                },
                cx,
            );
        } else {
            self.run_feature_manager_action(
                move |fm, now_ms| {
                    fm.update_task(
                        &feature_id,
                        &task_id,
                        UpdateTaskInput {
                            status: Some(FeatureTaskStatus::Done),
                            ..Default::default()
                        },
                        now_ms,
                    )
                    .map(|v| Some(v.feature.id))
                },
                |view, _, cx| {
                    view.clear_checkpoint_note(cx);
                },
                cx,
            );
        }
    }

    fn handle_feature_retry_task(
        &mut self,
        feature_id: String,
        task_id: String,
        active_run_id: String,
        is_checkpoint_task: bool,
        mode: WorkflowRetrySessionMode,
        cx: &mut Context<Self>,
    ) {
        if is_checkpoint_task && !active_run_id.trim().is_empty() {
            let note = self
                .feat_checkpoint_note_input
                .read(cx)
                .content()
                .to_string();
            self.run_feature_workflow_action(
                move |engine, now_ms| {
                    engine
                        .decide_checkpoint(
                            &active_run_id,
                            CheckpointDecisionInput {
                                action: CheckpointDecisionAction::Retry,
                                target_step_index: None,
                                retry_session_mode: Some(mode),
                                note,
                            },
                            now_ms,
                        )
                        .map(|_| ())
                },
                |view, cx| {
                    view.clear_checkpoint_note(cx);
                },
                cx,
            );
        } else {
            self.run_feature_manager_action(
                move |fm, now_ms| {
                    fm.run_task(&feature_id, &task_id, None, now_ms)
                        .map(|v| Some(v.feature.id))
                },
                |view, _, cx| {
                    view.clear_checkpoint_note(cx);
                },
                cx,
            );
        }
    }

    /// Renders Column 3 when [`ChatViewMode::Features`] is active.
    pub(crate) fn render_features_view(&self, _now_ms: i64, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let ui = &self.state.features;
        let (active_path, active_name) = active_project_context(self);
        let filtered = ui.filtered_features(active_path.as_deref(), active_name.as_deref());
        let active_banners = ui.active_banners();
        let active_count = top_bar_feature_indicators(&ui.features).active_count;

        let header = self.render_features_header(active_count, p, cx);
        let toolbar = self.render_features_toolbar(filtered.len(), active_name.as_deref(), p, cx);

        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(p.bg_session_detail)
            .text_color(p.text_primary)
            .overflow_hidden()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.state.features.open_menu != FeatureMenuState::None {
                        this.state.features.close_menu();
                        cx.notify();
                    }
                }),
            )
            .child(header);

        if ui.offline_unavailable {
            root = root.child(
                div()
                    .mx(px(16.0))
                    .mt(px(10.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.accent_amber_border)
                    .bg(p.accent_amber_surface)
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(12.0))
                    .text_color(p.accent_amber_ink)
                    .child(icon(IconName::AlertTriangle, p.accent_amber_ink, px(14.0)))
                    .child(feature_offline_banner_text()),
            );
        }

        if let Some(ref err) = ui.action_error {
            root = root.child(
                div()
                    .mx(px(16.0))
                    .mt(px(8.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .text_size(px(12.0))
                    .text_color(p.status_negative_ink)
                    .child(div().flex_1().min_w(px(0.0)).child(err.clone()))
                    .child(
                        ui_kit::with_tooltip(
                            ui_kit::icon_button(
                                "feat-dismiss-error-btn",
                                IconName::X,
                                px(22.0),
                                px(13.0),
                                false,
                                p,
                            ),
                            "Dismiss error",
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.features.action_error = None;
                            cx.notify();
                        })),
                    ),
            );
        }

        if !active_banners.is_empty() {
            root = root.child(self.render_active_feature_banner(&active_banners, p, cx));
        }

        root = root.child(toolbar);

        if ui.new_modal_open {
            root = root.child(self.render_new_feature_panel(p, cx));
        }

        let master_list = self.render_feature_master_list(&filtered, p, cx);
        let detail_pane = self.render_feature_detail_pane(p, cx);

        root.child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .flex()
                .flex_row()
                .child(master_list)
                .child(detail_pane),
        )
    }

    fn render_features_header(
        &self,
        active_count: usize,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let ui = &self.state.features;
        let subtitle = if ui.offline_unavailable {
            "Local server offline · read-only".to_string()
        } else {
            format!("{} features · {} active", ui.features.len(), active_count)
        };

        let mut left = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .gap(px(10.0));
        if self.state.selected_session_id.is_some() {
            left = left.child(
                compact_button("feat-back-to-chat-btn", "← Chat", false, false, false, p).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
                    }),
                ),
            );
        }
        left = left.child(
            div()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .min_w(px(0.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(icon(IconName::Layers, p.text_secondary, px(15.0)))
                        .child(
                            div()
                                .text_size(px(14.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child("Features"),
                        )
                        .when(active_count > 0, |el| {
                            el.child(status_badge(
                                format!("{active_count} active"),
                                FeatureTone::Positive,
                                p,
                            ))
                        }),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(p.text_muted)
                        .truncate()
                        .child(subtitle),
                ),
        );

        let right = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .flex_shrink_0()
            .child(
                ui_kit::with_tooltip(
                    ui_kit::icon_button(
                        "feat-refresh-btn",
                        IconName::RefreshCw,
                        px(28.0),
                        px(14.0),
                        false,
                        p,
                    ),
                    "Refresh features",
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.refresh_features_from_manager(cx);
                })),
            )
            .child(
                compact_button(
                    "feat-new-btn",
                    "+ New Feature",
                    true,
                    false,
                    ui.offline_unavailable,
                    p,
                )
                .when(!ui.offline_unavailable, |btn| {
                    btn.on_click(cx.listener(|this, _, _, cx| {
                        if this.state.features.new_modal_open {
                            this.state.features.new_modal_open = false;
                            cx.notify();
                        } else {
                            this.open_new_feature_panel(cx);
                        }
                    }))
                }),
            );

        div()
            .px(px(16.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(p.bg_deep)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(left)
            .child(right)
    }

    fn render_active_feature_banner(
        &self,
        banners: &[FeatureBannerEntry],
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut strip = div()
            .mx(px(16.0))
            .mt(px(10.0))
            .flex()
            .flex_col()
            .gap(px(6.0));
        let disabled =
            self.state.features.action_pending || self.state.features.offline_unavailable;

        for entry in banners.iter().take(3) {
            let tone = feature_status_tone(entry.status);
            let (_, border, _) = tone_colors(tone, p);
            let fid = entry.feature_id.clone();
            let fid_jump = entry.feature_id.clone();
            let task_text = entry
                .current_task_title
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("Preparing next task");
            let progress_text =
                format_progress_summary(entry.done_tasks, entry.total_tasks, entry.percent);

            let mut actions = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
            if entry.can_confirm {
                let confirm_fid = fid.clone();
                actions = actions.child(
                    compact_button(
                        gpui::ElementId::Name(format!("feat-banner-confirm-{fid}").into()),
                        "Confirm",
                        true,
                        false,
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.features.selected_feature_id = Some(confirm_fid.clone());
                        this.sync_feature_checkpoint_note_input(cx);
                        cx.notify();
                    })),
                );
            }
            if let Some(ref sid) = entry.latest_session_id {
                let sid_open = sid.clone();
                actions = actions.child(
                    compact_button(
                        gpui::ElementId::Name(format!("feat-banner-chat-{fid}").into()),
                        "Open Chat",
                        false,
                        false,
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.handle_open_feature_session(&sid_open, false, window, cx);
                    })),
                );
            }
            if entry.can_pause {
                let run_id = entry.active_run_id.clone();
                actions = actions.child(
                    compact_button(
                        gpui::ElementId::Name(format!("feat-banner-pause-{fid}").into()),
                        "Pause",
                        false,
                        false,
                        disabled,
                        p,
                    )
                    .when(!disabled, |btn| {
                        btn.on_click(cx.listener(move |this, _, _, cx| {
                            let rid = run_id.clone();
                            this.run_feature_workflow_action(
                                move |engine, now_ms| engine.pause_run(&rid, now_ms).map(|_| ()),
                                |_, _| {},
                                cx,
                            );
                        }))
                    }),
                );
            } else if entry.can_resume {
                let run_id = entry.active_run_id.clone();
                actions = actions.child(
                    compact_button(
                        gpui::ElementId::Name(format!("feat-banner-resume-{fid}").into()),
                        "Resume",
                        false,
                        false,
                        disabled,
                        p,
                    )
                    .when(!disabled, |btn| {
                        btn.on_click(cx.listener(move |this, _, _, cx| {
                            let rid = run_id.clone();
                            this.run_feature_workflow_action(
                                move |engine, now_ms| {
                                    engine
                                        .resume_run(
                                            &rid,
                                            ResumeRunInput {
                                                action: ResumeRunAction::Retry,
                                                retry_session_mode: Some(
                                                    WorkflowRetrySessionMode::Reuse,
                                                ),
                                                note: String::new(),
                                            },
                                            now_ms,
                                        )
                                        .map(|_| ())
                                },
                                |_, _| {},
                                cx,
                            );
                        }))
                    }),
                );
            }

            strip = strip.child(
                div()
                    .id(gpui::ElementId::Name(format!("feat-banner-{fid}").into()))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(border)
                    .bg(p.bg_card)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.features.selected_feature_id = Some(fid_jump.clone());
                        this.sync_feature_checkpoint_note_input(cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .min_w(px(0.0))
                                    .child(status_badge(
                                        feature_status_label(entry.status),
                                        tone,
                                        p,
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text_primary)
                                            .truncate()
                                            .child(entry.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(p.text_muted)
                                            .truncate()
                                            .child(format!("• {task_text} • {progress_text}")),
                                    ),
                            )
                            .child(progress_bar(entry.percent, tone, p)),
                    )
                    .child(actions),
            );
        }
        strip
    }

    fn render_features_toolbar(
        &self,
        visible_count: usize,
        active_project_name: Option<&str>,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let ui = &self.state.features;
        let current_label = match active_project_name {
            Some(name) if !name.trim().is_empty() => format!("Current ({name})"),
            _ => FeatureProjectFilter::CurrentProject.label().to_string(),
        };

        let project_group = div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .p(px(2.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .child(
                segment_chip(
                    "feat-filter-proj-all",
                    FeatureProjectFilter::AllProjects.label(),
                    ui.project_filter == FeatureProjectFilter::AllProjects,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.features.project_filter = FeatureProjectFilter::AllProjects;
                    cx.notify();
                })),
            )
            .child(
                segment_chip(
                    "feat-filter-proj-current",
                    current_label,
                    ui.project_filter == FeatureProjectFilter::CurrentProject,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.state.features.project_filter = FeatureProjectFilter::CurrentProject;
                    cx.notify();
                })),
            );

        let mut status_group = div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .p(px(2.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised);
        for filter in FeatureStatusFilter::ALL {
            let active = ui.status_filter == filter;
            status_group = status_group.child(
                segment_chip(
                    gpui::ElementId::Name(format!("feat-filter-status-{}", filter.label()).into()),
                    filter.label(),
                    active,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.features.status_filter = filter;
                    cx.notify();
                })),
            );
        }

        div()
            .px(px(16.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(project_group)
                    .child(status_group),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .child(format!("{visible_count} shown")),
            )
    }

    fn render_agent_picker_menu<F>(
        &self,
        id_prefix: &'static str,
        include_inherit: bool,
        selected_agent: Option<&AgentType>,
        p: &ThemeTokens,
        on_select: F,
        cx: &mut Context<Self>,
    ) -> Stateful<Div>
    where
        F: Fn(&mut Self, Option<AgentType>, &mut Context<Self>) + Clone + 'static,
    {
        let mut panel = picker_panel(
            gpui::ElementId::Name(format!("{id_prefix}-panel").into()),
            p,
        );
        if include_inherit {
            let cb = on_select.clone();
            panel = panel.child(
                picker_option_row(
                    gpui::ElementId::Name(format!("{id_prefix}-inherit").into()),
                    Some(icon(IconName::Layers, p.text_muted, px(13.0)).into_any_element()),
                    "Inherit from feature",
                    None,
                    selected_agent.is_none(),
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    cb(this, None, cx);
                    this.state.features.close_menu();
                    cx.notify();
                })),
            );
        }

        for (idx, agent) in INTEGRATED_CODING_AGENTS.iter().enumerate() {
            let selected = selected_agent == Some(agent);
            let next_agent = agent.clone();
            let cb = on_select.clone();
            panel = panel.child(
                picker_option_row(
                    gpui::ElementId::Name(format!("{id_prefix}-{idx}").into()),
                    Some(agent_logo(agent, p.text_secondary, px(13.0)).into_any_element()),
                    agent.display_name(),
                    None,
                    selected,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    cb(this, Some(next_agent.clone()), cx);
                    this.state.features.close_menu();
                    cx.notify();
                })),
            );
        }
        panel
    }

    fn render_model_picker_menu<F>(
        &self,
        id_prefix: &'static str,
        agent: &AgentType,
        selected_model: &str,
        p: &ThemeTokens,
        on_select: F,
        cx: &mut Context<Self>,
    ) -> Stateful<Div>
    where
        F: Fn(&mut Self, String, &mut Context<Self>) + Clone + 'static,
    {
        let models = self.state.models_for_agent(agent);
        let selected_trimmed = selected_model.trim();
        let cb_default = on_select.clone();
        let mut panel = picker_panel(
            gpui::ElementId::Name(format!("{id_prefix}-panel").into()),
            p,
        )
        .child(
            picker_option_row(
                gpui::ElementId::Name(format!("{id_prefix}-default").into()),
                Some(icon(IconName::Cpu, p.text_muted, px(13.0)).into_any_element()),
                "Default model",
                Some("Use agent default".to_string()),
                selected_trimmed.is_empty(),
                p,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                cb_default(this, String::new(), cx);
                this.state.features.close_menu();
                cx.notify();
            })),
        );

        if models.is_empty() {
            let refresh_agent = agent.clone();
            panel = panel.child(
                div()
                    .px(px(8.0))
                    .py(px(8.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.text_muted)
                            .child(format!("No models loaded for {}", agent.display_name())),
                    )
                    .child(
                        compact_button(
                            gpui::ElementId::Name(format!("{id_prefix}-refresh").into()),
                            "Refresh",
                            false,
                            false,
                            false,
                            p,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.handle_refresh_models_for_agent(refresh_agent.clone(), cx);
                        })),
                    ),
            );
            return panel;
        }

        for (idx, m) in models.iter().enumerate() {
            let mid = m.id.clone();
            let label = format_model_label(&m.id, &m.name);
            let sublabel = if label != m.id {
                Some(m.id.clone())
            } else {
                None
            };
            let selected = selected_trimmed == mid;
            let cb = on_select.clone();
            panel = panel.child(
                picker_option_row(
                    gpui::ElementId::Name(format!("{id_prefix}-{idx}").into()),
                    None,
                    label,
                    sublabel,
                    selected,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    cb(this, mid.clone(), cx);
                    this.state.features.close_menu();
                    cx.notify();
                })),
            );
        }
        panel
    }

    fn render_new_feature_panel(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Stateful<Div> {
        let draft = &self.state.features.new_draft;
        let disabled =
            self.state.features.action_pending || self.state.features.offline_unavailable;
        let projects = project_choices(self);
        let models = self.state.models_for_agent(&draft.default_agent);
        let open_menu = &self.state.features.open_menu;
        let agent_menu_open = *open_menu == FeatureMenuState::NewAgentPicker;
        let model_menu_open = *open_menu == FeatureMenuState::NewModelPicker;

        let mut project_row = div().flex().flex_wrap().items_center().gap(px(5.0));
        for (idx, (name, path)) in projects.into_iter().take(8).enumerate() {
            let selected = draft.workspace_path == path;
            let p_name = name.clone();
            let p_path = path.clone();
            project_row = project_row.child(
                segment_chip(
                    gpui::ElementId::named_usize("feat-new-project", idx),
                    name,
                    selected,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.features.new_draft.project_name = p_name.clone();
                    this.state.features.new_draft.workspace_path = p_path.clone();
                    cx.notify();
                })),
            );
        }

        let model_label = resolve_selected_model_label(&draft.default_model, models);
        let agent_trigger = dropdown_trigger(
            "feat-new-agent-trigger",
            agent_logo(&draft.default_agent, p.text_secondary, px(13.0)).into_any_element(),
            draft.default_agent.display_name().to_string(),
            agent_menu_open,
            disabled,
            p,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!disabled, |el| {
            el.on_click(cx.listener(|this, _, _, cx| {
                this.state
                    .features
                    .toggle_menu(FeatureMenuState::NewAgentPicker);
                cx.notify();
            }))
        });

        let model_trigger = dropdown_trigger(
            "feat-new-model-trigger",
            icon(IconName::Cpu, p.text_muted, px(13.0)).into_any_element(),
            model_label,
            model_menu_open,
            disabled,
            p,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!disabled, |el| {
            el.on_click(cx.listener(|this, _, _, cx| {
                this.state
                    .features
                    .toggle_menu(FeatureMenuState::NewModelPicker);
                cx.notify();
            }))
        });

        div()
            .id("feat-new-panel")
            .mx(px(16.0))
            .mt(px(10.0))
            .max_h(px(520.0))
            .overflow_y_scroll()
            .p(px(14.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(10.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("New Feature"),
                    )
                    .child(
                        ui_kit::with_tooltip(
                            ui_kit::icon_button(
                                "feat-new-close-btn",
                                IconName::X,
                                px(24.0),
                                px(14.0),
                                false,
                                p,
                            ),
                            "Close",
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.features.new_modal_open = false;
                            this.state.features.close_menu();
                            cx.notify();
                        })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child("Title (optional — AI can name it during planning)"),
                    )
                    .child(self.feat_title_input.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child("Requirement"),
                    )
                    .child(self.feat_req_input.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child("Project Workspace"),
                    )
                    .child(project_row),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(p.text_muted)
                                    .child("Agent"),
                            )
                            .child(agent_trigger),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(p.text_muted)
                                    .child("Model"),
                            )
                            .child(model_trigger),
                    ),
            )
            .when(agent_menu_open, |el| {
                el.child(self.render_agent_picker_menu(
                    "feat-new-agent-opt",
                    false,
                    Some(&draft.default_agent),
                    p,
                    |this, picked, _cx| {
                        if let Some(agent) = picked {
                            this.state.features.new_draft.default_agent = agent;
                            this.state.features.new_draft.default_model.clear();
                        }
                    },
                    cx,
                ))
            })
            .when(model_menu_open, |el| {
                el.child(self.render_model_picker_menu(
                    "feat-new-model-opt",
                    &draft.default_agent,
                    &draft.default_model,
                    p,
                    |this, model_id, _cx| {
                        this.state.features.new_draft.default_model = model_id;
                    },
                    cx,
                ))
            })
            .child(
                div()
                    .pt(px(4.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(14.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(p.text_muted)
                                            .child("Start:"),
                                    )
                                    .child(
                                        segment_chip(
                                            "feat-new-start-brainstorm",
                                            "Brainstorm",
                                            draft.start_mode == FeatureStartMode::Brainstorm,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.state.features.new_draft.start_mode =
                                                    FeatureStartMode::Brainstorm;
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        segment_chip(
                                            "feat-new-start-quick",
                                            "Quick Plan",
                                            draft.start_mode == FeatureStartMode::QuickPlan,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.state.features.new_draft.start_mode =
                                                    FeatureStartMode::QuickPlan;
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        segment_chip(
                                            "feat-new-start-manual",
                                            "Manual",
                                            draft.start_mode == FeatureStartMode::Manual,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.state.features.new_draft.start_mode =
                                                    FeatureStartMode::Manual;
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(p.text_muted)
                                            .child("Advance:"),
                                    )
                                    .child(
                                        segment_chip(
                                            "feat-new-mode-confirm",
                                            "Confirm",
                                            draft.advance_mode == FeatureAdvanceMode::Confirm,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.state.features.new_draft.advance_mode =
                                                    FeatureAdvanceMode::Confirm;
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        segment_chip(
                                            "feat-new-mode-auto",
                                            "Auto",
                                            draft.advance_mode == FeatureAdvanceMode::Auto,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.state.features.new_draft.advance_mode =
                                                    FeatureAdvanceMode::Auto;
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
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(p.text_muted)
                                            .child("Auto-Approve"),
                                    )
                                    .child(
                                        ui_kit::toggle_switch(
                                            "feat-new-auto-approve",
                                            draft.auto_approve,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.state.features.new_draft.auto_approve =
                                                    !this.state.features.new_draft.auto_approve;
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                compact_button(
                                    "feat-new-cancel-btn",
                                    "Cancel",
                                    false,
                                    false,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.state.features.new_modal_open = false;
                                        this.state.features.close_menu();
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                compact_button(
                                    "feat-new-draft-btn",
                                    "Create Draft",
                                    false,
                                    false,
                                    disabled,
                                    p,
                                )
                                .when(!disabled, |btn| {
                                    btn.on_click(cx.listener(|this, _, _, cx| {
                                        this.submit_new_feature(false, cx);
                                    }))
                                }),
                            )
                            .child(
                                compact_button(
                                    "feat-new-analyze-btn",
                                    match draft.start_mode {
                                        FeatureStartMode::Brainstorm => "Start Brainstorm",
                                        FeatureStartMode::QuickPlan => "Create & Analyze",
                                        FeatureStartMode::Manual => "Create Feature",
                                    },
                                    true,
                                    false,
                                    disabled,
                                    p,
                                )
                                .when(!disabled, |btn| {
                                    btn.on_click(cx.listener(|this, _, _, cx| {
                                        this.submit_new_feature_with_mode(cx);
                                    }))
                                }),
                            ),
                    ),
            )
    }

    fn render_feature_master_list(
        &self,
        filtered: &[&FeatureView],
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let selected_id = self.state.features.selected_feature_id.as_deref();
        let mut list = div()
            .id("feat-master-scroll")
            .w(px(FEATURE_LIST_WIDTH_PX))
            .flex_shrink_0()
            .h_full()
            .border_r_1()
            .border_color(p.border_hairline)
            .bg(p.bg_session_list)
            .overflow_y_scroll()
            .track_scroll(&self.feat_list_scroll)
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(6.0));

        if filtered.is_empty() {
            list = list.child(
                div()
                    .p(px(14.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("No features match the current filters."),
            );
            return list;
        }

        for view in filtered {
            let fid = view.feature.id.clone();
            let selected = selected_id == Some(fid.as_str());
            let tone = feature_status_tone(view.progress.status);
            let progress_text = format_progress_summary(
                view.progress.done_tasks,
                view.progress.total_tasks,
                view.progress.percent,
            );
            let project_label = if view.feature.project_name.trim().is_empty() {
                "Unknown project".to_string()
            } else {
                view.feature.project_name.trim().to_string()
            };

            let subtitle = view
                .progress
                .current_task_title
                .as_deref()
                .filter(|s| !s.is_empty() && view.progress.status.is_active())
                .map(|t| format!("Current: {t}"))
                .unwrap_or(project_label.clone());

            list = list.child(
                div()
                    .id(gpui::ElementId::Name(format!("feat-card-{fid}").into()))
                    .px(px(11.0))
                    .py(px(9.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(if selected {
                        p.accent_primary
                    } else {
                        Rgba {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 0.0,
                        }
                    })
                    .bg(if selected {
                        p.bg_card
                    } else {
                        Rgba {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 0.0,
                        }
                    })
                    .hover(move |s| s.bg(p.bg_card))
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.features.selected_feature_id = Some(fid.clone());
                        this.state.features.pending_delete_feature_id = None;
                        this.state.features.close_task_editor();
                        this.state.features.close_menu();
                        this.sync_feature_checkpoint_note_input(cx);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(12.5))
                                    .font_weight(if selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(if selected {
                                        p.text_primary
                                    } else {
                                        p.text_secondary
                                    })
                                    .truncate()
                                    .child(view.feature.title.clone()),
                            )
                            .child(status_badge(
                                feature_status_label(view.progress.status),
                                tone,
                                p,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child(div().flex_1().min_w(px(0.0)).truncate().child(subtitle))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family("Menlo")
                                    .text_size(px(10.5))
                                    .child(progress_text),
                            ),
                    )
                    .child(progress_bar(view.progress.percent, tone, p)),
            );
        }

        list
    }

    fn render_feature_detail_pane(
        &self,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let Some(view) = self.state.features.selected_feature() else {
            return div()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .p(px(24.0))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .max_w(px(360.0))
                        .p(px(20.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_card)
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .items_center()
                        .child(icon(IconName::Layers, p.text_muted, px(22.0)))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child("Select or create a Feature"),
                        )
                        .child(div().text_size(px(12.0)).text_color(p.text_muted).child(
                            "Break requirements into ordered tasks and run them across agents.",
                        )),
                )
                .into_any_element();
        };

        let feature = &view.feature;
        let progress = &view.progress;
        let tone = feature_status_tone(progress.status);
        let ui = &self.state.features;
        let busy = ui.action_pending || ui.offline_unavailable;
        let is_planning = progress.status == FeatureStatus::Planning;
        let has_active_run = !feature.active_run_id.trim().is_empty();
        let is_run_busy = has_active_run
            && progress
                .active_run_status
                .is_some_and(WorkflowRunStatus::is_active);
        let is_idle = !is_planning && !is_run_busy;
        let has_runnable_tasks = feature.tasks.iter().any(|t| {
            matches!(
                t.status,
                FeatureTaskStatus::Todo | FeatureTaskStatus::Reopen | FeatureTaskStatus::Failed
            )
        });

        let fid = feature.id.clone();
        let models = self.state.models_for_agent(&feature.default_agent);

        let mut header_actions = div().flex().flex_wrap().items_center().gap(px(6.0));
        if !feature.confirmed && !feature.tasks.is_empty() && !is_planning {
            let confirm_id = fid.clone();
            header_actions = header_actions.child(
                compact_button(
                    "feat-confirm-plan-btn",
                    "Confirm Plan",
                    true,
                    false,
                    busy,
                    p,
                )
                .when(!busy, |btn| {
                    btn.on_click(cx.listener(move |this, _, _, cx| {
                        let id = confirm_id.clone();
                        this.run_feature_manager_action(
                            move |fm, now_ms| {
                                fm.confirm_feature(&id, now_ms).map(|v| Some(v.feature.id))
                            },
                            |_, _, _| {},
                            cx,
                        );
                    }))
                }),
            );
        }
        if feature.confirmed && is_idle && has_runnable_tasks {
            let run_id = fid.clone();
            header_actions = header_actions.child(
                compact_button("feat-run-btn", "Run Feature", true, false, busy, p).when(
                    !busy,
                    |btn| {
                        btn.on_click(cx.listener(move |this, _, _, cx| {
                            let id = run_id.clone();
                            this.run_feature_manager_action(
                                move |fm, now_ms| {
                                    fm.run_feature(&id, None, None, now_ms)
                                        .map(|v| Some(v.feature.id))
                                },
                                |_, _, _| {},
                                cx,
                            );
                        }))
                    },
                ),
            );
        }
        if progress.status == FeatureStatus::Running && has_active_run {
            let rid = feature.active_run_id.clone();
            header_actions = header_actions.child(
                compact_button("feat-pause-btn", "Pause", false, false, busy, p).when(
                    !busy,
                    |btn| {
                        btn.on_click(cx.listener(move |this, _, _, cx| {
                            let run_id = rid.clone();
                            this.run_feature_workflow_action(
                                move |engine, now_ms| engine.pause_run(&run_id, now_ms).map(|_| ()),
                                |_, _| {},
                                cx,
                            );
                        }))
                    },
                ),
            );
        }
        if progress.status == FeatureStatus::Paused && has_active_run {
            let rid = feature.active_run_id.clone();
            header_actions = header_actions.child(
                compact_button("feat-resume-btn", "Resume", true, false, busy, p).when(
                    !busy,
                    |btn| {
                        btn.on_click(cx.listener(move |this, _, _, cx| {
                            let run_id = rid.clone();
                            this.run_feature_workflow_action(
                                move |engine, now_ms| {
                                    engine
                                        .resume_run(
                                            &run_id,
                                            ResumeRunInput {
                                                action: ResumeRunAction::Retry,
                                                retry_session_mode: Some(
                                                    WorkflowRetrySessionMode::Reuse,
                                                ),
                                                note: String::new(),
                                            },
                                            now_ms,
                                        )
                                        .map(|_| ())
                                },
                                |_, _| {},
                                cx,
                            );
                        }))
                    },
                ),
            );
        }
        if is_run_busy || is_planning {
            let rid = if is_planning {
                feature.planning_run_id.clone()
            } else {
                feature.active_run_id.clone()
            };
            header_actions = header_actions.child(
                compact_button("feat-cancel-run-btn", "Cancel", false, true, busy, p).when(
                    !busy,
                    |btn| {
                        btn.on_click(cx.listener(move |this, _, _, cx| {
                            let run_id = rid.clone();
                            this.run_feature_workflow_action(
                                move |engine, now_ms| {
                                    engine
                                        .cancel_run(
                                            &run_id,
                                            CancelRunInput {
                                                stop_active_session: true,
                                            },
                                            now_ms,
                                        )
                                        .map(|_| ())
                                },
                                |_, _| {},
                                cx,
                            );
                        }))
                    },
                ),
            );
        }
        if is_idle {
            if ui.pending_delete_feature_id.as_deref() == Some(fid.as_str()) {
                let del_id = fid.clone();
                header_actions = header_actions
                    .child(
                        compact_button(
                            "feat-delete-confirm-btn",
                            "Confirm Delete",
                            false,
                            true,
                            busy,
                            p,
                        )
                        .when(!busy, |btn| {
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                let id = del_id.clone();
                                this.run_feature_manager_action(
                                    move |fm, now_ms| fm.delete_feature(&id, now_ms).map(|()| None),
                                    |view, _, _| {
                                        view.state.features.pending_delete_feature_id = None;
                                    },
                                    cx,
                                );
                            }))
                        }),
                    )
                    .child(
                        compact_button("feat-delete-cancel-btn", "Keep", false, false, false, p)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.features.pending_delete_feature_id = None;
                                cx.notify();
                            })),
                    );
            } else {
                let del_id = fid.clone();
                header_actions = header_actions.child(
                    compact_button("feat-delete-btn", "Delete", false, true, busy, p).when(
                        !busy,
                        |btn| {
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                this.state.features.pending_delete_feature_id =
                                    Some(del_id.clone());
                                cx.notify();
                            }))
                        },
                    ),
                );
            }
        }

        // Compact single-row settings bar (Agent dropdown, Model dropdown, Mode, Auto-Approve)
        let fid_mode_confirm = fid.clone();
        let fid_mode_auto = fid.clone();
        let fid_auto_approve = fid.clone();
        let fid_agent_menu = fid.clone();
        let fid_model_menu = fid.clone();
        let next_aa = !feature.auto_approve;
        let detail_agent_open = ui.open_menu == FeatureMenuState::DetailAgentPicker;
        let detail_model_open = ui.open_menu == FeatureMenuState::DetailModelPicker;
        let model_label = resolve_selected_model_label(&feature.default_model, models);

        let agent_trigger = dropdown_trigger(
            "feat-detail-agent-trigger",
            agent_logo(&feature.default_agent, p.text_secondary, px(13.0)).into_any_element(),
            feature.default_agent.display_name().to_string(),
            detail_agent_open,
            busy,
            p,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!busy, |el| {
            el.on_click(cx.listener(|this, _, _, cx| {
                this.state
                    .features
                    .toggle_menu(FeatureMenuState::DetailAgentPicker);
                cx.notify();
            }))
        });

        let model_trigger = dropdown_trigger(
            "feat-detail-model-trigger",
            icon(IconName::Cpu, p.text_muted, px(13.0)).into_any_element(),
            model_label,
            detail_model_open,
            busy,
            p,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!busy, |el| {
            el.on_click(cx.listener(|this, _, _, cx| {
                this.state
                    .features
                    .toggle_menu(FeatureMenuState::DetailModelPicker);
                cx.notify();
            }))
        });

        let settings_card = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(agent_trigger)
                            .child(model_trigger),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(2.0))
                                    .p(px(2.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    .bg(p.bg_raised)
                                    .child(
                                        segment_chip(
                                            "feat-detail-mode-confirm",
                                            "Confirm",
                                            feature.advance_mode == FeatureAdvanceMode::Confirm,
                                            p,
                                        )
                                        .when(
                                            !busy,
                                            |el| {
                                                el.on_click(cx.listener(move |this, _, _, cx| {
                                                    let id = fid_mode_confirm.clone();
                                                    this.run_feature_manager_action(
                                                        move |fm, now_ms| {
                                                            fm.update_feature(
                                                                &id,
                                                                UpdateFeatureInput {
                                                                    advance_mode: Some(
                                                                        FeatureAdvanceMode::Confirm,
                                                                    ),
                                                                    ..Default::default()
                                                                },
                                                                now_ms,
                                                            )
                                                            .map(|v| Some(v.feature.id))
                                                        },
                                                        |_, _, _| {},
                                                        cx,
                                                    );
                                                }))
                                            },
                                        ),
                                    )
                                    .child(
                                        segment_chip(
                                            "feat-detail-mode-auto",
                                            "Auto",
                                            feature.advance_mode == FeatureAdvanceMode::Auto,
                                            p,
                                        )
                                        .when(
                                            !busy,
                                            |el| {
                                                el.on_click(cx.listener(move |this, _, _, cx| {
                                                    let id = fid_mode_auto.clone();
                                                    this.run_feature_manager_action(
                                                        move |fm, now_ms| {
                                                            fm.update_feature(
                                                                &id,
                                                                UpdateFeatureInput {
                                                                    advance_mode: Some(
                                                                        FeatureAdvanceMode::Auto,
                                                                    ),
                                                                    ..Default::default()
                                                                },
                                                                now_ms,
                                                            )
                                                            .map(|v| Some(v.feature.id))
                                                        },
                                                        |_, _, _| {},
                                                        cx,
                                                    );
                                                }))
                                            },
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(p.text_muted)
                                            .child("Auto-Approve"),
                                    )
                                    .child(
                                        ui_kit::toggle_switch(
                                            "feat-detail-auto-approve",
                                            feature.auto_approve,
                                            p,
                                        )
                                        .when(
                                            !busy,
                                            |el| {
                                                el.on_click(cx.listener(move |this, _, _, cx| {
                                                    let id = fid_auto_approve.clone();
                                                    this.run_feature_manager_action(
                                                        move |fm, now_ms| {
                                                            fm.update_feature(
                                                                &id,
                                                                UpdateFeatureInput {
                                                                    auto_approve: Some(next_aa),
                                                                    ..Default::default()
                                                                },
                                                                now_ms,
                                                            )
                                                            .map(|v| Some(v.feature.id))
                                                        },
                                                        |_, _, _| {},
                                                        cx,
                                                    );
                                                }))
                                            },
                                        ),
                                    ),
                            ),
                    ),
            )
            .when(detail_agent_open, |el| {
                let target_fid = fid_agent_menu.clone();
                el.child(self.render_agent_picker_menu(
                    "feat-detail-agent-opt",
                    false,
                    Some(&feature.default_agent),
                    p,
                    move |this, picked, cx| {
                        if let Some(ag) = picked {
                            let id = target_fid.clone();
                            this.run_feature_manager_action(
                                move |fm, now_ms| {
                                    fm.update_feature(
                                        &id,
                                        UpdateFeatureInput {
                                            default_agent: Some(ag),
                                            default_model: Some(String::new()),
                                            ..Default::default()
                                        },
                                        now_ms,
                                    )
                                    .map(|v| Some(v.feature.id))
                                },
                                |_, _, _| {},
                                cx,
                            );
                        }
                    },
                    cx,
                ))
            })
            .when(detail_model_open, |el| {
                let target_fid = fid_model_menu.clone();
                el.child(self.render_model_picker_menu(
                    "feat-detail-model-opt",
                    &feature.default_agent,
                    &feature.default_model,
                    p,
                    move |this, model_val, cx| {
                        let id = target_fid.clone();
                        this.run_feature_manager_action(
                            move |fm, now_ms| {
                                fm.update_feature(
                                    &id,
                                    UpdateFeatureInput {
                                        default_model: Some(model_val),
                                        ..Default::default()
                                    },
                                    now_ms,
                                )
                                .map(|v| Some(v.feature.id))
                            },
                            |_, _, _| {},
                            cx,
                        );
                    },
                    cx,
                ))
            });

        // Collapsible Requirement section
        let req_section = self.render_requirement_section(view, busy, p, cx);

        // Tasks section
        let tasks_section = self.render_tasks_section(view, busy, is_run_busy, p, cx);

        div()
            .id("feat-detail-scroll")
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.feat_detail_scroll)
            .p(px(18.0))
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_start()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(16.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(p.text_primary)
                                                    .child(feature.title.clone()),
                                            )
                                            .child(status_badge(
                                                feature_status_label(progress.status),
                                                tone,
                                                p,
                                            )),
                                    )
                                    .child(
                                        div().text_size(px(11.5)).text_color(p.text_muted).child(
                                            format!(
                                                "{} · {} tasks",
                                                feature.project_name,
                                                format_progress_summary(
                                                    progress.done_tasks,
                                                    progress.total_tasks,
                                                    progress.percent
                                                )
                                            ),
                                        ),
                                    ),
                            )
                            .child(header_actions),
                    )
                    .child(progress_bar(progress.percent, tone, p)),
            )
            .when(!feature.plan_error.trim().is_empty(), |el| {
                el.child(
                    div()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(p.status_negative_border)
                        .bg(p.status_negative_surface)
                        .text_size(px(12.0))
                        .text_color(p.status_negative_ink)
                        .child(format!("Planning error: {}", feature.plan_error)),
                )
            })
            .child(settings_card)
            .child(req_section)
            .when(!feature.confirmed, |el| {
                el.child(self.render_brainstorm_spec_section(view, busy, p, cx))
            })
            .child(tasks_section)
            .into_any_element()
    }

    fn render_brainstorm_spec_section(
        &self,
        view: &FeatureView,
        busy: bool,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let feature = &view.feature;
        let fid = feature.id.clone();
        let is_planning = view.progress.status == FeatureStatus::Planning;
        let active_step = feature_pre_confirm_step(view);
        let has_brainstorm_session = !feature.brainstorm_session_id.trim().is_empty();
        let has_spec = !feature.spec_markdown.trim().is_empty();

        let step_items = [
            (1u8, "1. Brainstorm"),
            (2u8, "2. Spec"),
            (3u8, "3. Draft Tasks"),
            (4u8, "4. Confirm"),
        ];
        let mut stepper = div().flex().flex_wrap().items_center().gap(px(6.0));
        for (idx, label) in step_items {
            let tone = if idx < active_step {
                FeatureTone::Positive
            } else if idx == active_step {
                FeatureTone::Accent
            } else {
                FeatureTone::Neutral
            };
            stepper = stepper.child(status_badge(label, tone, p));
        }

        let mut actions = div().flex().flex_wrap().items_center().gap(px(6.0));
        if has_brainstorm_session {
            let sid = feature.brainstorm_session_id.clone();
            actions = actions.child(
                compact_button(
                    "feat-open-brainstorm-btn",
                    "Open Brainstorm Chat",
                    active_step == 1,
                    false,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.handle_open_feature_session(&sid, false, window, cx);
                })),
            );
            if !is_planning {
                let draft_fid = fid.clone();
                actions = actions.child(
                    compact_button("feat-draft-spec-btn", "Draft Spec", false, false, busy, p)
                        .when(!busy, |btn| {
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                let id = draft_fid.clone();
                                this.run_feature_manager_action(
                                    move |fm, now_ms| {
                                        fm.draft_spec(&id, None, now_ms).map(|v| Some(v.feature.id))
                                    },
                                    |_, _, _| {},
                                    cx,
                                );
                            }))
                        }),
                );
            }
        } else if !is_planning {
            let start_fid = fid.clone();
            actions = actions.child(
                compact_button(
                    "feat-start-brainstorm-btn",
                    "Start Brainstorm",
                    false,
                    false,
                    busy,
                    p,
                )
                .when(!busy, |btn| {
                    btn.on_click(cx.listener(move |this, _, _, cx| {
                        let id = start_fid.clone();
                        this.run_feature_manager_action(
                            move |fm, now_ms| {
                                fm.start_brainstorm(&id, now_ms).map(|v| Some(v.feature.id))
                            },
                            |_, _, _| {},
                            cx,
                        );
                    }))
                }),
            );
        }

        if has_spec && !feature.spec_approved && !is_planning {
            let approve_fid = fid.clone();
            actions = actions.child(
                compact_button(
                    "feat-approve-spec-btn",
                    "Approve Spec",
                    true,
                    false,
                    busy,
                    p,
                )
                .when(!busy, |btn| {
                    btn.on_click(cx.listener(move |this, _, _, cx| {
                        let id = approve_fid.clone();
                        this.run_feature_manager_action(
                            move |fm, now_ms| {
                                fm.approve_spec(&id, now_ms).map(|v| Some(v.feature.id))
                            },
                            |_, _, _| {},
                            cx,
                        );
                    }))
                }),
            );
        }

        if has_spec && !is_planning {
            let export_fid = fid.clone();
            actions = actions.child(
                compact_button(
                    "feat-export-spec-btn",
                    "Export to repo",
                    false,
                    false,
                    busy,
                    p,
                )
                .when(!busy, |btn| {
                    btn.on_click(cx.listener(move |this, _, _, cx| {
                        let id = export_fid.clone();
                        this.run_feature_manager_action(
                            move |fm, now_ms| {
                                fm.export_spec_to_repo(&id, now_ms)
                                    .map(|(v, _)| Some(v.feature.id))
                            },
                            |_, _, _| {},
                            cx,
                        );
                    }))
                }),
            );
        }

        if feature.spec_approved && !is_planning {
            let gen_fid = fid.clone();
            actions = actions.child(
                compact_button(
                    "feat-generate-tasks-btn",
                    "Generate Tasks",
                    feature.tasks.is_empty(),
                    false,
                    busy,
                    p,
                )
                .when(!busy, |btn| {
                    btn.on_click(cx.listener(move |this, _, _, cx| {
                        let id = gen_fid.clone();
                        this.run_feature_manager_action(
                            move |fm, now_ms| {
                                fm.trigger_plan(&id, None, now_ms)
                                    .map(|v| Some(v.feature.id))
                            },
                            |_, _, _| {},
                            cx,
                        );
                    }))
                }),
            );
        }

        if has_brainstorm_session && !feature.spec_approved && !is_planning {
            let skip_fid = fid;
            actions = actions.child(
                compact_button(
                    "feat-skip-quick-plan-btn",
                    "Skip to Quick Plan",
                    false,
                    false,
                    busy,
                    p,
                )
                .when(!busy, |btn| {
                    btn.on_click(cx.listener(move |this, _, _, cx| {
                        let id = skip_fid.clone();
                        this.run_feature_manager_action(
                            move |fm, now_ms| {
                                fm.trigger_plan_with_options(&id, None, true, now_ms)
                                    .map(|v| Some(v.feature.id))
                            },
                            |_, _, _| {},
                            cx,
                        );
                    }))
                }),
            );
        }

        div()
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(stepper)
                    .when(feature.spec_approved, |el| {
                        el.child(status_badge("Spec Approved", FeatureTone::Positive, p))
                    }),
            )
            .when(!feature.spec_error.trim().is_empty(), |el| {
                el.child(
                    div()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.status_negative_border)
                        .bg(p.status_negative_surface)
                        .text_size(px(11.5))
                        .text_color(p.status_negative_ink)
                        .child(format!("Spec error: {}", feature.spec_error)),
                )
            })
            .when(has_spec, |el| {
                el.child(
                    div()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .text_size(px(12.0))
                        .text_color(p.text_primary)
                        .child(feature.spec_markdown.clone()),
                )
            })
            .when(!feature.spec_exported_path.trim().is_empty(), |el| {
                el.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child(format!("Exported: {}", feature.spec_exported_path)),
                )
            })
            .child(actions)
    }

    fn render_requirement_section(
        &self,
        view: &FeatureView,
        busy: bool,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let feature = &view.feature;
        let expanded = self.state.features.requirement_expanded;
        let is_planning = view.progress.status == FeatureStatus::Planning;
        let mut actions = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
        if !feature.planning_session_id.trim().is_empty() {
            let sid = feature.planning_session_id.clone();
            actions = actions.child(
                compact_button(
                    "feat-open-analysis-btn",
                    "Open Analysis",
                    false,
                    false,
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.handle_open_feature_session(&sid, false, window, cx);
                })),
            );
        }
        if !feature.confirmed && !is_planning {
            let fid = feature.id.clone();
            actions = actions.child(
                compact_button("feat-reanalyze-btn", "Re-analyze", false, false, busy, p).when(
                    !busy,
                    |btn| {
                        btn.on_click(cx.listener(move |this, _, _, cx| {
                            let id = fid.clone();
                            this.run_feature_manager_action(
                                move |fm, now_ms| {
                                    fm.trigger_plan(&id, None, now_ms)
                                        .map(|v| Some(v.feature.id))
                                },
                                |_, _, _| {},
                                cx,
                            );
                        }))
                    },
                ),
            );
        }

        div()
            .p(px(12.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("feat-req-toggle")
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.features.requirement_expanded =
                                    !this.state.features.requirement_expanded;
                                cx.notify();
                            }))
                            .child(icon(
                                if expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                },
                                p.text_muted,
                                px(14.0),
                            ))
                            .child("Requirement"),
                    )
                    .child(actions),
            )
            .when(expanded, |el| {
                el.child(
                    div()
                        .text_size(px(12.5))
                        .line_height(px(18.0))
                        .text_color(p.text_secondary)
                        .child(feature.requirement.clone()),
                )
            })
    }

    fn render_tasks_section(
        &self,
        view: &FeatureView,
        busy: bool,
        is_run_busy: bool,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let feature = &view.feature;
        let fid = feature.id.clone();
        let all_task_ids: Vec<String> = feature.tasks.iter().map(|t| t.id.clone()).collect();
        let editor_for_this = self
            .state
            .features
            .task_editor
            .as_ref()
            .filter(|e| e.feature_id == feature.id);
        let add_fid = fid.clone();

        let mut section =
            div().flex().flex_col().gap(px(8.0)).child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(format!(
                                "Tasks ({}/{})",
                                view.progress.done_tasks, view.progress.total_tasks
                            )),
                    )
                    .child(
                        compact_button("feat-add-task-btn", "+ Add Task", false, false, busy, p)
                            .when(!busy, |btn| {
                                btn.on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_task_editor_for_new(add_fid.clone(), cx);
                                }))
                            }),
                    ),
            );

        if let Some(draft) = editor_for_this {
            section = section.child(self.render_task_editor_card(
                &feature.default_agent,
                draft.task_id.is_some(),
                busy,
                p,
                cx,
            ));
        }

        if feature.tasks.is_empty() {
            section = section.child(
                div()
                    .p(px(14.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("No tasks yet. Run Re-analyze or add a task manually."),
            );
            return section;
        }

        let checkpoint_task_id = active_checkpoint_review_task_id(view);

        for (idx, task) in feature.tasks.iter().enumerate() {
            let is_checkpoint_task = checkpoint_task_id == Some(task.id.as_str());
            section = section.child(self.render_task_row(
                feature,
                task,
                idx,
                &all_task_ids,
                busy,
                is_run_busy,
                is_checkpoint_task,
                p,
                cx,
            ));
        }

        section
    }

    fn render_task_editor_card(
        &self,
        feature_default_agent: &AgentType,
        is_edit: bool,
        busy: bool,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let selected_agent = self
            .state
            .features
            .task_editor
            .as_ref()
            .and_then(|d| d.agent_type.clone());
        let selected_model = self
            .state
            .features
            .task_editor
            .as_ref()
            .map(|d| d.model.clone())
            .unwrap_or_default();

        let effective_agent =
            effective_task_editor_agent(selected_agent.as_ref(), feature_default_agent);
        let models = self.state.models_for_agent(effective_agent);
        let agent_menu_open = self.state.features.open_menu == FeatureMenuState::TaskAgentPicker;
        let model_menu_open = self.state.features.open_menu == FeatureMenuState::TaskModelPicker;

        let agent_label = match selected_agent {
            Some(ref ag) => ag.display_name().to_string(),
            None => format!("Inherit ({})", feature_default_agent.display_name()),
        };
        let agent_icon = match selected_agent {
            Some(ref ag) => agent_logo(ag, p.text_secondary, px(13.0)).into_any_element(),
            None => icon(IconName::Layers, p.text_muted, px(13.0)).into_any_element(),
        };
        let model_label = resolve_selected_model_label(&selected_model, models);

        let agent_trigger = dropdown_trigger(
            "feat-task-agent-trigger",
            agent_icon,
            agent_label,
            agent_menu_open,
            busy,
            p,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!busy, |el| {
            el.on_click(cx.listener(|this, _, _, cx| {
                this.state
                    .features
                    .toggle_menu(FeatureMenuState::TaskAgentPicker);
                cx.notify();
            }))
        });

        let model_trigger = dropdown_trigger(
            "feat-task-model-trigger",
            icon(IconName::Cpu, p.text_muted, px(13.0)).into_any_element(),
            model_label,
            model_menu_open,
            busy,
            p,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!busy, |el| {
            el.on_click(cx.listener(|this, _, _, cx| {
                this.state
                    .features
                    .toggle_menu(FeatureMenuState::TaskModelPicker);
                cx.notify();
            }))
        });

        div()
            .p(px(12.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.accent_primary)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(9.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(if is_edit { "Edit Task" } else { "Add Task" }),
                    )
                    .child(
                        ui_kit::with_tooltip(
                            ui_kit::icon_button(
                                "feat-task-close-btn",
                                IconName::X,
                                px(22.0),
                                px(13.0),
                                false,
                                p,
                            ),
                            "Close",
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.features.close_task_editor();
                            cx.notify();
                        })),
                    ),
            )
            .child(self.feat_task_title_input.clone())
            .child(self.feat_task_desc_input.clone())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(agent_trigger)
                            .child(model_trigger),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                compact_button(
                                    "feat-task-cancel-btn",
                                    "Cancel",
                                    false,
                                    false,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.state.features.close_task_editor();
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                compact_button(
                                    "feat-task-save-btn",
                                    if is_edit { "Save Task" } else { "Add Task" },
                                    true,
                                    false,
                                    busy,
                                    p,
                                )
                                .when(!busy, |btn| {
                                    btn.on_click(cx.listener(|this, _, _, cx| {
                                        this.submit_task_editor(cx);
                                    }))
                                }),
                            ),
                    ),
            )
            .when(agent_menu_open, |el| {
                el.child(self.render_agent_picker_menu(
                    "feat-task-agent-opt",
                    true,
                    selected_agent.as_ref(),
                    p,
                    |this, picked, _cx| {
                        if let Some(ref mut d) = this.state.features.task_editor
                            && d.agent_type != picked
                        {
                            d.agent_type = picked;
                            d.model.clear();
                        }
                    },
                    cx,
                ))
            })
            .when(model_menu_open, |el| {
                el.child(self.render_model_picker_menu(
                    "feat-task-model-opt",
                    effective_agent,
                    &selected_model,
                    p,
                    |this, model_val, _cx| {
                        if let Some(ref mut d) = this.state.features.task_editor {
                            d.model = model_val;
                        }
                    },
                    cx,
                ))
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn render_task_row(
        &self,
        feature: &agent_desk_core::feature::Feature,
        task: &FeatureTask,
        idx: usize,
        all_task_ids: &[String],
        busy: bool,
        is_run_busy: bool,
        is_checkpoint_task: bool,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let fid = feature.id.clone();
        let tid = task.id.clone();
        let is_doing = task.status == FeatureTaskStatus::Doing;
        let locked = busy || is_doing;
        let tone = task_status_tone(task.status);
        let has_session = !task.latest_session_id.trim().is_empty();
        let menu_open = self.state.features.open_menu == FeatureMenuState::TaskActions(tid.clone());

        let override_label = match (&task.agent_type, task.model.trim()) {
            (Some(ag), "") => Some(ag.display_name().to_string()),
            (Some(ag), m) => Some(format!("{} · {}", ag.display_name(), short_model_label(m))),
            (None, m) if !m.is_empty() => Some(short_model_label(m)),
            _ => None,
        };

        let mut actions = div().flex().items_center().gap(px(5.0)).flex_shrink_0();

        if !feature.confirmed {
            let can_up = idx > 0 && !locked;
            let can_down = idx.saturating_add(1) < all_task_ids.len() && !locked;
            if let Some(reordered) = swap_task_order(all_task_ids, &tid, true) {
                let up_fid = fid.clone();
                actions = actions.child(
                    compact_button(
                        gpui::ElementId::Name(format!("feat-task-up-{tid}").into()),
                        "↑",
                        false,
                        false,
                        !can_up,
                        p,
                    )
                    .when(can_up, |btn| {
                        btn.on_click(cx.listener(move |this, _, _, cx| {
                            let id = up_fid.clone();
                            let order = reordered.clone();
                            this.run_feature_manager_action(
                                move |fm, now_ms| {
                                    fm.reorder_tasks(&id, &order, now_ms)
                                        .map(|v| Some(v.feature.id))
                                },
                                |_, _, _| {},
                                cx,
                            );
                        }))
                    }),
                );
            }
            if let Some(reordered) = swap_task_order(all_task_ids, &tid, false) {
                let down_fid = fid.clone();
                actions = actions.child(
                    compact_button(
                        gpui::ElementId::Name(format!("feat-task-down-{tid}").into()),
                        "↓",
                        false,
                        false,
                        !can_down,
                        p,
                    )
                    .when(can_down, |btn| {
                        btn.on_click(cx.listener(move |this, _, _, cx| {
                            let id = down_fid.clone();
                            let order = reordered.clone();
                            this.run_feature_manager_action(
                                move |fm, now_ms| {
                                    fm.reorder_tasks(&id, &order, now_ms)
                                        .map(|v| Some(v.feature.id))
                                },
                                |_, _, _| {},
                                cx,
                            );
                        }))
                    }),
                );
            }
        } else {
            // Single primary contextual action button.
            match task.status {
                FeatureTaskStatus::Failed | FeatureTaskStatus::Reopen | FeatureTaskStatus::Todo => {
                    let run_disabled = !can_run_task_row(locked, is_run_busy, task.status);
                    let run_fid = fid.clone();
                    let run_tid = tid.clone();
                    let is_retry = matches!(
                        task.status,
                        FeatureTaskStatus::Failed | FeatureTaskStatus::Reopen
                    );
                    actions = actions.child(
                        compact_button(
                            gpui::ElementId::Name(format!("feat-task-run-{tid}").into()),
                            task_row_primary_run_label(task.status),
                            is_retry,
                            false,
                            run_disabled,
                            p,
                        )
                        .when(!run_disabled, |btn| {
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                let id = run_fid.clone();
                                let t = run_tid.clone();
                                this.run_feature_manager_action(
                                    move |fm, now_ms| {
                                        fm.run_task(&id, &t, None, now_ms)
                                            .map(|v| Some(v.feature.id))
                                    },
                                    |_, _, _| {},
                                    cx,
                                );
                            }))
                        }),
                    );
                }
                FeatureTaskStatus::Review if !is_checkpoint_task => {
                    let done_disabled = !can_edit_task_status_row(locked, is_checkpoint_task);
                    let done_fid = fid.clone();
                    let done_tid = tid.clone();
                    actions = actions.child(
                        compact_button(
                            gpui::ElementId::Name(format!("feat-task-done-primary-{tid}").into()),
                            "Done",
                            true,
                            false,
                            done_disabled,
                            p,
                        )
                        .when(!done_disabled, |btn| {
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                let id = done_fid.clone();
                                let t = done_tid.clone();
                                this.run_feature_manager_action(
                                    move |fm, now_ms| {
                                        fm.update_task(
                                            &id,
                                            &t,
                                            UpdateTaskInput {
                                                status: Some(FeatureTaskStatus::Done),
                                                ..Default::default()
                                            },
                                            now_ms,
                                        )
                                        .map(|v| Some(v.feature.id))
                                    },
                                    |_, _, _| {},
                                    cx,
                                );
                            }))
                        }),
                    );
                }
                _ => {}
            }

            if has_session {
                let sid_chat = task.latest_session_id.clone();
                actions = actions.child(
                    compact_button(
                        gpui::ElementId::Name(format!("feat-task-chat-{tid}").into()),
                        "Chat",
                        false,
                        false,
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.handle_open_feature_session(&sid_chat, false, window, cx);
                    })),
                );
            }
        }

        // Single overflow `⋯` button per task row.
        let menu_tid = tid.clone();
        actions = actions.child(
            ui_kit::with_tooltip(
                ui_kit::icon_button(
                    gpui::ElementId::Name(format!("feat-task-more-{tid}").into()),
                    IconName::MoreHorizontal,
                    px(26.0),
                    px(14.0),
                    menu_open,
                    p,
                ),
                "Task actions",
                p,
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.state
                    .features
                    .toggle_menu(FeatureMenuState::TaskActions(menu_tid.clone()));
                cx.notify();
            })),
        );

        let mut card = div()
            .px(px(12.0))
            .py(px(10.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(if menu_open {
                p.accent_primary
            } else if task.status == FeatureTaskStatus::Review {
                p.accent_amber_border
            } else if task.status == FeatureTaskStatus::Failed {
                p.status_negative_border
            } else {
                p.border_hairline
            })
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_start()
                            .gap(px(9.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .mt(px(1.0))
                                    .w(px(22.0))
                                    .h(px(20.0))
                                    .rounded(px(5.0))
                                    .bg(p.bg_raised)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(10.5))
                                    .font_family("Menlo")
                                    .text_color(p.text_muted)
                                    .child(format!("{:02}", idx.saturating_add(1))),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(p.text_primary)
                                                    .child(task.title.clone()),
                                            )
                                            .child(status_badge(
                                                feature_task_status_label(task.status),
                                                tone,
                                                p,
                                            ))
                                            .when_some(override_label, |el, lbl| {
                                                el.child(status_badge(lbl, FeatureTone::Accent, p))
                                            }),
                                    )
                                    .when(!task.description.trim().is_empty(), |el| {
                                        el.child(
                                            div()
                                                .text_size(px(12.0))
                                                .line_height(px(17.0))
                                                .text_color(p.text_secondary)
                                                .child(task.description.clone()),
                                        )
                                    })
                                    .when(!task.last_error.trim().is_empty(), |el| {
                                        el.child(
                                            div()
                                                .mt(px(2.0))
                                                .px(px(8.0))
                                                .py(px(5.0))
                                                .rounded(px(6.0))
                                                .border_1()
                                                .border_color(p.status_negative_border)
                                                .bg(p.status_negative_surface)
                                                .text_size(px(11.5))
                                                .text_color(p.status_negative_ink)
                                                .child(task.last_error.clone()),
                                        )
                                    }),
                            ),
                    )
                    .child(actions),
            );

        if menu_open {
            let mut menu = div()
                .w_full()
                .p(px(4.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(p.border_strong)
                .bg(ui_kit::popover_menu_bg(p))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

            let edit_fid = fid.clone();
            let edit_task = task.clone();
            menu = menu.child(
                task_menu_item(
                    gpui::ElementId::Name(format!("feat-task-menu-edit-{tid}").into()),
                    "Edit task",
                    IconName::Pencil,
                    false,
                    locked,
                    p,
                )
                .when(!locked, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        this.open_task_editor_for_edit(edit_fid.clone(), &edit_task, cx);
                    }))
                }),
            );

            if feature.confirmed {
                let run_disabled = !can_run_task_row(locked, is_run_busy, task.status);
                let run_fid = fid.clone();
                let run_tid = tid.clone();
                let run_label = if has_session {
                    "Retry in same session"
                } else {
                    "Run task"
                };
                menu = menu.child(
                    task_menu_item(
                        gpui::ElementId::Name(format!("feat-task-menu-run-{tid}").into()),
                        run_label,
                        IconName::RotateCcw,
                        false,
                        run_disabled,
                        p,
                    )
                    .when(!run_disabled, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.state.features.close_menu();
                            let id = run_fid.clone();
                            let t = run_tid.clone();
                            this.run_feature_manager_action(
                                move |fm, now_ms| {
                                    fm.run_task(&id, &t, None, now_ms)
                                        .map(|v| Some(v.feature.id))
                                },
                                |_, _, _| {},
                                cx,
                            );
                        }))
                    }),
                );

                if has_session {
                    let sid_diff = task.latest_session_id.clone();
                    menu = menu.child(
                        task_menu_item(
                            gpui::ElementId::Name(format!("feat-task-menu-diff-{tid}").into()),
                            "View diff",
                            IconName::FileDiff,
                            false,
                            false,
                            p,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.state.features.close_menu();
                                this.handle_open_feature_session(&sid_diff, true, window, cx);
                            },
                        )),
                    );
                }

                let status_disabled = !can_edit_task_status_row(locked, is_checkpoint_task);
                menu = menu.child(ui_kit::menu_divider(p));
                for (label, target, ic) in [
                    ("Mark done", FeatureTaskStatus::Done, IconName::CheckCircle),
                    ("Reopen", FeatureTaskStatus::Reopen, IconName::RotateCcw),
                    ("Move to todo", FeatureTaskStatus::Todo, IconName::CircleDot),
                ] {
                    if task.status == target {
                        continue;
                    }
                    let st_fid = fid.clone();
                    let st_tid = tid.clone();
                    menu = menu.child(
                        task_menu_item(
                            gpui::ElementId::Name(
                                format!("feat-task-menu-status-{label}-{tid}").into(),
                            ),
                            label,
                            ic,
                            false,
                            status_disabled,
                            p,
                        )
                        .when(!status_disabled, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                this.state.features.close_menu();
                                let id = st_fid.clone();
                                let t = st_tid.clone();
                                this.run_feature_manager_action(
                                    move |fm, now_ms| {
                                        fm.update_task(
                                            &id,
                                            &t,
                                            UpdateTaskInput {
                                                status: Some(target),
                                                ..Default::default()
                                            },
                                            now_ms,
                                        )
                                        .map(|v| Some(v.feature.id))
                                    },
                                    |_, _, _| {},
                                    cx,
                                );
                            }))
                        }),
                    );
                }
            }

            let del_fid = fid.clone();
            let del_tid = tid.clone();
            menu = menu.child(ui_kit::menu_divider(p)).child(
                task_menu_item(
                    gpui::ElementId::Name(format!("feat-task-menu-del-{tid}").into()),
                    "Delete task",
                    IconName::Trash,
                    true,
                    locked,
                    p,
                )
                .when(!locked, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        this.state.features.close_menu();
                        let id = del_fid.clone();
                        let t = del_tid.clone();
                        this.run_feature_manager_action(
                            move |fm, now_ms| {
                                fm.delete_task(&id, &t, now_ms).map(|v| Some(v.feature.id))
                            },
                            |_, _, _| {},
                            cx,
                        );
                    }))
                }),
            );

            card = card.child(menu);
        }

        if task.status == FeatureTaskStatus::Review {
            card = card.child(self.render_inline_confirm_card(
                feature,
                task,
                is_checkpoint_task,
                is_run_busy,
                busy,
                p,
                cx,
            ));
        }

        card
    }

    #[allow(clippy::too_many_arguments)]
    fn render_inline_confirm_card(
        &self,
        feature: &agent_desk_core::feature::Feature,
        task: &FeatureTask,
        is_checkpoint_task: bool,
        is_run_busy: bool,
        busy: bool,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let fid_confirm = feature.id.clone();
        let tid_confirm = task.id.clone();
        let rid_confirm = feature.active_run_id.clone();

        let fid_reuse = feature.id.clone();
        let tid_reuse = task.id.clone();
        let rid_reuse = feature.active_run_id.clone();

        let fid_new = feature.id.clone();
        let tid_new = task.id.clone();
        let rid_new = feature.active_run_id.clone();

        let tid_key = task.id.clone();
        let rid_cancel = feature.active_run_id.clone();

        let mut card = div()
            .p(px(10.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(p.accent_amber_border)
            .bg(p.accent_amber_surface)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.accent_amber_ink)
                    .child(if is_checkpoint_task {
                        "Review & Confirm to Continue"
                    } else {
                        "Ready for Review"
                    }),
            )
            .when(!task.output_summary.trim().is_empty(), |el| {
                el.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(p.text_secondary)
                        .child(task.output_summary.clone()),
                )
            });

        if is_checkpoint_task {
            let has_run = !feature.active_run_id.trim().is_empty();
            card = card.child(self.feat_checkpoint_note_input.clone()).child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        compact_button(
                            gpui::ElementId::Name(format!("feat-cp-confirm-btn-{tid_key}").into()),
                            "Confirm & Next",
                            true,
                            false,
                            busy,
                            p,
                        )
                        .when(!busy, |btn| {
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                this.handle_feature_confirm_next(
                                    fid_confirm.clone(),
                                    tid_confirm.clone(),
                                    rid_confirm.clone(),
                                    true,
                                    cx,
                                );
                            }))
                        }),
                    )
                    .child(
                        compact_button(
                            gpui::ElementId::Name(
                                format!("feat-cp-retry-reuse-btn-{tid_key}").into(),
                            ),
                            "Retry Task (Reuse)",
                            false,
                            false,
                            busy,
                            p,
                        )
                        .when(!busy, |btn| {
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                this.handle_feature_retry_task(
                                    fid_reuse.clone(),
                                    tid_reuse.clone(),
                                    rid_reuse.clone(),
                                    true,
                                    WorkflowRetrySessionMode::Reuse,
                                    cx,
                                );
                            }))
                        }),
                    )
                    .child(
                        compact_button(
                            gpui::ElementId::Name(
                                format!("feat-cp-retry-new-btn-{tid_key}").into(),
                            ),
                            "Retry Task (New)",
                            false,
                            false,
                            busy,
                            p,
                        )
                        .when(!busy, |btn| {
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                this.handle_feature_retry_task(
                                    fid_new.clone(),
                                    tid_new.clone(),
                                    rid_new.clone(),
                                    true,
                                    WorkflowRetrySessionMode::New,
                                    cx,
                                );
                            }))
                        }),
                    )
                    .when(has_run, |el| {
                        el.child(
                            compact_button(
                                gpui::ElementId::Name(
                                    format!("feat-cp-cancel-btn-{tid_key}").into(),
                                ),
                                "Cancel Run",
                                false,
                                true,
                                busy,
                                p,
                            )
                            .when(!busy, |btn| {
                                btn.on_click(cx.listener(move |this, _, _, cx| {
                                    let rid = rid_cancel.clone();
                                    this.run_feature_workflow_action(
                                        move |engine, now_ms| {
                                            engine
                                                .cancel_run(
                                                    &rid,
                                                    CancelRunInput {
                                                        stop_active_session: true,
                                                    },
                                                    now_ms,
                                                )
                                                .map(|_| ())
                                        },
                                        |view, cx| {
                                            view.clear_checkpoint_note(cx);
                                        },
                                        cx,
                                    );
                                }))
                            }),
                        )
                    }),
            );
        } else {
            let disabled = busy || is_run_busy;
            card = card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        compact_button(
                            gpui::ElementId::Name(format!("feat-review-done-btn-{tid_key}").into()),
                            "Mark Done",
                            true,
                            false,
                            disabled,
                            p,
                        )
                        .when(!disabled, |btn| {
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                this.handle_feature_confirm_next(
                                    fid_confirm.clone(),
                                    tid_confirm.clone(),
                                    rid_confirm.clone(),
                                    false,
                                    cx,
                                );
                            }))
                        }),
                    )
                    .child(
                        compact_button(
                            gpui::ElementId::Name(
                                format!("feat-review-rerun-btn-{tid_key}").into(),
                            ),
                            "Retry (Same Session)",
                            false,
                            false,
                            disabled,
                            p,
                        )
                        .when(!disabled, |btn| {
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                this.handle_feature_retry_task(
                                    fid_new.clone(),
                                    tid_new.clone(),
                                    rid_new.clone(),
                                    false,
                                    WorkflowRetrySessionMode::New,
                                    cx,
                                );
                            }))
                        }),
                    ),
            );
        }

        card
    }
}
