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
    AutonomyLevel, CancelRunInput, CheckpointDecisionAction, CheckpointDecisionInput,
    ExecutionPolicy, FailurePolicy, ResumeRunAction, ResumeRunInput, SupervisorEventKind,
    WorkflowEngine, WorkflowError, WorkflowRetrySessionMode, WorkflowRun, WorkflowRunStatus,
};
use gpui::{
    Context, Div, ElementId, FontWeight, MouseButton, MouseDownEvent, Rgba, SharedString, Stateful,
    Window, deferred, div, prelude::*, px,
};

use crate::feature_state::{
    EVALUATE_COMMAND_PRESETS, EvaluateResultSummary, ExecutionPolicyDraft, FeatureBannerEntry,
    FeatureDetailMeta, FeatureMenuState, FeatureProjectFilter, FeatureStatusFilter,
    FeatureTasksViewMode, KanbanColumn, KanbanTaskRef, MAX_CONCURRENCY, MIN_CONCURRENCY,
    MergeBlockerKind, SupervisorBannerView, active_checkpoint_note_key,
    active_checkpoint_review_task_id, autonomy_level_label, autonomy_level_short_label,
    build_evaluate_result_summary, build_supervisor_banner, can_edit_task_status_row,
    can_run_task_row, collect_merge_blockers, collect_project_choices, default_template_name,
    display_short_path, effective_task_editor_agent, failure_policy_label,
    feature_offline_banner_text, feature_pre_confirm_step, feature_status_label,
    feature_task_status_label, format_dirty_workspace_warning, format_feature_description_preview,
    format_feature_error, format_merge_outcome, format_model_label, format_policy_summary,
    format_progress_summary, format_task_progress_of, format_wave_header, group_tasks_into_kanban,
    group_tasks_into_waves, is_dag_mode, merge_disabled_tooltip, needs_fallback_checkpoint_card,
    parallel_running_task_count, resolve_initial_project_selection, swap_task_order,
    task_row_primary_run_label, toggle_task_dependency, top_bar_feature_indicators,
};
use crate::icons::{IconName, agent_logo, icon};
use crate::markdown::render_markdown_compact;
use crate::sidebar_view::{project_color_name, project_icon_name};
use crate::state::{ChatViewMode, format_relative_time};
use crate::theme::{ThemeMode, ThemeTokens, label_color_tokens};
use crate::ui_kit;
use crate::view::{AgentDeskView, now_epoch_ms};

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

fn compact_status_pill(label: impl Into<SharedString>, tone: FeatureTone, p: &ThemeTokens) -> Div {
    let (bg, border, ink) = tone_colors(tone, p);
    div()
        .flex_shrink_0()
        .px(px(6.0))
        .py(px(1.5))
        .rounded_full()
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_size(px(10.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .child(label.into())
}

/// Computes `(card_bg, accent_bar_color, hover_bg)` for a Column 2 feature row,
/// matching the session card visual language (`render_session_card_v2`).
fn feature_card_palette(
    status: FeatureStatus,
    is_selected: bool,
    mode: ThemeMode,
    p: &ThemeTokens,
) -> (Rgba, Option<Rgba>, Rgba) {
    if is_selected {
        let accent = match status {
            FeatureStatus::WaitingConfirm | FeatureStatus::Paused | FeatureStatus::SpecReview => {
                p.accent_amber_ink
            }
            FeatureStatus::PlanFailed => p.status_negative_ink,
            FeatureStatus::Running => p.status_positive,
            _ => p.accent_primary,
        };
        let (bg, hover) = match status {
            FeatureStatus::WaitingConfirm | FeatureStatus::Paused | FeatureStatus::SpecReview => {
                (p.accent_amber_surface, p.accent_amber_hover)
            }
            FeatureStatus::PlanFailed => (p.status_negative_surface, p.status_negative_surface),
            _ => match mode {
                ThemeMode::Light => (p.bg_card, p.bg_card),
                ThemeMode::Dark => (p.bg_raised, p.bg_raised),
            },
        };
        return (bg, Some(accent), hover);
    }

    match status {
        FeatureStatus::Running => (
            Rgba {
                a: 0.42,
                ..p.status_positive_surface
            },
            Some(p.status_positive),
            p.bg_session_hover,
        ),
        FeatureStatus::WaitingConfirm | FeatureStatus::Paused | FeatureStatus::SpecReview => (
            p.accent_amber_surface,
            Some(p.accent_amber_ink),
            p.accent_amber_hover,
        ),
        FeatureStatus::PlanFailed => (
            p.status_negative_surface,
            Some(p.status_negative),
            Rgba {
                a: 0.22,
                ..p.status_negative
            },
        ),
        FeatureStatus::Planning | FeatureStatus::Brainstorming => (
            Rgba {
                a: 0.0,
                ..p.bg_card
            },
            Some(p.accent_primary),
            p.bg_session_hover,
        ),
        FeatureStatus::Done | FeatureStatus::Draft | FeatureStatus::Ready => (
            Rgba {
                a: 0.0,
                ..p.bg_card
            },
            None,
            p.bg_session_hover,
        ),
    }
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

fn task_progress_indicator(
    done_tasks: usize,
    total_tasks: usize,
    percent: u8,
    p: &ThemeTokens,
) -> Div {
    let pct = f32::from(percent.min(100)) / 100.0;
    let fill = if total_tasks > 0 && done_tasks >= total_tasks {
        p.status_positive_ink
    } else {
        p.text_muted
    };
    div()
        .flex()
        .items_center()
        .gap(px(4.0))
        .flex_shrink_0()
        .child(icon(IconName::ClipboardCheck, p.text_muted, px(12.0)).flex_shrink_0())
        .child(
            div()
                .w(px(34.0))
                .h(px(5.0))
                .rounded_full()
                .bg(p.bg_hover)
                .overflow_hidden()
                .child(div().h_full().w(gpui::relative(pct)).bg(fill)),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(11.0))
                .line_height(px(14.0))
                .text_color(p.text_muted)
                .child(format_task_progress_of(done_tasks, total_tasks)),
        )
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

fn policy_toggle_badge(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    leading_icon: Option<gpui::AnyElement>,
    monospace: bool,
    active: bool,
    disabled: bool,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let hover_bg = if active {
        Rgba {
            a: 0.2,
            ..p.accent_primary
        }
    } else {
        p.bg_hover
    };
    let hover_border = if active {
        p.accent_primary
    } else {
        p.border_strong
    };
    let text_color = if active {
        p.accent_primary
    } else {
        p.text_secondary
    };
    div()
        .id(id)
        .h(px(26.0))
        .px(px(9.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(if active {
            p.accent_primary
        } else {
            p.border_hairline
        })
        .bg(if active {
            Rgba {
                a: 0.12,
                ..p.accent_primary
            }
        } else {
            p.bg_raised
        })
        .flex()
        .items_center()
        .gap(px(5.0))
        .text_size(px(if monospace { 10.5 } else { 11.0 }))
        .when(monospace, |el| el.font_family("Menlo"))
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(text_color)
        .whitespace_nowrap()
        .when(!disabled, |el| {
            el.cursor_pointer()
                .hover(move |s| s.bg(hover_bg).border_color(hover_border))
        })
        .when(disabled, |el| el.opacity(0.45))
        .when_some(leading_icon, |el, ic| el.child(ic))
        .when(active, |el| {
            el.child(icon(IconName::Check, p.accent_primary, px(11.0)))
        })
        .child(label.into())
}

fn picker_panel(id: impl Into<ElementId>, width: gpui::Pixels, p: &ThemeTokens) -> Stateful<Div> {
    div()
        .id(id)
        .occlude()
        .absolute()
        .top(px(32.0))
        .left(px(0.0))
        .w(width)
        .max_h(px(240.0))
        .overflow_y_scroll()
        .p(px(4.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(p.border_strong)
        .bg(ui_kit::popover_menu_bg(p))
        .shadow_md()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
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
        .map(|s| {
            let raw = agent_desk_core::metadata::effective_session_project_path(s).trim();
            if raw == "/" {
                "/".to_string()
            } else {
                raw.trim_end_matches('/').to_string()
            }
        })
        .filter(|s| !s.is_empty());
    let active_name = view.state.selected_project.clone().or_else(|| {
        active_session
            .map(|s| s.project_name.trim().to_string())
            .filter(|s| !s.is_empty())
    });
    (active_path, active_name)
}

fn project_choices(view: &AgentDeskView) -> Vec<(String, String)> {
    collect_project_choices(&view.state.snapshot.projects, &view.state.snapshot.sessions)
}

fn modal_segment_option(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    p: &ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_shrink_0()
        .px(px(10.0))
        .py(px(4.0))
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

fn short_model_label(model_id: &str) -> String {
    format_model_label(model_id, "")
}

fn find_latest_feature_run(
    engine: Option<&WorkflowEngine>,
    feature: &agent_desk_core::feature::Feature,
) -> Option<WorkflowRun> {
    let engine = engine?;
    let fid = feature.id.trim();
    if fid.is_empty() {
        return None;
    }
    let active_id = feature.active_run_id.trim();
    if !active_id.is_empty()
        && let Ok(run) = engine.get_run(active_id)
        && run.feature_id.trim() == fid
    {
        return Some(run);
    }
    engine
        .list_runs(None, None, None)
        .ok()?
        .into_iter()
        .filter(|run| {
            run.feature_id.trim() == fid && !run.is_feature_planning && !run.is_feature_spec_draft
        })
        .max_by_key(|run| (run.updated_at_ms, run.created_at_ms))
}

fn load_feature_detail_meta(
    fm: &FeatureManager,
    engine: Option<&WorkflowEngine>,
    feature: &agent_desk_core::feature::Feature,
) -> FeatureDetailMeta {
    let dirty_warning = fm.workspace_dirty_warning(&feature.id).ok().flatten();
    let dirty_files = if dirty_warning.is_some() {
        fm.workspace_dirty_files(&feature.id).unwrap_or_default()
    } else {
        Vec::new()
    };
    let (supervisor_events, run_evaluation_report) = find_latest_feature_run(engine, feature)
        .map(|run| (run.supervisor_events, run.evaluation_report))
        .unwrap_or_default();
    FeatureDetailMeta {
        dirty_warning,
        dirty_files,
        supervisor_events,
        run_evaluation_report,
    }
}

fn supervisor_kind_tone(kind: SupervisorEventKind) -> FeatureTone {
    match kind {
        SupervisorEventKind::PauseForUser => FeatureTone::Negative,
        SupervisorEventKind::FallbackAgent | SupervisorEventKind::InjectFixStep => {
            FeatureTone::Amber
        }
        SupervisorEventKind::AutoResolveConflict => FeatureTone::Positive,
        SupervisorEventKind::Retry => FeatureTone::Accent,
    }
}

impl AgentDeskView {
    /// Refreshes feature views from `EmbeddedServerHandle::feature_manager()` on a background thread.
    pub(crate) fn refresh_features_from_manager(&mut self, cx: &mut Context<Self>) {
        self.feature_refresh_generation = self.feature_refresh_generation.saturating_add(1);
        let generation = self.feature_refresh_generation;

        let Some(handle) = self.server_handle.as_ref() else {
            self.state.features.set_offline_unavailable(true);
            cx.notify();
            return;
        };
        let Some(fm) = handle.feature_manager() else {
            self.state.features.set_offline_unavailable(true);
            cx.notify();
            return;
        };
        let engine = handle.workflow_engine();
        let preferred_id = self.state.features.selected_feature_id.clone();

        self.state.features.set_offline_unavailable(false);
        self.state.features.loading = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let views = fm.list_views(None)?;
                    let meta = preferred_id
                        .as_deref()
                        .and_then(|id| views.iter().find(|v| v.feature.id == id))
                        .or_else(|| views.first())
                        .map(|view| {
                            (
                                view.feature.id.clone(),
                                load_feature_detail_meta(&fm, Some(&engine), &view.feature),
                            )
                        });
                    Ok::<_, FeatureError>((views, meta))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if generation != view.feature_refresh_generation {
                    return;
                }
                view.state.features.loading = false;
                match result {
                    Ok((views, meta)) => {
                        view.state.features.set_features(views);
                        if let Some((fid, detail)) = meta {
                            view.state.features.set_detail_meta(fid, detail);
                        }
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

    fn refresh_selected_feature_meta(&mut self, cx: &mut Context<Self>) {
        let Some(selected) = self
            .state
            .features
            .selected_feature()
            .map(|v| v.feature.clone())
        else {
            return;
        };
        let Some(handle) = self.server_handle.as_ref() else {
            return;
        };
        let Some(fm) = handle.feature_manager() else {
            return;
        };
        let engine = handle.workflow_engine();
        let generation = self.feature_refresh_generation;
        let fid = selected.id.clone();
        cx.spawn(async move |this, cx| {
            let meta = cx
                .background_executor()
                .spawn(async move { load_feature_detail_meta(&fm, Some(&engine), &selected) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if generation != view.feature_refresh_generation {
                    return;
                }
                view.state.features.set_detail_meta(fid, meta);
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_save_feature_policy(
        &mut self,
        feature_id: String,
        policy: ExecutionPolicy,
        cx: &mut Context<Self>,
    ) {
        let fid_ok = feature_id.clone();
        self.run_feature_manager_action(
            move |fm, _now_ms| {
                fm.update_feature_policy(&feature_id, policy)
                    .map(|f| Some(f.id))
            },
            move |view, _, _| {
                if view.state.features.selected_feature_id.as_deref() == Some(fid_ok.as_str()) {
                    view.state.features.reset_policy_draft();
                }
                view.state.features.action_notice = Some("Saved Orchestrator Policy.".to_string());
            },
            cx,
        );
    }

    pub(crate) fn handle_dag_canvas_save_layout(
        &mut self,
        feature_id: String,
        task_id: String,
        layout: agent_desk_core::workflow::WorkflowNodeLayout,
        cx: &mut Context<Self>,
    ) {
        if feature_id.trim().is_empty() {
            return;
        }
        self.run_feature_manager_action(
            move |fm, _now_ms| {
                fm.update_feature_task_layout(&feature_id, &task_id, Some(layout))
                    .map(|f| Some(f.id))
            },
            |_, _, _| {},
            cx,
        );
    }

    pub(crate) fn handle_dag_canvas_auto_layout(
        &mut self,
        feature_id: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self
            .state
            .features
            .features
            .iter()
            .find(|v| v.feature.id == feature_id)
            .cloned()
        {
            self.state.features.dag_canvas.auto_layout(&view.feature);
            cx.notify();
        }
        self.run_feature_manager_action(
            move |fm, _now_ms| {
                fm.reset_feature_task_layouts(&feature_id)
                    .map(|f| Some(f.id))
            },
            |_, _, _| {},
            cx,
        );
    }

    pub(crate) fn handle_dag_canvas_connect_wire(
        &mut self,
        feature_id: String,
        from_id: String,
        to_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self
            .state
            .features
            .features
            .iter()
            .find(|v| v.feature.id == feature_id)
            .and_then(|v| v.feature.tasks.iter().find(|t| t.id == to_id))
            .cloned()
        else {
            return;
        };
        let mut next_deps = target.depends_on;
        if !next_deps.iter().any(|d| d == &from_id) {
            next_deps.push(from_id);
        }
        self.handle_update_task_dag(feature_id, to_id, next_deps, target.fallback_agents, cx);
    }

    pub(crate) fn handle_dag_canvas_remove_edge(
        &mut self,
        feature_id: String,
        from_id: String,
        to_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self
            .state
            .features
            .features
            .iter()
            .find(|v| v.feature.id == feature_id)
            .and_then(|v| v.feature.tasks.iter().find(|t| t.id == to_id))
            .cloned()
        else {
            return;
        };
        let next_deps: Vec<String> = target
            .depends_on
            .into_iter()
            .filter(|d| d != &from_id)
            .collect();
        self.state.features.dag_canvas.selected_edge = None;
        self.handle_update_task_dag(feature_id, to_id, next_deps, target.fallback_agents, cx);
    }

    pub(crate) fn handle_dag_canvas_run_task(
        &mut self,
        feature_id: String,
        task_id: String,
        cx: &mut Context<Self>,
    ) {
        let active_run_id = self
            .state
            .features
            .features
            .iter()
            .find(|v| v.feature.id == feature_id)
            .map(|v| v.feature.active_run_id.clone())
            .unwrap_or_default();
        self.handle_feature_retry_task(
            feature_id,
            task_id,
            active_run_id,
            false,
            WorkflowRetrySessionMode::New,
            cx,
        );
    }

    fn handle_toggle_feature_aggregate_diff(&mut self, feature_id: String, cx: &mut Context<Self>) {
        if self.state.features.aggregate_diff_open
            && self.state.features.aggregate_diff_feature_id.as_deref() == Some(feature_id.as_str())
        {
            self.state.features.aggregate_diff_open = false;
            cx.notify();
            return;
        }
        let Some(handle) = self.server_handle.as_ref() else {
            self.state.features.aggregate_diff_error =
                Some(feature_offline_banner_text().to_string());
            self.state.features.aggregate_diff_open = true;
            self.state.features.aggregate_diff_feature_id = Some(feature_id);
            cx.notify();
            return;
        };
        let Some(fm) = handle.feature_manager() else {
            self.state.features.aggregate_diff_error =
                Some(feature_offline_banner_text().to_string());
            self.state.features.aggregate_diff_open = true;
            self.state.features.aggregate_diff_feature_id = Some(feature_id);
            cx.notify();
            return;
        };
        self.state.features.aggregate_diff_feature_id = Some(feature_id.clone());
        self.state.features.aggregate_diff_open = true;
        self.state.features.aggregate_diff_loading = true;
        self.state.features.aggregate_diff_error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let fid = feature_id.clone();
            let res = cx
                .background_executor()
                .spawn(async move { fm.feature_aggregate_diff(&fid) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.state.features.aggregate_diff_feature_id.as_deref()
                    != Some(feature_id.as_str())
                {
                    return;
                }
                view.state.features.aggregate_diff_loading = false;
                match res {
                    Ok(diff) => {
                        view.state.features.aggregate_diff = Some(diff);
                        view.state.features.aggregate_diff_error = None;
                    }
                    Err(err) => {
                        view.state.features.aggregate_diff = None;
                        view.state.features.aggregate_diff_error = Some(format_feature_error(&err));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_update_task_dag(
        &mut self,
        feature_id: String,
        task_id: String,
        depends_on: Vec<String>,
        fallback_agents: Vec<AgentType>,
        cx: &mut Context<Self>,
    ) {
        self.run_feature_manager_action(
            move |fm, _now_ms| {
                fm.update_feature_task_dag(&feature_id, &task_id, depends_on, fallback_agents)
                    .map(|f| Some(f.id))
            },
            |_, _, _| {},
            cx,
        );
    }

    fn handle_export_feature_template(
        &mut self,
        feature_id: String,
        template_name: String,
        cx: &mut Context<Self>,
    ) {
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

        self.state.features.action_pending = true;
        self.state.features.action_error = None;
        self.state.features.action_notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { fm.export_feature_template(&feature_id, &template_name) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.features.action_pending = false;
                match result {
                    Ok(tpl) => {
                        view.state.features.action_notice =
                            Some(format!("Saved template '{}' ({}).", tpl.name, tpl.id));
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

    fn handle_merge_feature_branch(
        &mut self,
        feature_id: String,
        feature_branch: String,
        base_branch: String,
        cx: &mut Context<Self>,
    ) {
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
        self.state.features.action_pending = true;
        self.state.features.action_error = None;
        self.state.features.action_notice = None;
        self.state.features.merge_conflict = None;
        self.feature_refresh_generation = self.feature_refresh_generation.saturating_add(1);
        cx.notify();

        let fid_for_conflict = feature_id.clone();
        let fbranch_for_conflict = feature_branch.clone();
        let bbranch_for_conflict = base_branch.clone();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let outcome = fm.merge_feature_branch_into_base(&feature_id)?;
                    let views = fm.list_views(None)?;
                    let meta = views.iter().find(|v| v.feature.id == feature_id).map(|v| {
                        (
                            v.feature.id.clone(),
                            load_feature_detail_meta(&fm, Some(&engine), &v.feature),
                        )
                    });
                    Ok::<_, FeatureError>((outcome, views, meta))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.features.action_pending = false;
                view.feature_refresh_generation = view.feature_refresh_generation.saturating_add(1);
                match result {
                    Ok((outcome, views, meta)) => {
                        view.state.features.set_features(views);
                        if let Some((fid, detail)) = meta {
                            view.state.features.set_detail_meta(fid, detail);
                        }
                        match format_merge_outcome(&outcome, &feature_branch, &base_branch) {
                            Ok(notice) => {
                                view.state.features.merge_conflict = None;
                                view.state.features.action_notice = Some(notice);
                            }
                            Err(conflict) => {
                                if let agent_desk_core::worktree::MergeOutcome::Conflict(summary) =
                                    outcome
                                {
                                    view.state.features.merge_conflict =
                                        Some(crate::feature_state::FeatureMergeConflictState {
                                            feature_id: fid_for_conflict,
                                            feature_branch: fbranch_for_conflict,
                                            base_branch: bbranch_for_conflict,
                                            summary,
                                        });
                                }
                                view.state.features.action_error = Some(conflict);
                            }
                        }
                        view.sync_feature_checkpoint_note_input(cx);
                        view.refresh_spotlight_if_open();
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

    fn handle_stash_feature_workspace(&mut self, feature_id: String, cx: &mut Context<Self>) {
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
        self.state.features.action_pending = true;
        self.state.features.action_error = None;
        self.state.features.action_notice = None;
        self.feature_refresh_generation = self.feature_refresh_generation.saturating_add(1);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let stashed = fm.stash_workspace_changes(&feature_id)?;
                    let views = fm.list_views(None)?;
                    let meta = views.iter().find(|v| v.feature.id == feature_id).map(|v| {
                        (
                            v.feature.id.clone(),
                            load_feature_detail_meta(&fm, Some(&engine), &v.feature),
                        )
                    });
                    Ok::<_, FeatureError>((stashed, views, meta))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.features.action_pending = false;
                view.feature_refresh_generation = view.feature_refresh_generation.saturating_add(1);
                match result {
                    Ok((stashed, views, meta)) => {
                        view.state.features.set_features(views);
                        if let Some((fid, detail)) = meta {
                            view.state.features.set_detail_meta(fid, detail);
                        }
                        view.state.features.action_notice = Some(match stashed {
                            Some(reference) => format!(
                                "Stashed uncommitted changes ({reference}). You can now merge into base."
                            ),
                            None => "Workspace is already clean.".to_string(),
                        });
                        view.sync_feature_checkpoint_note_input(cx);
                        view.refresh_spotlight_if_open();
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

    fn handle_stash_feature_file(
        &mut self,
        feature_id: String,
        rel_path: String,
        cx: &mut Context<Self>,
    ) {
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
        let display_path = rel_path.clone();
        self.state.features.action_pending = true;
        self.state.features.action_error = None;
        self.state.features.action_notice = None;
        self.feature_refresh_generation = self.feature_refresh_generation.saturating_add(1);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let stashed = fm.stash_workspace_file(&feature_id, &rel_path)?;
                    let views = fm.list_views(None)?;
                    let meta = views.iter().find(|v| v.feature.id == feature_id).map(|v| {
                        (
                            v.feature.id.clone(),
                            load_feature_detail_meta(&fm, Some(&engine), &v.feature),
                        )
                    });
                    Ok::<_, FeatureError>((stashed, views, meta))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.features.action_pending = false;
                view.feature_refresh_generation = view.feature_refresh_generation.saturating_add(1);
                match result {
                    Ok((stashed, views, meta)) => {
                        view.state.features.set_features(views);
                        if let Some((fid, detail)) = meta {
                            view.state.features.set_detail_meta(fid, detail);
                        }
                        view.state.features.action_notice = Some(match stashed {
                            Some(reference) => {
                                format!("Stashed '{display_path}' ({reference}).")
                            }
                            None => format!("No local changes to stash for '{display_path}'."),
                        });
                        view.sync_feature_checkpoint_note_input(cx);
                        view.refresh_spotlight_if_open();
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

    fn handle_discard_feature_file(
        &mut self,
        feature_id: String,
        rel_path: String,
        cx: &mut Context<Self>,
    ) {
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
        let display_path = rel_path.clone();
        self.state.features.action_pending = true;
        self.state.features.action_error = None;
        self.state.features.action_notice = None;
        self.feature_refresh_generation = self.feature_refresh_generation.saturating_add(1);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    fm.discard_workspace_file(&feature_id, &rel_path)?;
                    let views = fm.list_views(None)?;
                    let meta = views.iter().find(|v| v.feature.id == feature_id).map(|v| {
                        (
                            v.feature.id.clone(),
                            load_feature_detail_meta(&fm, Some(&engine), &v.feature),
                        )
                    });
                    Ok::<_, FeatureError>((views, meta))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.features.action_pending = false;
                view.feature_refresh_generation = view.feature_refresh_generation.saturating_add(1);
                match result {
                    Ok((views, meta)) => {
                        view.state.features.set_features(views);
                        if let Some((fid, detail)) = meta {
                            view.state.features.set_detail_meta(fid, detail);
                        }
                        view.state.features.action_notice =
                            Some(format!("Discarded changes in '{display_path}'."));
                        view.sync_feature_checkpoint_note_input(cx);
                        view.refresh_spotlight_if_open();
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

    fn handle_resolve_merge_conflict(
        &mut self,
        conflict: crate::feature_state::FeatureMergeConflictState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        let now_ms = now_epoch_ms();
        self.state.features.action_pending = true;
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    fm.start_merge_conflict_resolution(
                        &conflict.feature_id,
                        &conflict.summary.files,
                        conflict.summary.has_binary,
                        conflict.summary.has_delete_modify,
                        now_ms,
                    )
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.state.features.action_pending = false;
                match result {
                    Ok(session_id) => {
                        view.state.features.merge_conflict = None;
                        view.state.features.action_error = None;
                        view.state.features.action_notice = Some(format!(
                            "Started conflict resolution session ({session_id})."
                        ));
                        view.handle_open_feature_session(&session_id, false, window, cx);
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

    fn handle_fix_evaluate_failure(
        &mut self,
        feature_id: String,
        evaluation_report: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        let now_ms = now_epoch_ms();
        self.state.features.action_pending = true;
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    fm.start_evaluate_fix_session(&feature_id, &evaluation_report, now_ms)
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.state.features.action_pending = false;
                match result {
                    Ok(session_id) => {
                        view.state.features.action_error = None;
                        view.state.features.action_notice =
                            Some(format!("Started fix session ({session_id})."));
                        view.handle_open_feature_session(&session_id, false, window, cx);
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

    fn handle_re_evaluate_feature(&mut self, feature_id: String, cx: &mut Context<Self>) {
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
        let now_ms = now_epoch_ms();
        self.state.features.action_pending = true;
        self.state.features.action_error = None;
        self.state.features.action_notice = Some("Running evaluate commands...".to_string());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { fm.re_evaluate_feature(&feature_id, now_ms) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.features.action_pending = false;
                match result {
                    Ok(outcome) => {
                        view.state.features.action_error = None;
                        view.state.features.action_notice = Some(if outcome.passed {
                            "Re-evaluation passed.".to_string()
                        } else {
                            "Re-evaluation finished with failures.".to_string()
                        });
                        view.refresh_features_from_manager(cx);
                    }
                    Err(err) => {
                        view.state.features.action_notice = None;
                        view.state.features.action_error = Some(format_feature_error(&err));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_create_feature_pr(
        &mut self,
        feature_id: String,
        feature_branch: String,
        base_branch: String,
        cx: &mut Context<Self>,
    ) {
        let head = feature_branch.trim().to_string();
        let base = base_branch.trim().to_string();
        let Some(gf) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            self.state.features.action_notice =
                Some("Open Pull Requests (gitforge) to create a PR.".to_string());
            self.open_pull_requests_view(true, cx);
            return;
        };
        if head.is_empty() {
            self.state.features.action_notice = Some(
                "No feature_branch available to create a PR — opening Pull Requests.".to_string(),
            );
            self.open_pull_requests_view(true, cx);
            return;
        }
        let Some(view) = self
            .state
            .features
            .features
            .iter()
            .find(|v| v.feature.id == feature_id)
            .cloned()
        else {
            return;
        };
        let eval_report = if !view.feature.evaluation_report.trim().is_empty() {
            view.feature.evaluation_report.clone()
        } else {
            self.state
                .features
                .detail_meta
                .get(&feature_id)
                .map(|m| m.run_evaluation_report.clone())
                .unwrap_or_default()
        };
        let pr_title = view.feature.title.trim().to_string();
        let pr_body = crate::feature_state::build_feature_pr_body(&view.feature, &eval_report);
        let ws = view.feature.workspace_path.trim().to_string();

        self.state.features.action_pending = true;
        self.state.features.action_error = None;
        self.state.features.action_notice =
            Some(format!("Pushing branch {head} and creating PR..."));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let remote_out = std::process::Command::new("git")
                        .args(["-C", &ws, "remote", "get-url", "origin"])
                        .output()
                        .map_err(|e| format!("Failed to read git remote origin: {e}"))?;
                    if !remote_out.status.success() {
                        return Err("Repository has no 'origin' remote to create a PR.".to_string());
                    }
                    let remote_url = String::from_utf8_lossy(&remote_out.stdout).to_string();
                    let full_name =
                        crate::feature_state::normalize_remote_repo_full_name(&remote_url)
                            .ok_or_else(|| {
                                format!("Could not parse owner/repo from remote: {remote_url}")
                            })?;
                    let watched = gf
                        .list_watched_repos()
                        .into_iter()
                        .find(|r| r.full_name.eq_ignore_ascii_case(&full_name))
                        .ok_or_else(|| {
                            format!(
                                "Repository '{full_name}' is not tracked in GitForge. Add it in the Pull Requests tab."
                            )
                        })?;

                    let target_base = if !base.is_empty() {
                        base
                    } else if !watched.default_branch.trim().is_empty() {
                        watched.default_branch.trim().to_string()
                    } else {
                        "main".to_string()
                    };

                    let push_out = std::process::Command::new("git")
                        .args(["-C", &ws, "push", "-u", "origin", &head])
                        .output()
                        .map_err(|e| format!("Failed to run git push: {e}"))?;
                    if !push_out.status.success() {
                        let stderr = String::from_utf8_lossy(&push_out.stderr);
                        return Err(format!("git push failed: {}", stderr.trim()));
                    }

                    let created = gf
                        .create_pr(
                            &watched.id,
                            &agent_desk_core::gitforge::models::PRCreateInput {
                                title: if pr_title.is_empty() {
                                    head.clone()
                                } else {
                                    pr_title
                                },
                                body: pr_body,
                                head_branch: head,
                                base_branch: target_base,
                                draft: false,
                            },
                        )
                        .map_err(|e| e.to_string())?;
                    Ok(created)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.features.action_pending = false;
                match res {
                    Ok(pr) => {
                        view.state.features.action_error = None;
                        view.state.features.action_notice =
                            Some(format!("Created PR #{}: {}", pr.number, pr.html_url));
                        view.sync_gitforge_snapshot(cx);
                    }
                    Err(err_msg) => {
                        view.state.features.action_notice = None;
                        view.state.features.action_error = Some(err_msg);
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
        let current_key = self
            .state
            .features
            .selected_feature()
            .and_then(active_checkpoint_note_key);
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

    pub(crate) fn handle_open_feature_session(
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
            self.request_diff_summary_load(sid, false, cx);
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
        let fallback_selected = self.state.features.selected_feature_id.clone();

        self.state.features.set_offline_unavailable(false);
        self.state.features.action_pending = true;
        self.state.features.action_error = None;
        self.state.features.action_notice = None;
        self.feature_refresh_generation = self.feature_refresh_generation.saturating_add(1);
        let now_ms = now_epoch_ms();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let selected_id = action(&fm, now_ms)?;
                    let views = fm.list_views(None)?;
                    let target_id = selected_id.as_deref().or(fallback_selected.as_deref());
                    let meta = target_id
                        .and_then(|id| views.iter().find(|v| v.feature.id == id))
                        .or_else(|| views.first())
                        .map(|v| {
                            (
                                v.feature.id.clone(),
                                load_feature_detail_meta(&fm, Some(&engine), &v.feature),
                            )
                        });
                    Ok::<_, FeatureError>((selected_id, views, meta))
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.features.action_pending = false;
                view.feature_refresh_generation = view.feature_refresh_generation.saturating_add(1);
                match result {
                    Ok((selected_id, views, meta)) => {
                        view.state.features.set_features(views);
                        if let Some(ref fid) = selected_id {
                            view.state.features.select_feature(fid.clone());
                        }
                        if let Some((fid, detail)) = meta {
                            view.state.features.set_detail_meta(fid, detail);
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
        let meta_engine = engine.clone();
        let preferred_id = self.state.features.selected_feature_id.clone();

        self.state.features.set_offline_unavailable(false);
        self.state.features.action_pending = true;
        self.state.features.action_error = None;
        self.state.features.action_notice = None;
        self.feature_refresh_generation = self.feature_refresh_generation.saturating_add(1);
        let now_ms = now_epoch_ms();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    action(&engine, now_ms).map_err(FeatureError::from)?;
                    let views = fm.list_views(None)?;
                    let meta = preferred_id
                        .as_deref()
                        .and_then(|id| views.iter().find(|v| v.feature.id == id))
                        .or_else(|| views.first())
                        .map(|v| {
                            (
                                v.feature.id.clone(),
                                load_feature_detail_meta(&fm, Some(&meta_engine), &v.feature),
                            )
                        });
                    Ok::<_, FeatureError>((views, meta))
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.features.action_pending = false;
                view.feature_refresh_generation = view.feature_refresh_generation.saturating_add(1);
                match result {
                    Ok((views, meta)) => {
                        view.state.features.set_features(views);
                        if let Some((fid, detail)) = meta {
                            view.state.features.set_detail_meta(fid, detail);
                        }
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
        let choices = project_choices(self);
        let (project_name, workspace_path) = resolve_initial_project_selection(
            self.state.selected_project.as_deref(),
            self.state.active_session(),
            &choices,
        );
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
    pub(crate) fn render_features_view(&self, now_ms: i64, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let ui = &self.state.features;
        let (active_path, active_name) = active_project_context(self);
        let filtered = ui.filtered_features(active_path.as_deref(), active_name.as_deref());
        let active_banners = ui.active_banners();

        let mut root = div()
            .relative()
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
            );

        let master_list = self.render_feature_master_list(&filtered, now_ms, p, cx);
        let detail_pane = self.render_feature_detail_pane(p, cx);

        let mut col3 = div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden();

        if ui.offline_unavailable {
            col3 = col3.child(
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
            let active_conflict = ui
                .merge_conflict
                .clone()
                .filter(|c| ui.selected_feature_id.as_deref() == Some(c.feature_id.as_str()));
            let resolve_pending = ui.action_pending;
            col3 = col3.child(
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
                    .when_some(active_conflict, |banner, conflict| {
                        banner.child(
                            compact_button(
                                "feat-resolve-conflict-btn",
                                "Resolve with Agent",
                                true,
                                false,
                                resolve_pending,
                                p,
                            )
                            .when(!resolve_pending, |btn| {
                                btn.on_click(cx.listener(move |this, _, window, cx| {
                                    this.handle_resolve_merge_conflict(
                                        conflict.clone(),
                                        window,
                                        cx,
                                    );
                                }))
                            }),
                        )
                    })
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
                            this.state.features.merge_conflict = None;
                            cx.notify();
                        })),
                    ),
            );
        }

        if let Some(ref notice) = ui.action_notice {
            col3 = col3.child(
                div()
                    .mx(px(16.0))
                    .mt(px(8.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.status_positive_border)
                    .bg(p.status_positive_surface)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .text_size(px(12.0))
                    .text_color(p.status_positive_ink)
                    .child(div().flex_1().min_w(px(0.0)).child(notice.clone()))
                    .child(
                        ui_kit::with_tooltip(
                            ui_kit::icon_button(
                                "feat-dismiss-notice-btn",
                                IconName::X,
                                px(22.0),
                                px(13.0),
                                false,
                                p,
                            ),
                            "Dismiss notice",
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.features.action_notice = None;
                            cx.notify();
                        })),
                    ),
            );
        }

        if !active_banners.is_empty() {
            col3 = col3.child(self.render_active_feature_banner(&active_banners, p, cx));
        }

        col3 = col3.child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .flex()
                .flex_col()
                .child(detail_pane),
        );

        let mut columns = div().flex_1().min_h(px(0.0)).w_full().flex().flex_row();

        if !ui.sidebar_collapsed {
            columns = columns
                .child(self.render_feature_sidebar_pane(
                    active_path.as_deref(),
                    active_name.as_deref(),
                    p,
                    cx,
                ))
                .child(
                    ui_kit::column_resize_handle(
                        "column-resize-sidebar",
                        self.column_drag.is_some_and(|drag| {
                            drag.column == crate::shell_layout::ResizeColumn::Sidebar
                        }),
                        p,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                            this.on_column_resize_down(
                                crate::shell_layout::ResizeColumn::Sidebar,
                                event,
                                cx,
                            );
                        }),
                    ),
                );
        }

        columns = columns
            .child(master_list)
            .child(
                ui_kit::column_resize_handle(
                    "column-resize-inbox",
                    self.column_drag.is_some_and(|drag| {
                        drag.column == crate::shell_layout::ResizeColumn::Inbox
                    }),
                    p,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                        this.on_column_resize_down(
                            crate::shell_layout::ResizeColumn::Inbox,
                            event,
                            cx,
                        );
                    }),
                ),
            )
            .child(col3);

        root = root.child(columns);

        if ui.new_modal_open {
            root = root.child(
                div()
                    .id("feat-new-modal-backdrop")
                    .occlude()
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .w_full()
                    .h_full()
                    .bg(crate::theme::modal_backdrop_color(self.state.theme.mode, p))
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(24.0))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if this.state.features.open_menu != FeatureMenuState::None {
                                this.state.features.close_menu();
                            } else {
                                this.state.features.new_modal_open = false;
                            }
                            cx.notify();
                        }),
                    )
                    .child(self.render_new_feature_panel(p, cx)),
            );
        }

        root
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
                let confirm_task_id = entry.confirm_task_id.clone().unwrap_or_default();
                let confirm_run_id = entry.active_run_id.clone();
                let is_checkpoint_confirm = entry.is_checkpoint_confirm;
                actions = actions.child(
                    compact_button(
                        gpui::ElementId::Name(format!("feat-banner-confirm-{fid}").into()),
                        "Confirm",
                        true,
                        false,
                        disabled,
                        p,
                    )
                    .when(!disabled, |btn| {
                        btn.on_click(cx.listener(move |this, _, _, cx| {
                            this.state.features.select_feature(confirm_fid.clone());
                            this.sync_feature_checkpoint_note_input(cx);
                            this.refresh_selected_feature_meta(cx);
                            this.handle_feature_confirm_next(
                                confirm_fid.clone(),
                                confirm_task_id.clone(),
                                confirm_run_id.clone(),
                                is_checkpoint_confirm,
                                cx,
                            );
                        }))
                    }),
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
                        this.state.features.select_feature(fid_jump.clone());
                        this.sync_feature_checkpoint_note_input(cx);
                        this.refresh_selected_feature_meta(cx);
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

    fn render_feature_sidebar_pane(
        &self,
        active_project_path: Option<&str>,
        active_project_name: Option<&str>,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ui = &self.state.features;
        let all_selected = ui.selected_project_name.is_none();
        let feat_summary = top_bar_feature_indicators(&ui.features);

        let projects: Vec<_> = self
            .state
            .snapshot
            .projects
            .iter()
            .filter(|proj| !proj.name.trim().is_empty())
            .collect();

        let mut col = div()
            .id("feat-sidebar-scroll")
            .w(px(self.state.shell_layout.sidebar_width))
            .flex_shrink_0()
            .h_full()
            .bg(p.bg_deep)
            .overflow_y_scroll()
            .overflow_x_hidden()
            .px(px(10.0))
            .pt(px(8.0))
            .pb(px(6.0))
            .flex()
            .flex_col()
            .gap(px(2.0));

        if self.state.selected_session_id.is_some() {
            col = col.child(
                ui_kit::sidebar_row(
                    "feat-back-to-chat-btn",
                    Some(ui_kit::SidebarRowLeading::Icon {
                        name: IconName::ArrowLeft,
                        accent: None,
                    }),
                    "Back to chat",
                    None,
                    false,
                    None,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
                })),
            );
        }

        for filter in FeatureStatusFilter::ALL {
            let active = ui.status_filter == filter;
            let count =
                ui.count_features_for_status(filter, active_project_path, active_project_name);
            let (label, icon_name) = match filter {
                FeatureStatusFilter::All => ("All features", IconName::Layers),
                FeatureStatusFilter::Active => ("Active", IconName::Activity),
                FeatureStatusFilter::Draft => ("Draft", IconName::Pencil),
                FeatureStatusFilter::Done => ("Done", IconName::CheckCircle),
            };
            let (count_arg, trailing) = if filter == FeatureStatusFilter::Active && count > 0 {
                let dot_color = if feat_summary.has_waiting_confirm {
                    p.accent_amber
                } else if ui.offline_unavailable {
                    p.text_muted
                } else {
                    p.status_positive
                };
                (
                    None,
                    Some(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(div().size(px(6.0)).rounded_full().bg(dot_color))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(if active { p.text_primary } else { p.text_muted })
                                    .child(count.to_string()),
                            )
                            .into_any_element(),
                    ),
                )
            } else {
                (Some(count), None)
            };

            col = col.child(
                ui_kit::sidebar_row(
                    gpui::ElementId::Name(format!("feat-filter-status-{}", filter.label()).into()),
                    Some(ui_kit::SidebarRowLeading::Icon {
                        name: icon_name,
                        accent: None,
                    }),
                    label,
                    count_arg,
                    active,
                    trailing,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.features.status_filter = filter;
                    cx.notify();
                })),
            );
        }

        col = col
            .child(div().mt(px(8.0)).child(ui_kit::section_header(
                "feat-sidebar-section-projects",
                "Projects",
                false,
                Some(SharedString::from(projects.len().to_string())),
                None,
                p,
            )))
            .child(
                ui_kit::sidebar_row(
                    "feat-sidebar-proj-all",
                    Some(ui_kit::SidebarRowLeading::Icon {
                        name: IconName::Layers,
                        accent: None,
                    }),
                    "All projects",
                    Some(ui.features.len()),
                    all_selected,
                    None,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.state.features.selected_project_name = None;
                    this.state.features.project_filter = FeatureProjectFilter::AllProjects;
                    cx.notify();
                })),
            );

        for (idx, proj) in projects.into_iter().enumerate() {
            let active = ui
                .selected_project_name
                .as_deref()
                .is_some_and(|sel| sel.trim().eq_ignore_ascii_case(proj.name.trim()));
            let count = ui.count_features_for_project(&proj.path, &proj.name);
            let icon_name =
                crate::sidebar_view::project_icon_name(&self.state.project_appearance, &proj.name);
            let accent =
                crate::sidebar_view::project_color_name(&self.state.project_appearance, &proj.name)
                    .map(|c| crate::theme::label_color_tokens(c, self.state.theme.mode).dot);
            let proj_name = proj.name.clone();

            col = col.child(
                ui_kit::sidebar_row(
                    ("feat-sidebar-proj", idx),
                    Some(ui_kit::SidebarRowLeading::Icon {
                        name: icon_name,
                        accent,
                    }),
                    proj.name.clone(),
                    (count > 0).then_some(count),
                    active,
                    None,
                    p,
                )
                .on_click(cx.listener(move |this, _e, _w, cx| {
                    this.state.features.selected_project_name = Some(proj_name.clone());
                    this.state.features.project_filter = FeatureProjectFilter::AllProjects;
                    cx.notify();
                })),
            );
        }

        col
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
            px(220.0),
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
            px(300.0),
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

    fn render_project_picker_menu(
        &self,
        id_prefix: &'static str,
        projects: &[(String, String)],
        selected_path: &str,
        home_dir: Option<&str>,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let selected_norm = agent_desk_core::metadata::normalize_project_path(selected_path);
        let mut panel = picker_panel(
            gpui::ElementId::Name(format!("{id_prefix}-panel").into()),
            px(460.0),
            p,
        );
        if projects.is_empty() {
            return panel.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .child("No workspaces available."),
            );
        }
        for (idx, (name, path)) in projects.iter().enumerate() {
            let p_name = name.clone();
            let p_path = path.clone();
            let selected = !selected_norm.is_empty()
                && agent_desk_core::metadata::normalize_project_path(path) == selected_norm;
            let short = display_short_path(path, home_dir);
            panel = panel.child(
                picker_option_row(
                    gpui::ElementId::Name(format!("{id_prefix}-{idx}").into()),
                    Some(icon(IconName::Folder, p.text_muted, px(13.0)).into_any_element()),
                    name.clone(),
                    Some(short),
                    selected,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.features.new_draft.project_name = p_name.clone();
                    this.state.features.new_draft.workspace_path = p_path.clone();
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
        let home_dir = std::env::var("HOME").ok();
        let models = self.state.models_for_agent(&draft.default_agent);
        let open_menu = &self.state.features.open_menu;
        let project_menu_open = *open_menu == FeatureMenuState::NewProjectPicker;
        let agent_menu_open = *open_menu == FeatureMenuState::NewAgentPicker;
        let model_menu_open = *open_menu == FeatureMenuState::NewModelPicker;

        let selected_project_norm =
            agent_desk_core::metadata::normalize_project_path(&draft.workspace_path);
        let (selected_project_label, selected_project_path) = projects
            .iter()
            .find(|(_, path)| {
                !selected_project_norm.is_empty()
                    && agent_desk_core::metadata::normalize_project_path(path)
                        == selected_project_norm
            })
            .map(|(name, path)| (name.clone(), path.clone()))
            .unwrap_or_else(|| {
                let label = if !draft.project_name.trim().is_empty() {
                    draft.project_name.trim().to_string()
                } else if !draft.workspace_path.trim().is_empty() {
                    draft
                        .workspace_path
                        .trim_end_matches('/')
                        .rsplit('/')
                        .next()
                        .unwrap_or(&draft.workspace_path)
                        .to_string()
                } else {
                    "Select a workspace...".to_string()
                };
                (label, draft.workspace_path.clone())
            });
        let selected_short_path = if selected_project_path.trim().is_empty() {
            String::new()
        } else {
            display_short_path(&selected_project_path, home_dir.as_deref())
        };
        let can_pick_project = !disabled && !projects.is_empty();

        let project_trigger = div()
            .id("feat-new-project-trigger")
            .w_full()
            .h(px(34.0))
            .px(px(10.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(if project_menu_open {
                p.accent_primary
            } else {
                p.border_strong
            })
            .bg(if project_menu_open {
                p.bg_hover
            } else {
                p.bg_raised
            })
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .when(can_pick_project, |el| {
                el.cursor_pointer().hover(move |s| s.bg(p.bg_hover))
            })
            .when(!can_pick_project, |el| el.opacity(0.6))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(can_pick_project, |el| {
                el.on_click(cx.listener(|this, _, _, cx| {
                    this.state
                        .features
                        .toggle_menu(FeatureMenuState::NewProjectPicker);
                    cx.notify();
                }))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(icon(IconName::Folder, p.text_muted, px(13.5)).flex_shrink_0())
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if selected_project_path.trim().is_empty() {
                                p.text_muted
                            } else {
                                p.text_primary
                            })
                            .child(selected_project_label),
                    )
                    .when(!selected_short_path.is_empty(), |el| {
                        el.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(p.text_muted)
                                .child(selected_short_path),
                        )
                    }),
            )
            .child(icon(IconName::ChevronDown, p.text_muted, px(13.0)).flex_shrink_0());

        let project_anchor =
            div()
                .relative()
                .w_full()
                .child(project_trigger)
                .when(project_menu_open, |el| {
                    el.child(deferred(self.render_project_picker_menu(
                        "feat-new-project-opt",
                        &projects,
                        &draft.workspace_path,
                        home_dir.as_deref(),
                        p,
                        cx,
                    )))
                });

        let model_label = resolve_selected_model_label(&draft.default_model, models);
        let agent_trigger = dropdown_trigger(
            "feat-new-agent-trigger",
            agent_logo(&draft.default_agent, p.text_secondary, px(13.5)).into_any_element(),
            draft.default_agent.display_name().to_string(),
            agent_menu_open,
            disabled,
            p,
        )
        .w_full()
        .h(px(32.0))
        .justify_between()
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
            icon(IconName::Cpu, p.text_muted, px(13.5)).into_any_element(),
            model_label,
            model_menu_open,
            disabled,
            p,
        )
        .w_full()
        .h(px(32.0))
        .justify_between()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!disabled, |el| {
            el.on_click(cx.listener(|this, _, _, cx| {
                this.state
                    .features
                    .toggle_menu(FeatureMenuState::NewModelPicker);
                cx.notify();
            }))
        });

        let agent_anchor =
            div()
                .relative()
                .w_full()
                .child(agent_trigger)
                .when(agent_menu_open, |el| {
                    el.child(deferred(self.render_agent_picker_menu(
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
                    )))
                });

        let model_anchor =
            div()
                .relative()
                .w_full()
                .child(model_trigger)
                .when(model_menu_open, |el| {
                    el.child(deferred(self.render_model_picker_menu(
                        "feat-new-model-opt",
                        &draft.default_agent,
                        &draft.default_model,
                        p,
                        |this, model_id, _cx| {
                            this.state.features.new_draft.default_model = model_id;
                        },
                        cx,
                    )))
                });

        let start_mode_hint = match draft.start_mode {
            FeatureStartMode::Brainstorm => "Explore requirements with AI before writing a plan.",
            FeatureStartMode::QuickPlan => "Skip brainstorm and generate a task plan right away.",
            FeatureStartMode::Manual => "Create the feature and add tasks manually.",
        };

        div()
            .id("feat-new-panel")
            .w(px(620.0))
            .max_w_full()
            .max_h(px(680.0))
            .overflow_y_scroll()
            .p(px(20.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(15.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("New Feature"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(p.text_muted)
                                    .child("Plan and run a feature on a repository workspace."),
                            ),
                    )
                    .child(
                        ui_kit::with_tooltip(
                            ui_kit::icon_button(
                                "feat-new-close-btn",
                                IconName::X,
                                px(26.0),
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
                    .gap(px(5.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_secondary)
                                    .child("Title"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.text_muted)
                                    .child("Optional — AI can name it"),
                            ),
                    )
                    .child(self.feat_title_input.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("Requirement"),
                    )
                    .child(self.feat_req_input.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("Workspace"),
                    )
                    .child(project_anchor),
            )
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_secondary)
                                    .child("Agent"),
                            )
                            .child(agent_anchor),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_secondary)
                                    .child("Model"),
                            )
                            .child(model_anchor),
                    ),
            )
            .child(
                div()
                    .p(px(12.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_secondary)
                                            .child("Start mode"),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(2.0))
                                            .p(px(2.0))
                                            .rounded(px(7.0))
                                            .border_1()
                                            .border_color(p.border_hairline)
                                            .bg(p.bg_card)
                                            .child(
                                                modal_segment_option(
                                                    "feat-new-start-brainstorm",
                                                    "Brainstorm",
                                                    draft.start_mode
                                                        == FeatureStartMode::Brainstorm,
                                                    p,
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.state.features.new_draft.start_mode =
                                                        FeatureStartMode::Brainstorm;
                                                    cx.notify();
                                                })),
                                            )
                                            .child(
                                                modal_segment_option(
                                                    "feat-new-start-quick",
                                                    "Quick Plan",
                                                    draft.start_mode == FeatureStartMode::QuickPlan,
                                                    p,
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.state.features.new_draft.start_mode =
                                                        FeatureStartMode::QuickPlan;
                                                    cx.notify();
                                                })),
                                            )
                                            .child(
                                                modal_segment_option(
                                                    "feat-new-start-manual",
                                                    "Manual",
                                                    draft.start_mode == FeatureStartMode::Manual,
                                                    p,
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.state.features.new_draft.start_mode =
                                                        FeatureStartMode::Manual;
                                                    cx.notify();
                                                })),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.text_muted)
                                    .child(start_mode_hint),
                            ),
                    )
                    .child(
                        div()
                            .pt(px(10.0))
                            .border_t_1()
                            .border_color(p.border_hairline)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_secondary)
                                            .child("Advance"),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(2.0))
                                            .p(px(2.0))
                                            .rounded(px(7.0))
                                            .border_1()
                                            .border_color(p.border_hairline)
                                            .bg(p.bg_card)
                                            .child(
                                                modal_segment_option(
                                                    "feat-new-mode-confirm",
                                                    "Confirm",
                                                    draft.advance_mode
                                                        == FeatureAdvanceMode::Confirm,
                                                    p,
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.state.features.new_draft.advance_mode =
                                                        FeatureAdvanceMode::Confirm;
                                                    cx.notify();
                                                })),
                                            )
                                            .child(
                                                modal_segment_option(
                                                    "feat-new-mode-auto",
                                                    "Auto",
                                                    draft.advance_mode == FeatureAdvanceMode::Auto,
                                                    p,
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.state.features.new_draft.advance_mode =
                                                        FeatureAdvanceMode::Auto;
                                                    cx.notify();
                                                })),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_secondary)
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
                    ),
            )
            .child(
                div()
                    .pt(px(12.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        compact_button("feat-new-cancel-btn", "Cancel", false, false, false, p)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.features.new_modal_open = false;
                                this.state.features.close_menu();
                                cx.notify();
                            })),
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
            )
    }

    fn render_feature_master_list(
        &self,
        filtered: &[&FeatureView],
        now_ms: i64,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let ui = &self.state.features;
        let selected_id = ui.selected_feature_id.as_deref();
        let mode = self.state.theme.mode;

        let (header_title, header_icon) = match ui.status_filter {
            FeatureStatusFilter::All => ("All features", IconName::Layers),
            FeatureStatusFilter::Active => ("Active", IconName::Activity),
            FeatureStatusFilter::Draft => ("Draft", IconName::Pencil),
            FeatureStatusFilter::Done => ("Done", IconName::CheckCircle),
        };
        let header_title = ui
            .selected_project_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|proj| proj.trim().to_string())
            .unwrap_or_else(|| header_title.to_string());

        let refresh_btn = ui_kit::with_tooltip(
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
        }));

        let new_btn = ui_kit::with_tooltip(
            ui_kit::icon_button(
                "feat-new-btn",
                IconName::Plus,
                px(28.0),
                px(16.0),
                ui.new_modal_open,
                p,
            ),
            if ui.offline_unavailable {
                "New feature (offline)"
            } else {
                "New feature"
            },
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
        });

        let header = div()
            .h(px(50.0))
            .px(px(12.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .flex_shrink_0()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(icon(header_icon, p.text_muted, px(14.0)).flex_shrink_0())
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(header_title),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.5))
                            .text_color(p.text_muted)
                            .child(format!("{}", filtered.len())),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .flex_shrink_0()
                    .child(refresh_btn)
                    .child(new_btn),
            );

        let mut list = div()
            .id("feat-master-scroll")
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&self.feat_list_scroll)
            .flex()
            .flex_col();

        if filtered.is_empty() {
            list = list.p(px(10.0)).child(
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
            return div()
                .w(px(self.state.shell_layout.inbox_width))
                .flex_shrink_0()
                .h_full()
                .bg(p.bg_session_list)
                .flex()
                .flex_col()
                .child(header)
                .child(list);
        }

        for view in filtered {
            let fid = view.feature.id.clone();
            let selected = selected_id == Some(fid.as_str());
            let tone = feature_status_tone(view.progress.status);
            let (card_bg, accent_bar_color, hover_bg) =
                feature_card_palette(view.progress.status, selected, mode, p);
            let rel_time = format_relative_time(view.feature.updated_at_ms, now_ms);
            let emphasize_title = selected || view.progress.status.is_active();

            // Row 1 (optional): project label — hidden when filtered to a single project.
            let proj = view.feature.project_name.trim();
            let project_row = if ui.selected_project_name.is_none() && !proj.is_empty() {
                let proj_icon = project_icon_name(&self.state.project_appearance, proj);
                let p_dot = match project_color_name(&self.state.project_appearance, proj) {
                    Some(c) => label_color_tokens(c, mode).dot,
                    None => p.text_muted,
                };
                Some(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.5))
                        .flex_shrink_0()
                        .min_w(px(0.0))
                        .child(icon(proj_icon, p_dot, px(11.0)).flex_shrink_0())
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.0))
                                .line_height(px(14.0))
                                .text_color(p.text_muted)
                                .child(proj.to_string()),
                        ),
                )
            } else {
                None
            };

            // Row 2: title (wrapped in a flex row so GPUI doesn't cache a 0px ellipsis truncation).
            let title_row = div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .w_full()
                .min_w(px(0.0))
                .overflow_hidden()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(13.0))
                        .line_height(px(18.0))
                        .font_weight(if emphasize_title {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(p.text_primary)
                        .child(view.feature.title.clone()),
                );

            // Row 2b (optional): single-line description preview from requirement.
            let description_row = format_feature_description_preview(&view.feature.requirement)
                .map(|desc| {
                    div()
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .w_full()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(11.5))
                                .line_height(px(15.0))
                                .text_color(if selected {
                                    p.text_secondary
                                } else {
                                    p.text_muted
                                })
                                .child(desc),
                        )
                });

            // Row 3: Time · Status · Progress (+ agent logo on the right).
            let mut meta_left = div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .flex()
                .items_center()
                .gap(px(6.0));

            if !rel_time.is_empty() {
                meta_left = meta_left.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(11.0))
                        .line_height(px(14.0))
                        .text_color(if selected {
                            p.text_secondary
                        } else {
                            p.text_muted
                        })
                        .child(rel_time),
                );
            }

            meta_left = meta_left.child(compact_status_pill(
                feature_status_label(view.progress.status),
                tone,
                p,
            ));

            if view.progress.total_tasks > 0 {
                meta_left = meta_left.child(task_progress_indicator(
                    view.progress.done_tasks,
                    view.progress.total_tasks,
                    view.progress.percent,
                    p,
                ));
            }

            let meta_row = div()
                .flex()
                .items_center()
                .justify_between()
                .flex_shrink_0()
                .gap(px(6.0))
                .w_full()
                .child(meta_left)
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .child(agent_logo(
                            &view.feature.default_agent,
                            p.text_secondary,
                            px(12.5),
                        )),
                );

            // Row 4 (optional): active task summary line when running.
            let current_task_line = view
                .progress
                .current_task_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && view.progress.status.is_active())
                .map(|t| {
                    let is_running = view.progress.status == FeatureStatus::Running;
                    div()
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .gap(px(6.0))
                        .w_full()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .child(ui_kit::status_dot(
                            if is_running {
                                p.status_positive
                            } else {
                                p.accent_amber
                            },
                            px(6.0),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(11.5))
                                .line_height(px(15.0))
                                .text_color(if is_running {
                                    p.status_positive_ink
                                } else {
                                    p.text_muted
                                })
                                .child(t.to_string()),
                        )
                });

            let card = div()
                .id(gpui::ElementId::Name(format!("feat-card-{fid}").into()))
                .relative()
                .flex_shrink_0()
                .overflow_hidden()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .border_b_1()
                .border_color(p.border_hairline)
                .bg(card_bg)
                .hover(move |s| s.bg(hover_bg))
                .cursor_pointer()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .when_some(accent_bar_color, |el, bar_color| {
                    el.child(
                        div()
                            .absolute()
                            .top(px(0.0))
                            .bottom(px(0.0))
                            .left(px(0.0))
                            .w(px(3.0))
                            .bg(bar_color),
                    )
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.features.select_feature(fid.clone());
                    this.state.features.pending_delete_feature_id = None;
                    this.state.features.close_task_editor();
                    this.state.features.close_menu();
                    this.sync_feature_checkpoint_note_input(cx);
                    this.refresh_selected_feature_meta(cx);
                    cx.notify();
                }))
                .when_some(project_row, |el, row| el.child(row))
                .child(title_row)
                .when_some(description_row, |el, row| el.child(row))
                .child(meta_row)
                .when_some(current_task_line, |el, line| el.child(line));

            list = list.child(card);
        }

        div()
            .w(px(self.state.shell_layout.inbox_width))
            .flex_shrink_0()
            .h_full()
            .bg(p.bg_session_list)
            .flex()
            .flex_col()
            .child(header)
            .child(list)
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

        let agent_anchor = div()
            .relative()
            .child(agent_trigger)
            .when(detail_agent_open, |el| {
                let target_fid = fid_agent_menu.clone();
                el.child(deferred(self.render_agent_picker_menu(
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
                )))
            });

        let model_anchor = div()
            .relative()
            .child(model_trigger)
            .when(detail_model_open, |el| {
                let target_fid = fid_model_menu.clone();
                el.child(deferred(self.render_model_picker_menu(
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
                )))
            });

        let settings_card = div().flex().flex_col().gap(px(6.0)).child(
            div()
                .px(px(12.0))
                .py(px(8.0))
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
                        .child(agent_anchor)
                        .child(model_anchor),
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
                                    .when(!busy, |el| {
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
                                    }),
                                )
                                .child(
                                    segment_chip(
                                        "feat-detail-mode-auto",
                                        "Auto",
                                        feature.advance_mode == FeatureAdvanceMode::Auto,
                                        p,
                                    )
                                    .when(!busy, |el| {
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
                                    }),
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
                                    .when(!busy, |el| {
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
                                    }),
                                ),
                        ),
                ),
        )
        .child(
            div()
                .px(px(12.0))
                .pb(px(8.0))
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_size(px(11.0))
                .text_color(if is_run_busy {
                    p.accent_amber_ink
                } else {
                    p.text_muted
                })
                .when(is_run_busy, |el| {
                    el.child(icon(IconName::AlertTriangle, p.accent_amber_ink, px(12.0)).flex_shrink_0())
                })
                .child(if is_run_busy {
                    "Mode changes apply to new workflow runs only; the active run keeps its existing checkpoints."
                } else {
                    "Confirm pauses after each task for review; Auto runs tasks continuously. Auto-Approve controls agent permissions separately."
                }),
        );

        // Collapsible Requirement section
        let req_section = self.render_requirement_section(view, busy, p, cx);

        // Orchestration metadata (dirty warning, supervisor banner, evaluation report)
        let meta = ui.selected_detail_meta();
        let has_dag = is_dag_mode(&feature.tasks);
        let dirty_warning =
            format_dirty_workspace_warning(meta.and_then(|m| m.dirty_warning.as_deref()), has_dag);
        let dirty_fid = feature.id.clone();
        let supervisor_banner = meta
            .and_then(|m| build_supervisor_banner(&m.supervisor_events, ui.supervisor_expanded));
        let run_eval_report = meta.map(|m| m.run_evaluation_report.as_str()).unwrap_or("");
        let eval_summary = build_evaluate_result_summary(
            view,
            run_eval_report,
            meta.and_then(|m| m.dirty_warning.as_deref()),
        );
        let show_template_in_policy = eval_summary.is_none() && !feature.tasks.is_empty();

        let policy_panel =
            self.render_orchestrator_policy_panel(view, busy, show_template_in_policy, p, cx);
        let eval_card = eval_summary.as_ref().map(|summary| {
            self.render_evaluate_result_card(view, summary, busy, is_run_busy, p, cx)
        });

        // Tasks section (grouped by DAG Wave)
        let tasks_section = self.render_tasks_section(view, busy, is_run_busy, p, cx);

        div()
            .id("feat-detail-scroll")
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.feat_detail_scroll)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .pb(px(12.0))
                    .border_b_1()
                    .border_color(p.border_hairline)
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
                            .gap(px(5.0))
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
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.0))
                                    .text_size(px(11.5))
                                    .text_color(p.text_muted)
                                    .child(feature.project_name.clone())
                                    .child("·")
                                    .child(div().w(px(110.0)).flex_shrink_0().child(progress_bar(
                                        progress.percent,
                                        tone,
                                        p,
                                    )))
                                    .child(format!(
                                        "{} tasks",
                                        format_progress_summary(
                                            progress.done_tasks,
                                            progress.total_tasks,
                                            progress.percent
                                        )
                                    )),
                            ),
                    )
                    .child(header_actions),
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
            .when_some(dirty_warning, |el, warning| {
                let stash_fid = dirty_fid.clone();
                el.child(
                    div()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(p.accent_amber_border)
                        .bg(p.accent_amber_surface)
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(12.0))
                        .text_color(p.accent_amber_ink)
                        .child(icon(IconName::AlertTriangle, p.accent_amber_ink, px(14.0)))
                        .child(div().flex_1().min_w(px(180.0)).child(warning))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    compact_button(
                                        "feat-dirty-stash-btn",
                                        "Stash Changes",
                                        false,
                                        false,
                                        busy || is_run_busy,
                                        p,
                                    )
                                    .when(
                                        !(busy || is_run_busy),
                                        |btn| {
                                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                                this.handle_stash_feature_workspace(
                                                    stash_fid.clone(),
                                                    cx,
                                                );
                                            }))
                                        },
                                    ),
                                )
                                .child(
                                    compact_button(
                                        "feat-dirty-refresh-btn",
                                        "Refresh",
                                        false,
                                        false,
                                        busy,
                                        p,
                                    )
                                    .when(!busy, |btn| {
                                        btn.on_click(cx.listener(|this, _, _, cx| {
                                            this.refresh_features_from_manager(cx);
                                        }))
                                    }),
                                ),
                        ),
                )
            })
            .when_some(supervisor_banner, |el, banner| {
                el.child(self.render_supervisor_banner(&banner, p, cx))
            })
            .child(
                div()
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .flex()
                    .flex_col()
                    .child(settings_card)
                    .child(policy_panel)
                    .child(req_section),
            )
            .when_some(eval_card, |el, card| el.child(card))
            .when(!feature.confirmed, |el| {
                el.child(self.render_brainstorm_spec_section(view, busy, p, cx))
            })
            .child(tasks_section)
            .into_any_element()
    }

    fn render_supervisor_banner(
        &self,
        banner: &SupervisorBannerView,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let latest_kind = banner
            .entries
            .first()
            .map(|e| e.kind)
            .unwrap_or(SupervisorEventKind::Retry);
        let latest_tone = supervisor_kind_tone(latest_kind);
        let (_, border, _) = tone_colors(latest_tone, p);

        let mut card = div()
            .px(px(12.0))
            .py(px(9.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(border)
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
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(7.0))
                            .child(icon(IconName::Activity, p.text_secondary, px(13.5)))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("Supervisor"),
                            )
                            .child(status_badge(banner.latest_kind_label, latest_tone, p))
                            .when(!banner.latest_step_id.is_empty(), |el| {
                                el.child(status_badge(
                                    format!("step: {}", banner.latest_step_id),
                                    FeatureTone::Neutral,
                                    p,
                                ))
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(11.5))
                                    .text_color(p.text_secondary)
                                    .truncate()
                                    .child(banner.latest_message.clone()),
                            ),
                    )
                    .child(
                        compact_button(
                            "feat-supervisor-toggle-btn",
                            banner.toggle_label.clone(),
                            false,
                            false,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.features.toggle_supervisor_expanded();
                            cx.notify();
                        })),
                    ),
            );

        if banner.expanded {
            let mut log = div()
                .pt(px(6.0))
                .border_t_1()
                .border_color(p.border_hairline)
                .flex()
                .flex_col()
                .gap(px(5.0));
            for entry in &banner.entries {
                let row_tone = supervisor_kind_tone(entry.kind);
                log = log.child(
                    div()
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(p.bg_raised)
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(7.0))
                        .child(status_badge(entry.kind_label, row_tone, p))
                        .when(!entry.step_id.is_empty(), |el| {
                            el.child(
                                div()
                                    .font_family("Menlo")
                                    .text_size(px(10.5))
                                    .text_color(p.text_muted)
                                    .child(entry.step_id.clone()),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(11.5))
                                .text_color(p.text_secondary)
                                .child(entry.message.clone()),
                        ),
                );
            }
            card = card.child(log);
        }

        card
    }

    fn render_orchestrator_policy_panel(
        &self,
        view: &FeatureView,
        busy: bool,
        show_template_btn: bool,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let feature = &view.feature;
        let fid = feature.id.clone();
        let expanded = self.state.features.policy_panel_expanded;
        let saved = &feature.execution_policy;
        let draft = self
            .state
            .features
            .policy_draft
            .as_ref()
            .filter(|_| {
                self.state.features.policy_draft_feature_id.as_deref() == Some(feature.id.as_str())
            })
            .cloned()
            .unwrap_or_else(|| ExecutionPolicyDraft::from_policy(saved));
        let policy = &draft.policy;
        let dirty = draft.is_dirty(saved);
        let summary_text = format_policy_summary(policy);

        let mut panel = div()
            .px(px(12.0))
            .py(px(8.0))
            .border_t_1()
            .border_color(if dirty {
                p.accent_primary
            } else {
                p.border_hairline
            })
            .when(dirty, |el| el.bg(p.bg_raised))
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
                    .child(
                        div()
                            .id("feat-policy-toggle")
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(7.0))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.features.toggle_policy_panel();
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
                            .child(icon(IconName::Sliders, p.text_secondary, px(13.5)))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("Orchestrator Policy"),
                            )
                            .child(status_badge(summary_text, FeatureTone::Neutral, p))
                            .when(dirty, |el| {
                                el.child(status_badge("Unsaved", FeatureTone::Amber, p))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when(show_template_btn, |el| {
                                let tpl_fid = fid.clone();
                                let tpl_name = default_template_name(&feature.title);
                                el.child(
                                    compact_button(
                                        "feat-policy-save-template-btn",
                                        "Save as Template",
                                        false,
                                        false,
                                        busy,
                                        p,
                                    )
                                    .when(!busy, |btn| {
                                        btn.on_click(cx.listener(move |this, _, _, cx| {
                                            this.handle_export_feature_template(
                                                tpl_fid.clone(),
                                                tpl_name.clone(),
                                                cx,
                                            );
                                        }))
                                    }),
                                )
                            })
                            .when(dirty, |el| {
                                el.child(
                                    compact_button(
                                        "feat-policy-reset-btn",
                                        "Reset",
                                        false,
                                        false,
                                        busy,
                                        p,
                                    )
                                    .when(!busy, |btn| {
                                        btn.on_click(cx.listener(|this, _, _, cx| {
                                            this.state.features.reset_policy_draft();
                                            cx.notify();
                                        }))
                                    }),
                                )
                            })
                            .when(dirty || expanded, |el| {
                                let save_fid = fid.clone();
                                let next_policy = draft.build_policy();
                                let save_disabled = busy || !dirty;
                                el.child(
                                    compact_button(
                                        "feat-policy-save-btn",
                                        "Save Policy",
                                        dirty,
                                        false,
                                        save_disabled,
                                        p,
                                    )
                                    .when(
                                        !save_disabled,
                                        |btn| {
                                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                                this.handle_save_feature_policy(
                                                    save_fid.clone(),
                                                    next_policy.clone(),
                                                    cx,
                                                );
                                            }))
                                        },
                                    ),
                                )
                            }),
                    ),
            );

        if !expanded {
            return panel;
        }

        // Row 1: Autonomy Level (L1/L2/L3), FailurePolicy, max_concurrency stepper
        let mut autonomy_group = div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .p(px(2.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised);
        for level in [
            AutonomyLevel::Conservative,
            AutonomyLevel::Bounded,
            AutonomyLevel::High,
        ] {
            let active = policy.autonomy_level == level;
            let short = autonomy_level_short_label(level);
            let tooltip = autonomy_level_label(level);
            autonomy_group = autonomy_group.child(ui_kit::with_tooltip(
                segment_chip(
                    gpui::ElementId::Name(format!("feat-policy-autonomy-{short}").into()),
                    short,
                    active,
                    p,
                )
                .when(!busy, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        this.state.features.sync_policy_draft();
                        if let Some(ref mut d) = this.state.features.policy_draft {
                            d.set_autonomy_level(level);
                        }
                        cx.notify();
                    }))
                }),
                tooltip,
                p,
            ));
        }

        let mut failure_group = div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .p(px(2.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised);
        for fp in [FailurePolicy::ContinueIndependent, FailurePolicy::FailFast] {
            let active = policy.failure_policy == fp;
            let label = failure_policy_label(fp);
            failure_group = failure_group.child(
                segment_chip(
                    gpui::ElementId::Name(format!("feat-policy-failure-{label}").into()),
                    label,
                    active,
                    p,
                )
                .when(!busy, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        this.state.features.sync_policy_draft();
                        if let Some(ref mut d) = this.state.features.policy_draft {
                            d.set_failure_policy(fp);
                        }
                        cx.notify();
                    }))
                }),
            );
        }

        let dec_disabled = busy || policy.max_concurrency <= MIN_CONCURRENCY;
        let inc_disabled = busy || policy.max_concurrency >= MAX_CONCURRENCY;
        let concurrency_ctrl =
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child("Concurrency"),
                )
                .child(
                    compact_button("feat-policy-conc-dec", "−", false, false, dec_disabled, p)
                        .when(!dec_disabled, |btn| {
                            btn.on_click(cx.listener(|this, _, _, cx| {
                                this.state.features.sync_policy_draft();
                                if let Some(ref mut d) = this.state.features.policy_draft {
                                    d.step_max_concurrency(-1);
                                }
                                cx.notify();
                            }))
                        }),
                )
                .child(
                    div()
                        .min_w(px(22.0))
                        .text_center()
                        .font_family("Menlo")
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child(policy.max_concurrency.to_string()),
                )
                .child(
                    compact_button("feat-policy-conc-inc", "+", false, false, inc_disabled, p)
                        .when(!inc_disabled, |btn| {
                            btn.on_click(cx.listener(|this, _, _, cx| {
                                this.state.features.sync_policy_draft();
                                if let Some(ref mut d) = this.state.features.policy_draft {
                                    d.step_max_concurrency(1);
                                }
                                cx.notify();
                            }))
                        }),
                );

        // Row 2: AI Review + Auto-resolve minor conflicts toggles
        let toggles_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(14.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.text_muted)
                            .child("AI Review"),
                    )
                    .child(
                        ui_kit::toggle_switch("feat-policy-ai-review", policy.enable_ai_review, p)
                            .when(!busy, |el| {
                                el.on_click(cx.listener(|this, _, _, cx| {
                                    this.state.features.sync_policy_draft();
                                    if let Some(ref mut d) = this.state.features.policy_draft {
                                        d.toggle_ai_review();
                                    }
                                    cx.notify();
                                }))
                            }),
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
                            .child("Auto-resolve minor conflicts"),
                    )
                    .child(
                        ui_kit::toggle_switch(
                            "feat-policy-auto-resolve",
                            policy.allow_auto_resolve_minor_conflicts,
                            p,
                        )
                        .when(!busy, |el| {
                            el.on_click(cx.listener(|this, _, _, cx| {
                                this.state.features.sync_policy_draft();
                                if let Some(ref mut d) = this.state.features.policy_draft {
                                    d.toggle_auto_resolve_minor_conflicts();
                                }
                                cx.notify();
                            }))
                        }),
                    ),
            );

        // Row 2: Fallback agents badges (with agent logos)
        let fallback_count = policy.fallback_agents.len();
        let mut fallback_chips = div().flex().flex_wrap().items_center().gap(px(6.0));
        for (idx, agent) in INTEGRATED_CODING_AGENTS.iter().enumerate() {
            let active = policy.fallback_agents.contains(agent);
            let next_agent = agent.clone();
            let logo_color = if active {
                p.accent_primary
            } else {
                p.text_secondary
            };
            fallback_chips = fallback_chips.child(
                policy_toggle_badge(
                    gpui::ElementId::named_usize("feat-policy-fallback", idx),
                    agent.display_name(),
                    Some(agent_logo(agent, logo_color, px(11.5)).into_any_element()),
                    false,
                    active,
                    busy,
                    p,
                )
                .when(!busy, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        this.state.features.sync_policy_draft();
                        if let Some(ref mut d) = this.state.features.policy_draft {
                            d.toggle_fallback_agent(next_agent.clone());
                        }
                        cx.notify();
                    }))
                }),
            );
        }
        let fallback_label = if fallback_count > 0 {
            format!("Fallback agents ({fallback_count})")
        } else {
            "Fallback agents".to_string()
        };
        let fallback_row = div()
            .pt(px(8.0))
            .border_t_1()
            .border_color(p.border_hairline)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_muted)
                    .child(fallback_label),
            )
            .child(fallback_chips);

        // Row 3: Evaluate commands badges (presets + custom persisted commands)
        let eval_count = policy.evaluate_commands.len();
        let mut cmd_list = div().flex().flex_wrap().items_center().gap(px(6.0));
        for (idx, preset) in EVALUATE_COMMAND_PRESETS.iter().enumerate() {
            let active = policy.evaluate_commands.iter().any(|c| c.trim() == *preset);
            cmd_list = cmd_list.child(
                policy_toggle_badge(
                    gpui::ElementId::named_usize("feat-policy-eval-preset", idx),
                    *preset,
                    None,
                    true,
                    active,
                    busy,
                    p,
                )
                .when(!busy, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        this.state.features.sync_policy_draft();
                        if let Some(ref mut d) = this.state.features.policy_draft {
                            d.toggle_evaluate_command(preset);
                        }
                        cx.notify();
                    }))
                }),
            );
        }
        for (idx, custom) in policy.evaluate_commands.iter().enumerate() {
            if EVALUATE_COMMAND_PRESETS
                .iter()
                .any(|preset| *preset == custom.trim())
            {
                continue;
            }
            let cmd_remove = custom.clone();
            cmd_list = cmd_list.child(
                policy_toggle_badge(
                    gpui::ElementId::named_usize("feat-policy-eval-custom", idx),
                    format!("{custom} ×"),
                    None,
                    true,
                    true,
                    busy,
                    p,
                )
                .when(!busy, |btn| {
                    btn.on_click(cx.listener(move |this, _, _, cx| {
                        this.state.features.sync_policy_draft();
                        if let Some(ref mut d) = this.state.features.policy_draft {
                            d.remove_evaluate_command(&cmd_remove);
                        }
                        cx.notify();
                    }))
                }),
            );
        }
        let eval_label = if eval_count > 0 {
            format!("Evaluate commands ({eval_count})")
        } else {
            "Evaluate commands".to_string()
        };

        panel = panel
            .child(
                div()
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.0))
                    .child(autonomy_group)
                    .child(failure_group)
                    .child(concurrency_ctrl)
                    .child(toggles_row),
            )
            .child(fallback_row)
            .child(
                div()
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_muted)
                            .child(eval_label),
                    )
                    .child(cmd_list),
            );

        panel
    }

    fn render_evaluate_result_card(
        &self,
        view: &FeatureView,
        summary: &EvaluateResultSummary,
        busy: bool,
        is_run_busy: bool,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let fid = view.feature.id.clone();
        let status_tone = match summary.passed {
            Some(true) => FeatureTone::Positive,
            Some(false) => FeatureTone::Negative,
            None => FeatureTone::Neutral,
        };
        let branch_label = if !summary.feature_branch.is_empty() && !summary.base_branch.is_empty()
        {
            Some(format!(
                "{} → {}",
                summary.feature_branch, summary.base_branch
            ))
        } else if summary.is_merged
            && !summary.merged_branch.is_empty()
            && !summary.base_branch.is_empty()
        {
            Some(format!(
                "{} → {}",
                summary.merged_branch, summary.base_branch
            ))
        } else if !summary.feature_branch.is_empty() {
            Some(summary.feature_branch.clone())
        } else if summary.is_merged && !summary.base_branch.is_empty() {
            Some(summary.base_branch.clone())
        } else {
            None
        };

        let fid_diff = view.feature.id.clone();
        let has_feature_branch = !summary.feature_branch.trim().is_empty();
        let diff_disabled = !summary.can_view_diff && !has_feature_branch;
        let diff_sid = summary.diff_session_id.clone();
        let diff_tooltip = if has_feature_branch {
            "View combined diff between base_branch and feature_branch"
        } else if summary.can_view_diff {
            "View combined diff"
        } else {
            "No run session yet to view diff"
        };
        let show_agg_diff = self.state.features.aggregate_diff_open
            && self.state.features.aggregate_diff_feature_id.as_deref()
                == Some(view.feature.id.as_str());
        let agg_diff = self.state.features.aggregate_diff.clone();
        let agg_diff_loading = self.state.features.aggregate_diff_loading;
        let agg_diff_error = self.state.features.aggregate_diff_error.clone();

        let pr_fid = view.feature.id.clone();
        let pr_branch = summary.feature_branch.clone();
        let pr_base = summary.base_branch.clone();

        let merge_disabled = busy || is_run_busy || !summary.can_merge;
        let merge_fid = fid.clone();
        let merge_branch = summary.feature_branch.clone();
        let merge_base = summary.base_branch.clone();
        let merge_tooltip = merge_disabled_tooltip(summary);
        let dirty_warning_text = self
            .state
            .features
            .selected_detail_meta()
            .and_then(|m| m.dirty_warning.as_deref());
        let dirty_files = self
            .state
            .features
            .selected_detail_meta()
            .map(|m| m.dirty_files.as_slice())
            .unwrap_or(&[]);
        let merge_blockers = collect_merge_blockers(summary, dirty_warning_text, busy, is_run_busy);
        let blocker_diff_sid = diff_sid.clone();
        let blocker_fid = fid.clone();

        let tpl_fid = fid.clone();
        let tpl_name = summary.template_name_default.clone();
        let eval_failed = summary.passed == Some(false);
        let fix_fid = fid.clone();
        let reeval_fid = fid;
        let fix_report = summary.report.clone();
        let fix_disabled = busy || is_run_busy;
        let (eval_icon, eval_icon_color) = match summary.passed {
            Some(true) => (IconName::CheckCircle, p.status_positive_ink),
            Some(false) => (IconName::XCircle, p.status_negative_ink),
            None => (IconName::CheckCircle, p.text_secondary),
        };

        div()
            .p(px(12.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(match summary.passed {
                Some(true) => p.status_positive_border,
                Some(false) => p.status_negative_border,
                None => p.border_hairline,
            })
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
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(7.0))
                            .child(icon(eval_icon, eval_icon_color, px(13.5)))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("Evaluate Result"),
                            )
                            .child(status_badge(summary.status_label, status_tone, p))
                            .when(summary.is_merged, |el| {
                                el.child(status_badge("Merged", FeatureTone::Positive, p))
                            })
                            .when_some(branch_label, |el, br| {
                                el.child(status_badge(br, FeatureTone::Accent, p))
                            }),
                    ),
            )
            .child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .when(summary.report.is_empty(), |el| {
                        el.text_size(px(11.0))
                            .line_height(px(16.0))
                            .text_color(p.text_muted)
                            .child("No evaluation report recorded yet.")
                    })
                    .when(!summary.report.is_empty(), |el| {
                        el.child(render_markdown_compact(
                            &summary.report,
                            &format!("feat-eval-report-{}", view.feature.id),
                            p,
                            p.text_secondary,
                        ))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .when(eval_failed, |el| {
                        let fix_fid = fix_fid.clone();
                        let fix_report = fix_report.clone();
                        el.child(ui_kit::with_tooltip(
                            compact_button(
                                "feat-eval-fix-btn",
                                "Fix with Agent",
                                true,
                                false,
                                fix_disabled,
                                p,
                            )
                            .when(!fix_disabled, |btn| {
                                btn.on_click(cx.listener(move |this, _, window, cx| {
                                    this.handle_fix_evaluate_failure(
                                        fix_fid.clone(),
                                        fix_report.clone(),
                                        window,
                                        cx,
                                    );
                                }))
                            }),
                            "Open a new agent session with the failing evaluation output to fix it",
                            p,
                        ))
                    })
                    .child(ui_kit::with_tooltip(
                        compact_button(
                            "feat-eval-reeval-btn",
                            "Re-evaluate",
                            false,
                            false,
                            fix_disabled,
                            p,
                        )
                        .when(!fix_disabled, |btn| {
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                this.handle_re_evaluate_feature(reeval_fid.clone(), cx);
                            }))
                        }),
                        "Re-run the feature's evaluate commands and refresh the report",
                        p,
                    ))
                    .child(ui_kit::with_tooltip(
                        compact_button(
                            "feat-eval-diff-btn",
                            "View Diff",
                            false,
                            false,
                            diff_disabled,
                            p,
                        )
                        .when(!diff_disabled, |btn| {
                            btn.on_click(cx.listener(move |this, _, window, cx| {
                                if has_feature_branch {
                                    this.handle_toggle_feature_aggregate_diff(fid_diff.clone(), cx);
                                } else if let Some(ref sid) = diff_sid {
                                    this.handle_open_feature_session(sid, true, window, cx);
                                }
                            }))
                        }),
                        diff_tooltip,
                        p,
                    ))
                    .child(
                        compact_button("feat-eval-pr-btn", "Create PR", false, false, busy, p)
                            .when(!busy, |btn| {
                                btn.on_click(cx.listener(move |this, _, _, cx| {
                                    this.handle_create_feature_pr(
                                        pr_fid.clone(),
                                        pr_branch.clone(),
                                        pr_base.clone(),
                                        cx,
                                    );
                                }))
                            }),
                    )
                    .child(ui_kit::with_tooltip(
                        compact_button(
                            "feat-eval-merge-btn",
                            "Merge into Base",
                            summary.can_merge,
                            false,
                            merge_disabled,
                            p,
                        )
                        .when(!merge_disabled, |btn| {
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                this.handle_merge_feature_branch(
                                    merge_fid.clone(),
                                    merge_branch.clone(),
                                    merge_base.clone(),
                                    cx,
                                );
                            }))
                        }),
                        merge_tooltip,
                        p,
                    ))
                    .child(
                        compact_button(
                            "feat-eval-template-btn",
                            "Save as Template",
                            false,
                            false,
                            busy,
                            p,
                        )
                        .when(!busy, |btn| {
                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                this.handle_export_feature_template(
                                    tpl_fid.clone(),
                                    tpl_name.clone(),
                                    cx,
                                );
                            }))
                        }),
                    ),
            )
            .when(!merge_blockers.is_empty(), |el| {
                let mut rows = div().flex().flex_col().gap(px(6.0));
                for (idx, blocker) in merge_blockers.iter().enumerate() {
                    let mut actions = div().flex().flex_shrink_0().items_center().gap(px(6.0));
                    match blocker.kind {
                        MergeBlockerKind::DirtyWorkspace => {
                            let stash_fid = blocker_fid.clone();
                            actions = actions
                                .child(
                                    compact_button(
                                        ElementId::Name(
                                            format!("feat-merge-blocker-stash-{idx}").into(),
                                        ),
                                        "Stash Changes",
                                        false,
                                        false,
                                        busy || is_run_busy,
                                        p,
                                    )
                                    .when(
                                        !(busy || is_run_busy),
                                        |btn| {
                                            btn.on_click(cx.listener(move |this, _, _, cx| {
                                                this.handle_stash_feature_workspace(
                                                    stash_fid.clone(),
                                                    cx,
                                                );
                                            }))
                                        },
                                    ),
                                )
                                .child(
                                    compact_button(
                                        ElementId::Name(
                                            format!("feat-merge-blocker-refresh-{idx}").into(),
                                        ),
                                        "Refresh",
                                        false,
                                        false,
                                        busy,
                                        p,
                                    )
                                    .when(!busy, |btn| {
                                        btn.on_click(cx.listener(|this, _, _, cx| {
                                            this.refresh_features_from_manager(cx);
                                        }))
                                    }),
                                );
                        }
                        MergeBlockerKind::SameBranch => {
                            let row_fid = blocker_fid.clone();
                            let row_sid = blocker_diff_sid.clone();
                            actions = actions
                                .when(!diff_disabled, |row| {
                                    row.child(
                                        compact_button(
                                            ElementId::Name(
                                                format!("feat-merge-blocker-diff-{idx}").into(),
                                            ),
                                            "View Diff",
                                            false,
                                            false,
                                            false,
                                            p,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                if has_feature_branch {
                                                    this.handle_toggle_feature_aggregate_diff(
                                                        row_fid.clone(),
                                                        cx,
                                                    );
                                                } else if let Some(ref sid) = row_sid {
                                                    this.handle_open_feature_session(
                                                        sid, true, window, cx,
                                                    );
                                                }
                                            }),
                                        ),
                                    )
                                })
                                .child(
                                    compact_button(
                                        ElementId::Name(
                                            format!("feat-merge-blocker-refresh-{idx}").into(),
                                        ),
                                        "Refresh",
                                        false,
                                        false,
                                        busy,
                                        p,
                                    )
                                    .when(!busy, |btn| {
                                        btn.on_click(cx.listener(|this, _, _, cx| {
                                            this.refresh_features_from_manager(cx);
                                        }))
                                    }),
                                );
                        }
                        MergeBlockerKind::MissingBranches => {
                            actions = actions.child(
                                compact_button(
                                    ElementId::Name(
                                        format!("feat-merge-blocker-refresh-{idx}").into(),
                                    ),
                                    "Refresh",
                                    false,
                                    false,
                                    busy,
                                    p,
                                )
                                .when(!busy, |btn| {
                                    btn.on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_features_from_manager(cx);
                                    }))
                                }),
                            );
                        }
                        MergeBlockerKind::Busy => {
                            actions = actions.child(compact_button(
                                ElementId::Name(format!("feat-merge-blocker-wait-{idx}").into()),
                                "Waiting...",
                                false,
                                false,
                                true,
                                p,
                            ));
                        }
                    }

                    rows = rows.child(
                        div()
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_card)
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(180.0))
                                            .flex()
                                            .items_start()
                                            .gap(px(6.0))
                                            .child(icon(
                                                IconName::AlertTriangle,
                                                p.accent_amber_ink,
                                                px(13.0),
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(1.5))
                                                    .child(
                                                        div()
                                                            .text_size(px(11.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(p.text_primary)
                                                            .child(blocker.title),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .line_height(px(15.0))
                                                            .text_color(p.text_muted)
                                                            .child(blocker.detail.clone()),
                                                    ),
                                            ),
                                    )
                                    .child(actions),
                            )
                            .when(
                                blocker.kind == MergeBlockerKind::DirtyWorkspace
                                    && !dirty_files.is_empty(),
                                |card| {
                                    const MAX_VISIBLE_DIRTY_FILES: usize = 20;
                                    let mut file_list = div()
                                        .pt(px(4.0))
                                        .border_t_1()
                                        .border_color(p.border_hairline)
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.0));
                                    for (fidx, file) in dirty_files
                                        .iter()
                                        .take(MAX_VISIBLE_DIRTY_FILES)
                                        .enumerate()
                                    {
                                        let stash_fid = blocker_fid.clone();
                                        let stash_path = file.path.clone();
                                        let discard_fid = blocker_fid.clone();
                                        let discard_path = file.path.clone();
                                        let disabled = busy || is_run_busy;
                                        let status_tone = if file.status == "??" {
                                            FeatureTone::Amber
                                        } else if file.status.contains('D') {
                                            FeatureTone::Negative
                                        } else {
                                            FeatureTone::Accent
                                        };
                                        file_list = file_list.child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(3.5))
                                                .rounded(px(4.0))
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
                                                        .child(status_badge(
                                                            file.status.clone(),
                                                            status_tone,
                                                            p,
                                                        ))
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w(px(0.0))
                                                                .truncate()
                                                                .text_size(px(11.0))
                                                                .text_color(p.text_primary)
                                                                .child(file.path.clone()),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_shrink_0()
                                                        .items_center()
                                                        .gap(px(4.0))
                                                        .child(
                                                            compact_button(
                                                                ElementId::Name(
                                                                    format!(
                                                                        "feat-dirty-file-stash-{idx}-{fidx}"
                                                                    )
                                                                    .into(),
                                                                ),
                                                                "Stash",
                                                                false,
                                                                false,
                                                                disabled,
                                                                p,
                                                            )
                                                            .when(!disabled, |btn| {
                                                                btn.on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.handle_stash_feature_file(
                                                                            stash_fid.clone(),
                                                                            stash_path.clone(),
                                                                            cx,
                                                                        );
                                                                    },
                                                                ))
                                                            }),
                                                        )
                                                        .child(
                                                            compact_button(
                                                                ElementId::Name(
                                                                    format!(
                                                                        "feat-dirty-file-discard-{idx}-{fidx}"
                                                                    )
                                                                    .into(),
                                                                ),
                                                                "Discard",
                                                                false,
                                                                true,
                                                                disabled,
                                                                p,
                                                            )
                                                            .when(!disabled, |btn| {
                                                                btn.on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.handle_discard_feature_file(
                                                                            discard_fid.clone(),
                                                                            discard_path.clone(),
                                                                            cx,
                                                                        );
                                                                    },
                                                                ))
                                                            }),
                                                        ),
                                                ),
                                        );
                                    }
                                    if dirty_files.len() > MAX_VISIBLE_DIRTY_FILES {
                                        let remaining =
                                            dirty_files.len().saturating_sub(MAX_VISIBLE_DIRTY_FILES);
                                        file_list = file_list.child(
                                            div()
                                                .px(px(6.0))
                                                .text_size(px(10.5))
                                                .text_color(p.text_muted)
                                                .child(format!(
                                                    "... and {remaining} more uncommitted file(s)"
                                                )),
                                        );
                                    }
                                    card.child(file_list)
                                },
                            ),
                    );
                }

                el.child(
                    div()
                        .p(px(10.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.accent_amber_border)
                        .bg(p.accent_amber_surface)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.accent_amber_ink)
                                .child(format!(
                                    "Merge into Base is blocked by {} issue{}:",
                                    merge_blockers.len(),
                                    if merge_blockers.len() == 1 { "" } else { "s" }
                                )),
                        )
                        .child(rows),
                )
            })
            .when(show_agg_diff, |el| {
                let mut panel = div()
                    .mt(px(6.0))
                    .p(px(10.0))
                    .rounded(px(8.0))
                    .bg(p.bg_page)
                    .border_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .flex_col()
                    .gap(px(6.0));
                if agg_diff_loading {
                    panel =
                        panel.child(div().text_size(px(11.0)).text_color(p.text_muted).child(
                            "Loading unified diff between base_branch and feature_branch...",
                        ));
                } else if let Some(ref err_msg) = agg_diff_error {
                    panel = panel.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.status_negative_ink)
                            .child(err_msg.clone()),
                    );
                } else if let Some(ref d) = agg_diff {
                    panel = panel
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child(format!("{}..{}", d.base_branch, d.feature_branch)),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(p.text_secondary)
                                        .child(format!(
                                            "{} files · +{} / -{}",
                                            d.file_count, d.additions, d.deletions
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .id("feat-agg-diff-scroll")
                                .max_h(px(300.0))
                                .overflow_y_scroll()
                                .p(px(8.0))
                                .rounded(px(6.0))
                                .bg(p.bg_deep)
                                .text_size(px(10.5))
                                .text_color(p.text_secondary)
                                .child(if d.diff.trim().is_empty() {
                                    "No differences between the two branches.".to_string()
                                } else {
                                    d.diff.clone()
                                }),
                        );
                }
                el.child(panel)
            })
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
                        .child(render_markdown_compact(
                            &feature.spec_markdown,
                            &format!("feat-spec-{}", feature.id),
                            p,
                            p.text_primary,
                        )),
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
            .px(px(12.0))
            .py(px(8.0))
            .border_t_1()
            .border_color(p.border_hairline)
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
                el.child(render_markdown_compact(
                    &feature.requirement,
                    &format!("feat-req-{}", feature.id),
                    p,
                    p.text_secondary,
                ))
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

        let has_dag = is_dag_mode(&feature.tasks);
        let parallel_count = parallel_running_task_count(&feature.tasks);
        let has_collapsible_list_tasks = self.state.features.tasks_view_mode
            == FeatureTasksViewMode::WaveList
            && feature.tasks.iter().any(|t| {
                !t.description.trim().is_empty()
                    || !t.depends_on.is_empty()
                    || !t.last_error.trim().is_empty()
            });
        let all_list_tasks_expanded = self
            .state
            .features
            .are_all_list_tasks_expanded(&feature.tasks);
        let bulk_tasks_snapshot = feature.tasks.clone();

        let mut section = div().flex().flex_col().gap(px(8.0)).child(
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
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child("Tasks"),
                        )
                        .when(view.progress.total_tasks > 0, |el| {
                            el.child(task_progress_indicator(
                                view.progress.done_tasks,
                                view.progress.total_tasks,
                                view.progress.percent,
                                p,
                            ))
                        })
                        .when(has_dag, |el| {
                            el.child(status_badge("DAG Waves", FeatureTone::Accent, p))
                        })
                        .when(parallel_count > 1, |el| {
                            el.child(status_badge(
                                format!("{parallel_count} running in parallel"),
                                FeatureTone::Positive,
                                p,
                            ))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .when(has_collapsible_list_tasks, |el| {
                            let tasks_for_toggle = bulk_tasks_snapshot.clone();
                            let next_expanded = !all_list_tasks_expanded;
                            el.child(
                                compact_button(
                                    "feat-tasks-toggle-all",
                                    if all_list_tasks_expanded {
                                        "Collapse all"
                                    } else {
                                        "Expand all"
                                    },
                                    false,
                                    false,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.state.features.set_all_list_tasks_expanded(
                                            &tasks_for_toggle,
                                            next_expanded,
                                        );
                                        cx.notify();
                                    },
                                )),
                            )
                        })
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
                                        "feat-tasks-mode-list",
                                        "List",
                                        self.state.features.tasks_view_mode
                                            == FeatureTasksViewMode::WaveList,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.state.features.tasks_view_mode =
                                                FeatureTasksViewMode::WaveList;
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    segment_chip(
                                        "feat-tasks-mode-board",
                                        "Board",
                                        self.state.features.tasks_view_mode
                                            == FeatureTasksViewMode::Board,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.state.features.tasks_view_mode =
                                                FeatureTasksViewMode::Board;
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    segment_chip(
                                        "feat-tasks-mode-graph",
                                        "Graph",
                                        self.state.features.tasks_view_mode
                                            == FeatureTasksViewMode::Graph,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.state.features.tasks_view_mode =
                                                FeatureTasksViewMode::Graph;
                                            this.state.features.sync_dag_canvas();
                                            cx.notify();
                                        },
                                    )),
                                ),
                        )
                        .child(
                            compact_button(
                                "feat-add-task-btn",
                                "+ Add Task",
                                false,
                                false,
                                busy,
                                p,
                            )
                            .when(!busy, |btn| {
                                btn.on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_task_editor_for_new(add_fid.clone(), cx);
                                }))
                            }),
                        ),
                ),
        );

        let is_graph_view = !feature.tasks.is_empty()
            && self.state.features.tasks_view_mode == FeatureTasksViewMode::Graph;
        let editing_task_id = editor_for_this.and_then(|d| d.task_id.as_deref());
        let editing_inline = !is_graph_view
            && editing_task_id.is_some_and(|tid| feature.tasks.iter().any(|t| t.id == tid));

        if let Some(draft) = editor_for_this
            && !editing_inline
        {
            section = section.child(self.render_task_editor_card(
                &feature.default_agent,
                draft.task_id.is_some(),
                busy,
                p,
                cx,
            ));
        }

        if needs_fallback_checkpoint_card(view) {
            section = section.child(self.render_fallback_checkpoint_card(view, busy, p, cx));
        }

        if is_graph_view {
            let locked = busy || is_run_busy;
            return section.child(crate::dag_canvas_view::render_dag_canvas_section(
                feature,
                &self.state.features.dag_canvas,
                locked,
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

        let is_board_view = !feature.tasks.is_empty()
            && self.state.features.tasks_view_mode == FeatureTasksViewMode::Board;
        let checkpoint_task_id = active_checkpoint_review_task_id(view);
        let waves = group_tasks_into_waves(&feature.tasks);

        if is_board_view {
            return section.child(self.render_kanban_board(
                feature,
                &waves,
                checkpoint_task_id,
                busy,
                is_run_busy,
                p,
                cx,
            ));
        }

        for wave in waves {
            let header_tone = if wave.is_parallel_running {
                FeatureTone::Positive
            } else if wave.failed_count > 0 {
                FeatureTone::Negative
            } else if wave.doing_count > 0 {
                FeatureTone::Accent
            } else if wave.done_count == wave.tasks.len() && !wave.tasks.is_empty() {
                FeatureTone::Positive
            } else {
                FeatureTone::Neutral
            };

            let mut wave_block = div()
                .p(px(10.0))
                .rounded(px(9.0))
                .border_1()
                .border_color(if wave.is_parallel_running {
                    p.status_positive_border
                } else {
                    p.border_hairline
                })
                .bg(p.bg_raised)
                .flex()
                .flex_col()
                .gap(px(7.0))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(7.0))
                                .child(status_badge(format_wave_header(&wave), header_tone, p))
                                .when(wave.is_parallel_running, |el| {
                                    el.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.status_positive_ink)
                                            .child(icon(
                                                IconName::GitBranch,
                                                p.status_positive_ink,
                                                px(12.0),
                                            ))
                                            .child(format!(
                                                "{} running in parallel",
                                                wave.doing_count
                                            )),
                                    )
                                }),
                        ),
                );

            for wave_task in &wave.tasks {
                let Some(task) = feature.tasks.get(wave_task.task_index) else {
                    continue;
                };
                if editing_inline && editing_task_id == Some(task.id.as_str()) {
                    wave_block = wave_block.child(self.render_task_editor_card(
                        &feature.default_agent,
                        true,
                        busy,
                        p,
                        cx,
                    ));
                    continue;
                }
                let is_checkpoint_task = checkpoint_task_id == Some(task.id.as_str());
                wave_block = wave_block.child(self.render_task_row(
                    feature,
                    task,
                    wave_task.task_index,
                    &all_task_ids,
                    &wave_task.dependency_labels,
                    busy,
                    is_run_busy,
                    is_checkpoint_task,
                    p,
                    cx,
                ));
            }

            section = section.child(wave_block);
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

        let agent_anchor = div()
            .relative()
            .child(agent_trigger)
            .when(agent_menu_open, |el| {
                el.child(deferred(self.render_agent_picker_menu(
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
                )))
            });

        let model_anchor = div()
            .relative()
            .child(model_trigger)
            .when(model_menu_open, |el| {
                el.child(deferred(self.render_model_picker_menu(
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
                )))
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
                            .child(agent_anchor)
                            .child(model_anchor),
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
    }

    #[allow(clippy::too_many_arguments)]
    fn render_task_action_menu(
        &self,
        feature: &agent_desk_core::feature::Feature,
        task: &FeatureTask,
        locked: bool,
        is_run_busy: bool,
        is_checkpoint_task: bool,
        has_session: bool,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let fid = feature.id.clone();
        let tid = task.id.clone();
        let mut menu = div()
            .id(gpui::ElementId::Name(
                format!("feat-task-menu-popover-{tid}").into(),
            ))
            .occlude()
            .absolute()
            .top(px(30.0))
            .right(px(0.0))
            .w(px(216.0))
            .p(px(4.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(ui_kit::popover_menu_bg(p))
            .shadow_md()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation());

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

        if feature.tasks.len() > 1 {
            let deps_tid = tid.clone();
            menu = menu.child(
                task_menu_item(
                    gpui::ElementId::Name(format!("feat-task-menu-deps-{tid}").into()),
                    "Edit dependencies (DAG)",
                    IconName::GitBranch,
                    false,
                    locked,
                    p,
                )
                .when(!locked, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        this.state
                            .features
                            .toggle_menu(FeatureMenuState::TaskDepsPicker(deps_tid.clone()));
                        cx.notify();
                    }))
                }),
            );
        }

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
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.state.features.close_menu();
                        this.handle_open_feature_session(&sid_diff, true, window, cx);
                    })),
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

        let del_fid = fid;
        let del_tid = tid.clone();
        menu.child(ui_kit::menu_divider(p)).child(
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
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_kanban_board(
        &self,
        feature: &agent_desk_core::feature::Feature,
        waves: &[crate::feature_state::FeatureWaveGroup],
        checkpoint_task_id: Option<&str>,
        busy: bool,
        is_run_busy: bool,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let groups = group_tasks_into_kanban(&feature.tasks, waves);
        let mut board = div()
            .id("feat-kanban-board")
            .w_full()
            .overflow_x_scroll()
            .flex()
            .items_start()
            .gap(px(10.0))
            .pb(px(4.0));

        for group in groups {
            let dot_color = match group.column {
                KanbanColumn::Todo => p.text_muted,
                KanbanColumn::Doing => p.accent_primary,
                KanbanColumn::Review => p.accent_amber,
                KanbanColumn::Done => p.status_positive_ink,
            };
            let failed_in_col = group
                .tasks
                .iter()
                .filter(|t| {
                    feature
                        .tasks
                        .get(t.task_index)
                        .is_some_and(|task| task.status == FeatureTaskStatus::Failed)
                })
                .count();

            let mut col = div()
                .flex_1()
                .min_w(px(210.0))
                .p(px(8.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(match group.column {
                    KanbanColumn::Review if failed_in_col > 0 => p.status_negative_border,
                    KanbanColumn::Doing if !group.tasks.is_empty() => p.accent_primary,
                    _ => p.border_hairline,
                })
                .bg(p.bg_raised)
                .flex()
                .flex_col()
                .gap(px(7.0))
                .child(
                    div()
                        .px(px(2.0))
                        .pb(px(2.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .w(px(7.0))
                                        .h(px(7.0))
                                        .rounded_full()
                                        .bg(dot_color)
                                        .flex_shrink_0(),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child(group.column.label()),
                                )
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .h(px(17.0))
                                        .rounded_full()
                                        .bg(p.bg_card)
                                        .border_1()
                                        .border_color(p.border_hairline)
                                        .flex()
                                        .items_center()
                                        .text_size(px(10.0))
                                        .font_family("Menlo")
                                        .text_color(p.text_secondary)
                                        .child(group.tasks.len().to_string()),
                                ),
                        )
                        .when(failed_in_col > 0, |el| {
                            el.child(status_badge(
                                format!("{failed_in_col} failed"),
                                FeatureTone::Negative,
                                p,
                            ))
                        }),
                );

            if group.tasks.is_empty() {
                col = col.child(
                    div()
                        .py(px(16.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child("Empty"),
                );
            } else {
                for task_ref in &group.tasks {
                    let Some(task) = feature.tasks.get(task_ref.task_index) else {
                        continue;
                    };
                    let is_checkpoint_task = checkpoint_task_id == Some(task.id.as_str());
                    col = col.child(self.render_kanban_card(
                        feature,
                        task,
                        task_ref,
                        busy,
                        is_run_busy,
                        is_checkpoint_task,
                        p,
                        cx,
                    ));
                }
            }

            board = board.child(col);
        }

        div().w_full().child(board)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_kanban_card(
        &self,
        feature: &agent_desk_core::feature::Feature,
        task: &FeatureTask,
        task_ref: &KanbanTaskRef,
        busy: bool,
        is_run_busy: bool,
        is_checkpoint_task: bool,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let fid = feature.id.clone();
        let tid = task.id.clone();
        let is_doing = task.status == FeatureTaskStatus::Doing;
        let is_done = task.status == FeatureTaskStatus::Done;
        let is_failed = task.status == FeatureTaskStatus::Failed;
        let locked = busy || is_doing;
        let has_session = !task.latest_session_id.trim().is_empty();
        let menu_open = self.state.features.open_menu == FeatureMenuState::TaskActions(tid.clone());
        let deps_menu_open =
            self.state.features.open_menu == FeatureMenuState::TaskDepsPicker(tid.clone());
        let expanded = self.state.features.is_kanban_task_expanded(&tid);
        let effective_agent = task.agent_type.as_ref().unwrap_or(&feature.default_agent);
        let worktree_branch = task.worktree_branch.trim();
        let has_details = !task.description.trim().is_empty()
            || !task.last_error.trim().is_empty()
            || !task_ref.dependency_labels.is_empty()
            || !worktree_branch.is_empty();

        // Compact header: #01 · W1 · deps count · optional sub-status tag · `⋯` popover.
        let mut header_left = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(4.0))
            .min_w(px(0.0))
            .child(
                div()
                    .px(px(5.0))
                    .h(px(17.0))
                    .rounded(px(4.0))
                    .bg(p.bg_raised)
                    .flex()
                    .items_center()
                    .text_size(px(9.5))
                    .font_family("Menlo")
                    .text_color(p.text_muted)
                    .child(format!("{:02}", task_ref.task_index.saturating_add(1))),
            )
            .child(
                div()
                    .px(px(5.0))
                    .h(px(17.0))
                    .rounded(px(4.0))
                    .bg(p.bg_raised)
                    .flex()
                    .items_center()
                    .text_size(px(9.5))
                    .font_family("Menlo")
                    .text_color(p.text_secondary)
                    .child(format!("W{}", task_ref.wave_number)),
            );

        if !task_ref.dependency_labels.is_empty() {
            header_left = header_left.child(
                div()
                    .text_size(px(9.5))
                    .font_family("Menlo")
                    .text_color(p.text_muted)
                    .child(format!("↳{}", task_ref.dependency_labels.len())),
            );
        }

        match task.status {
            FeatureTaskStatus::Failed => {
                header_left = header_left.child(status_badge("Failed", FeatureTone::Negative, p));
            }
            FeatureTaskStatus::Reopen => {
                header_left = header_left.child(status_badge("Reopen", FeatureTone::Amber, p));
            }
            FeatureTaskStatus::Draft => {
                header_left = header_left.child(status_badge("Draft", FeatureTone::Neutral, p));
            }
            _ => {}
        }

        let menu_tid = tid.clone();
        let mut more_anchor = div().relative().flex_shrink_0().child(
            ui_kit::icon_button(
                gpui::ElementId::Name(format!("feat-kb-more-{tid}").into()),
                IconName::MoreHorizontal,
                px(22.0),
                px(13.0),
                menu_open,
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
        if menu_open {
            let menu = self.render_task_action_menu(
                feature,
                task,
                locked,
                is_run_busy,
                is_checkpoint_task,
                has_session,
                p,
                cx,
            );
            more_anchor = more_anchor.child(deferred(menu));
        }

        // Primary contextual footer action.
        let mut footer_action = div().flex().items_center().gap(px(4.0)).flex_shrink_0();
        if feature.confirmed {
            match task.status {
                FeatureTaskStatus::Failed | FeatureTaskStatus::Reopen | FeatureTaskStatus::Todo => {
                    let run_disabled = !can_run_task_row(locked, is_run_busy, task.status);
                    let run_fid = fid.clone();
                    let run_tid = tid.clone();
                    let run_label = if is_failed || task.status == FeatureTaskStatus::Reopen {
                        "Retry"
                    } else {
                        "Run"
                    };
                    footer_action = footer_action.child(
                        compact_button(
                            gpui::ElementId::Name(format!("feat-kb-run-{tid}").into()),
                            run_label,
                            true,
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
                    footer_action = footer_action.child(
                        compact_button(
                            gpui::ElementId::Name(format!("feat-kb-done-{tid}").into()),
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
                footer_action = footer_action.child(
                    compact_button(
                        gpui::ElementId::Name(format!("feat-kb-chat-{tid}").into()),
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

        let toggle_tid = tid.clone();
        let title_el = div()
            .id(gpui::ElementId::Name(format!("feat-kb-title-{tid}").into()))
            .text_size(px(12.0))
            .line_height(px(16.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if is_done {
                p.text_secondary
            } else {
                p.text_primary
            })
            .when(has_details, |el| el.cursor_pointer())
            .when(has_details, |el| {
                el.on_click(cx.listener(move |this, _, _, cx| {
                    this.state.features.toggle_kanban_task_expanded(&toggle_tid);
                    cx.notify();
                }))
            })
            .child(task.title.clone());

        let mut card = div()
            .p(px(9.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(if menu_open {
                p.accent_primary
            } else if is_failed {
                p.status_negative_border
            } else if task.status == FeatureTaskStatus::Review {
                p.accent_amber_border
            } else if is_doing {
                p.accent_primary
            } else {
                p.border_hairline
            })
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(7.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(4.0))
                    .child(header_left)
                    .child(more_anchor),
            )
            .child(title_el);

        if is_failed && !expanded && !task.last_error.trim().is_empty() {
            card = card.child(
                div()
                    .px(px(6.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .bg(p.status_negative_surface)
                    .border_1()
                    .border_color(p.status_negative_border)
                    .text_size(px(10.5))
                    .text_color(p.status_negative_ink)
                    .truncate()
                    .child(task.last_error.clone()),
            );
        }

        if expanded {
            let mut details = div()
                .pt(px(6.0))
                .border_t_1()
                .border_color(p.border_hairline)
                .flex()
                .flex_col()
                .gap(px(6.0));
            if !task_ref.dependency_labels.is_empty() {
                let mut dep_row = div().flex().flex_wrap().items_center().gap(px(4.0)).child(
                    div()
                        .text_size(px(10.0))
                        .text_color(p.text_muted)
                        .child("depends_on:"),
                );
                for lbl in &task_ref.dependency_labels {
                    dep_row = dep_row.child(status_badge(lbl.clone(), FeatureTone::Neutral, p));
                }
                details = details.child(dep_row);
            }
            if !worktree_branch.is_empty() {
                details = details.child(status_badge(
                    worktree_branch.to_string(),
                    if is_doing {
                        FeatureTone::Positive
                    } else {
                        FeatureTone::Neutral
                    },
                    p,
                ));
            }
            if !task.description.trim().is_empty() {
                details = details.child(render_markdown_compact(
                    &task.description,
                    &format!("feat-kb-desc-{tid}"),
                    p,
                    p.text_secondary,
                ));
            }
            if !task.last_error.trim().is_empty() {
                details = details.child(
                    div()
                        .px(px(7.0))
                        .py(px(5.0))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(p.status_negative_border)
                        .bg(p.status_negative_surface)
                        .text_size(px(10.5))
                        .text_color(p.status_negative_ink)
                        .child(task.last_error.clone()),
                );
            }
            card = card.child(details);
        }

        if deps_menu_open {
            let deps_panel = div()
                .w_full()
                .p(px(7.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(p.border_strong)
                .bg(ui_kit::popover_menu_bg(p))
                .flex()
                .flex_col()
                .gap(px(5.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child("Dependencies"),
                        )
                        .child(
                            compact_button(
                                gpui::ElementId::Name(format!("feat-kb-deps-close-{tid}").into()),
                                "Done",
                                false,
                                false,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.features.close_menu();
                                cx.notify();
                            })),
                        ),
                );
            let mut chips = div().flex().flex_wrap().items_center().gap(px(4.0));
            for (other_idx, other) in feature.tasks.iter().enumerate() {
                if other.id == task.id {
                    continue;
                }
                let is_dep = task.depends_on.iter().any(|d| d.trim() == other.id.trim());
                let next_deps = toggle_task_dependency(&task.depends_on, &task.id, &other.id);
                let upd_fid = fid.clone();
                let upd_tid = tid.clone();
                let upd_fallbacks = task.fallback_agents.clone();
                chips = chips.child(
                    segment_chip(
                        gpui::ElementId::Name(format!("feat-kb-dep-{tid}-{}", other.id).into()),
                        format!("#{:02}", other_idx.saturating_add(1)),
                        is_dep,
                        p,
                    )
                    .when(!locked, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.handle_update_task_dag(
                                upd_fid.clone(),
                                upd_tid.clone(),
                                next_deps.clone(),
                                upd_fallbacks.clone(),
                                cx,
                            );
                        }))
                    }),
                );
            }
            card = card.child(deps_panel.child(chips));
        }

        card.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .min_w(px(0.0))
                        .text_size(px(10.5))
                        .text_color(if task.agent_type.is_some() {
                            p.accent_primary
                        } else {
                            p.text_muted
                        })
                        .child(agent_logo(
                            effective_agent,
                            if task.agent_type.is_some() {
                                p.accent_primary
                            } else {
                                p.text_muted
                            },
                            px(11.0),
                        ))
                        .child(
                            div()
                                .truncate()
                                .child(effective_agent.display_name().to_string()),
                        ),
                )
                .child(footer_action),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_task_row(
        &self,
        feature: &agent_desk_core::feature::Feature,
        task: &FeatureTask,
        idx: usize,
        all_task_ids: &[String],
        dependency_labels: &[String],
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
        let deps_menu_open =
            self.state.features.open_menu == FeatureMenuState::TaskDepsPicker(tid.clone());
        let effective_agent = task.agent_type.as_ref().unwrap_or(&feature.default_agent);
        let has_details = !dependency_labels.is_empty()
            || !task.description.trim().is_empty()
            || !task.last_error.trim().is_empty();
        let expanded = self.state.features.is_list_task_expanded(task);

        let override_label = match (&task.agent_type, task.model.trim()) {
            (Some(ag), "") => Some(ag.display_name().to_string()),
            (Some(ag), m) => Some(format!("{} · {}", ag.display_name(), short_model_label(m))),
            (None, m) if !m.is_empty() => Some(short_model_label(m)),
            _ => None,
        };
        let worktree_branch = task.worktree_branch.trim();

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

        // Single overflow `⋯` button per task row with anchored popover menu.
        let menu_tid = tid.clone();
        let mut more_anchor = div().relative().child(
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

        if menu_open {
            let menu = self.render_task_action_menu(
                feature,
                task,
                locked,
                is_run_busy,
                is_checkpoint_task,
                has_session,
                p,
                cx,
            );
            more_anchor = more_anchor.child(deferred(menu));
        }

        if deps_menu_open {
            let mut deps_panel = div()
                .id(gpui::ElementId::Name(
                    format!("feat-task-deps-popover-{tid}").into(),
                ))
                .occlude()
                .absolute()
                .top(px(30.0))
                .right(px(0.0))
                .w(px(320.0))
                .max_h(px(260.0))
                .overflow_y_scroll()
                .p(px(8.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(p.border_strong)
                .bg(ui_kit::popover_menu_bg(p))
                .shadow_md()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child("Dependencies (depends_on)"),
                        )
                        .child(
                            compact_button(
                                gpui::ElementId::Name(format!("feat-task-deps-close-{tid}").into()),
                                "Done",
                                false,
                                false,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.features.close_menu();
                                cx.notify();
                            })),
                        ),
                );
            let mut chips = div().flex().flex_wrap().items_center().gap(px(5.0));
            for (other_idx, other) in feature.tasks.iter().enumerate() {
                if other.id == task.id {
                    continue;
                }
                let is_dep = task.depends_on.iter().any(|d| d.trim() == other.id.trim());
                let next_deps = toggle_task_dependency(&task.depends_on, &task.id, &other.id);
                let upd_fid = fid.clone();
                let upd_tid = tid.clone();
                let upd_fallbacks = task.fallback_agents.clone();
                chips = chips.child(
                    segment_chip(
                        gpui::ElementId::Name(format!("feat-task-dep-{tid}-{}", other.id).into()),
                        format!("#{:02} {}", other_idx.saturating_add(1), other.title),
                        is_dep,
                        p,
                    )
                    .when(!locked, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.handle_update_task_dag(
                                upd_fid.clone(),
                                upd_tid.clone(),
                                next_deps.clone(),
                                upd_fallbacks.clone(),
                                cx,
                            );
                        }))
                    }),
                );
            }
            deps_panel = deps_panel.child(chips);
            more_anchor = more_anchor.child(deferred(deps_panel));
        }

        if has_details {
            let task_for_btn = task.clone();
            actions = actions.child(
                div()
                    .id(gpui::ElementId::Name(
                        format!("feat-task-toggle-{tid}").into(),
                    ))
                    .w(px(22.0))
                    .h(px(22.0))
                    .rounded(px(5.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(p.bg_raised))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.features.toggle_list_task_expanded(&task_for_btn);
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
                    )),
            );
        }

        actions = actions.child(more_anchor);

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
                                                    .id(gpui::ElementId::Name(
                                                        format!("feat-task-title-{tid}").into(),
                                                    ))
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(p.text_primary)
                                                    .when(has_details, |el| {
                                                        let task_for_title = task.clone();
                                                        el.cursor_pointer().on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.state
                                                                    .features
                                                                    .toggle_list_task_expanded(
                                                                        &task_for_title,
                                                                    );
                                                                cx.notify();
                                                            },
                                                        ))
                                                    })
                                                    .child(task.title.clone()),
                                            )
                                            .child(status_badge(
                                                feature_task_status_label(task.status),
                                                tone,
                                                p,
                                            ))
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px(px(6.0))
                                                    .py(px(2.0))
                                                    .rounded_full()
                                                    .border_1()
                                                    .border_color(if task.agent_type.is_some() {
                                                        p.accent_primary
                                                    } else {
                                                        p.border_strong
                                                    })
                                                    .bg(if task.agent_type.is_some() {
                                                        Rgba {
                                                            a: 0.12,
                                                            ..p.accent_primary
                                                        }
                                                    } else {
                                                        p.bg_raised
                                                    })
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .text_size(px(10.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(if task.agent_type.is_some() {
                                                        p.accent_primary
                                                    } else {
                                                        p.text_secondary
                                                    })
                                                    .child(agent_logo(
                                                        effective_agent,
                                                        if task.agent_type.is_some() {
                                                            p.accent_primary
                                                        } else {
                                                            p.text_secondary
                                                        },
                                                        px(11.0),
                                                    ))
                                                    .child(override_label.unwrap_or_else(|| {
                                                        effective_agent.display_name().to_string()
                                                    })),
                                            )
                                            .when(!worktree_branch.is_empty(), |el| {
                                                el.child(status_badge(
                                                    worktree_branch.to_string(),
                                                    if is_doing {
                                                        FeatureTone::Positive
                                                    } else {
                                                        FeatureTone::Neutral
                                                    },
                                                    p,
                                                ))
                                            }),
                                    )
                                    .when(!expanded && !task.last_error.trim().is_empty(), |el| {
                                        el.child(
                                            div()
                                                .mt(px(2.0))
                                                .px(px(8.0))
                                                .py(px(4.0))
                                                .rounded(px(6.0))
                                                .border_1()
                                                .border_color(p.status_negative_border)
                                                .bg(p.status_negative_surface)
                                                .text_size(px(11.0))
                                                .text_color(p.status_negative_ink)
                                                .truncate()
                                                .child(task.last_error.clone()),
                                        )
                                    })
                                    .when(expanded && !dependency_labels.is_empty(), |el| {
                                        let mut dep_row = div()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(4.0))
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(p.text_muted)
                                                    .child("depends_on:"),
                                            );
                                        for dep_lbl in dependency_labels {
                                            dep_row = dep_row.child(status_badge(
                                                dep_lbl.clone(),
                                                FeatureTone::Neutral,
                                                p,
                                            ));
                                        }
                                        el.child(dep_row)
                                    })
                                    .when(expanded && !task.description.trim().is_empty(), |el| {
                                        el.child(render_markdown_compact(
                                            &task.description,
                                            &format!("feat-task-desc-{tid}"),
                                            p,
                                            p.text_secondary,
                                        ))
                                    })
                                    .when(expanded && !task.last_error.trim().is_empty(), |el| {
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
                el.child(render_markdown_compact(
                    &task.output_summary,
                    &format!("feat-task-output-{}", task.id),
                    p,
                    p.text_secondary,
                ))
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

    fn render_fallback_checkpoint_card(
        &self,
        view: &FeatureView,
        busy: bool,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let feature = &view.feature;
        let fid_confirm = feature.id.clone();
        let rid_confirm = feature.active_run_id.clone();
        let fid_reuse = feature.id.clone();
        let rid_reuse = feature.active_run_id.clone();
        let fid_new = feature.id.clone();
        let rid_new = feature.active_run_id.clone();
        let rid_cancel = feature.active_run_id.clone();
        let fid_key = feature.id.clone();

        let subtitle = match view
            .progress
            .current_task_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(title) => format!(
                "Active workflow run is waiting at a checkpoint ({title}). Confirm to continue or retry."
            ),
            None => {
                "Active workflow run is waiting at a checkpoint with no task currently marked Review. Confirm to continue or retry.".to_string()
            }
        };

        div()
            .p(px(10.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.accent_amber_border)
            .bg(p.accent_amber_surface)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.accent_amber_ink)
                            .child("Review & Confirm to Continue"),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.text_secondary)
                            .child(subtitle),
                    ),
            )
            .child(self.feat_checkpoint_note_input.clone())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        compact_button(
                            gpui::ElementId::Name(
                                format!("feat-cp-fallback-confirm-btn-{fid_key}").into(),
                            ),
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
                                    String::new(),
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
                                format!("feat-cp-fallback-retry-reuse-btn-{fid_key}").into(),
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
                                    String::new(),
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
                                format!("feat-cp-fallback-retry-new-btn-{fid_key}").into(),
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
                                    String::new(),
                                    rid_new.clone(),
                                    true,
                                    WorkflowRetrySessionMode::New,
                                    cx,
                                );
                            }))
                        }),
                    )
                    .child(
                        compact_button(
                            gpui::ElementId::Name(
                                format!("feat-cp-fallback-cancel-btn-{fid_key}").into(),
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
                    ),
            )
    }
}
