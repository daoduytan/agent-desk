//! Desktop UX enhancements (Stage 4E):
//! - Custom keyboard shortcuts help & customization modal
//! - Quote Reply preview/editor bar and submission helpers
//! - Recursive Split Panes grid, drag resizers, secondary session & subagent panes

use std::collections::HashMap;

use agent_desk_core::models::{AgentType, ChatMessage, SessionStatus};
use gpui::{
    AnyElement, App, Context, CursorStyle, Div, Entity, FontWeight, Keystroke, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, SharedString, Stateful, Window, div, prelude::*,
    px, relative,
};

use crate::attachment_state::{ComposerAttachmentItem, can_submit_composer};
use crate::composer::ComposerView;
use crate::quote_reply::{
    QuotedSelection, quote_from_chat_message, quote_from_tool_output, quote_preview_snippet,
};
use crate::shell_layout::{MIN_CHAT_WIDTH, compute_diff_split_drag_pct};
use crate::shortcuts::{
    RecordBindingOutcome, SHORTCUT_CATEGORY_ORDER, SHORTCUT_DEFINITIONS, ShortcutActionId,
    ShortcutsModalTab, binding_requires_non_input_focus, definition_for, format_binding_mac,
    is_system_reserved_binding, is_text_editing_reserved_binding, keystroke_to_binding,
    resolve_effective_bindings, save_shortcut_overrides,
};
use crate::split_layout::{SplitDirection, SplitLayoutNode, SplitLeafTarget, SplitWorkspaceLayout};
use crate::state::{
    ActiveModal, ChatViewMode, SecondaryPaneChatSlot, build_secondary_pane_subagent_slots,
    format_relative_time,
};
use crate::view::{
    AgentDeskView, header_button, is_subagent_active, now_epoch_ms, role_display_name,
    subagent_display_name,
};

pub(crate) const MIN_COLUMN3_HEIGHT_PX: f32 = 240.0;
pub(crate) const SPLIT_DIVIDER_SIZE_PX: f32 = 6.0;
const SECONDARY_PANE_MAX_MESSAGES: usize = 60;

/// Active divider drag session for resizing adjacent split-pane siblings.
#[derive(Debug, Clone)]
pub(crate) struct ActiveSplitDrag {
    pub branch_id: String,
    pub left_index: usize,
    pub direction: SplitDirection,
    pub start_pos_px: f32,
    pub initial_left_pct: f32,
    pub pair_total: f32,
    pub axis_span_px: f32,
}

/// Computes the pixel span of a split branch along its drag axis. `column3_width_px`
/// is the effective Column-3 width from `shell_layout::column3_width` (already
/// accounts for sidebar/inbox widths, collapse state, and resize gutters);
/// `viewport_h` backs the Row direction. Nested ancestor split fractions scale
/// the result (spec §4.5).
pub(crate) fn compute_split_axis_span_px(
    viewport_h: f32,
    column3_width_px: f32,
    direction: SplitDirection,
    branch_axis_fraction: f32,
) -> f32 {
    let base_span = match direction {
        SplitDirection::Column => column3_width_px.max(MIN_CHAT_WIDTH),
        SplitDirection::Row => (viewport_h - 40.0).max(MIN_COLUMN3_HEIGHT_PX),
    };
    let frac = if branch_axis_fraction.is_finite() && branch_axis_fraction > 0.0 {
        branch_axis_fraction
    } else {
        1.0
    };
    (base_span * frac).max(120.0)
}

/// Translates the current cursor coordinate into the requested left sibling percentage.
pub(crate) fn compute_drag_new_left_pct(drag: &ActiveSplitDrag, cursor_pos_px: f32) -> f32 {
    let span = drag.axis_span_px.max(1.0);
    let delta_pct = ((cursor_pos_px - drag.start_pos_px) / span) * 100.0;
    (drag.initial_left_pct + delta_pct).clamp(0.0, drag.pair_total)
}

/// Keyboard navigation key recognized while Column 1 (Sidebar) or Column 2 (Inbox) is focused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ColumnNavKey {
    Prev,
    Next,
    Confirm,
}

/// Classifies an unmodified GPUI keystroke (`↑`/`↓`, `k`/`j`, `Enter`) for column navigation.
pub(crate) fn classify_column_nav_key(ks: &Keystroke) -> Option<ColumnNavKey> {
    let mods = ks.modifiers;
    if mods.platform || mods.control || mods.alt || mods.shift {
        return None;
    }
    match ks.key.as_str() {
        "up" | "k" => Some(ColumnNavKey::Prev),
        "down" | "j" => Some(ColumnNavKey::Next),
        "enter" => Some(ColumnNavKey::Confirm),
        _ => None,
    }
}

/// Decides which customizable shortcut action (if any) should dispatch for `ks`.
pub(crate) fn resolve_shortcut_dispatch(
    ks: &Keystroke,
    effective: &HashMap<ShortcutActionId, Option<String>>,
    active_modal: &ActiveModal,
    text_input_focused: bool,
    composing_ime: bool,
) -> Option<ShortcutActionId> {
    if composing_ime {
        return None;
    }
    let pressed = keystroke_to_binding(ks)?;
    for def in SHORTCUT_DEFINITIONS {
        let Some(Some(binding)) = effective.get(&def.id) else {
            continue;
        };
        if binding != &pressed {
            continue;
        }
        if *active_modal != ActiveModal::None {
            let allowed_in_modal = match def.id {
                ShortcutActionId::OpenShortcutsHelp => *active_modal == ActiveModal::Shortcuts,
                ShortcutActionId::OpenSettings => {
                    *active_modal == ActiveModal::Settings
                        || !binding_requires_non_input_focus(binding)
                }
                ShortcutActionId::OpenSpotlight => !binding_requires_non_input_focus(binding),
                _ => false,
            };
            if !allowed_in_modal {
                continue;
            }
        } else if text_input_focused
            && (binding_requires_non_input_focus(binding)
                || is_text_editing_reserved_binding(binding))
        {
            continue;
        }
        return Some(def.id);
    }
    None
}

/// Returns whether the composer should allow submitting empty prompt text
/// (attachments, workflow attach, or a pending quote reply).
pub(crate) fn composer_allows_empty_submit(
    attachment_items: &[ComposerAttachmentItem],
    has_attach: bool,
    has_pending_quote: bool,
) -> bool {
    has_pending_quote || can_submit_composer("", attachment_items, has_attach)
}

fn collect_visible_session_ids(node: &SplitLayoutNode, out: &mut Vec<String>) {
    match node {
        SplitLayoutNode::Leaf(leaf) => {
            if let SplitLeafTarget::Session { session_id } = &leaf.target {
                out.push(session_id.clone());
            }
        }
        SplitLayoutNode::Split(branch) => {
            for child in &branch.children {
                collect_visible_session_ids(child, out);
            }
        }
    }
}

fn collect_pane_ids(node: &SplitLayoutNode, out: &mut Vec<String>) {
    match node {
        SplitLayoutNode::Leaf(leaf) => out.push(leaf.id.clone()),
        SplitLayoutNode::Split(branch) => {
            for child in &branch.children {
                collect_pane_ids(child, out);
            }
        }
    }
}

fn collect_visible_subagents(node: &SplitLayoutNode, out: &mut Vec<(String, String)>) {
    match node {
        SplitLayoutNode::Leaf(leaf) => {
            if let SplitLeafTarget::Subagent {
                parent_session_id,
                subagent_id,
            } = &leaf.target
            {
                out.push((parent_session_id.clone(), subagent_id.clone()));
            }
        }
        SplitLayoutNode::Split(branch) => {
            for child in &branch.children {
                collect_visible_subagents(child, out);
            }
        }
    }
}

impl AgentDeskView {
    pub(crate) fn all_text_inputs(&self) -> [&Entity<ComposerView>; 80] {
        [
            &self.composer,
            &self.git_commit_msg_input,
            &self.git_branch_input,
            &self.git_stash_msg_input,
            &self.markdown_panel_editor,
            &self.markdown_comment_input,
            &self.markdown_review_note_input,
            &self.diff_comment_input,
            &self.review_modal_custom_focus_input,
            &self.review_modal_overall_note_input,
            &self.wizard_input,
            &self.spotlight_input,
            &self.rename_input,
            &self.label_name_input,
            &self.group_name_input,
            &self.quote_edit_input,
            &self.wf_checkpoint_note_input,
            &self.feat_title_input,
            &self.feat_req_input,
            &self.feat_task_title_input,
            &self.feat_task_desc_input,
            &self.feat_checkpoint_note_input,
            &self.wf_tpl_name_input,
            &self.wf_tpl_desc_input,
            &self.wf_run_name_input,
            &self.wf_run_session_title_input,
            &self.wf_run_input_title_input,
            &self.wf_run_input_desc_input,
            &self.wf_step_title_input,
            &self.wf_step_prompt_input,
            &self.wf_run_editor_workspace_input,
            &self.wf_attach_search_input,
            &self.aut_name_input,
            &self.aut_once_datetime_input,
            &self.aut_time_of_day_input,
            &self.aut_days_of_month_input,
            &self.aut_interval_minutes_input,
            &self.aut_skip_date_from_input,
            &self.aut_skip_date_to_input,
            &self.aut_prompt_input,
            &self.aut_input_title_input,
            &self.aut_input_desc_input,
            &self.script_name_input,
            &self.script_command_input,
            &self.script_timeout_input,
            &self.ra_pin_input,
            &self.ra_name_input,
            &self.ra_port_input,
            &self.ra_roots_input,
            &self.update_repo_input,
            &self.pm_create_name_input,
            &self.pm_create_parent_input,
            &self.pm_clone_url_input,
            &self.pm_clone_parent_input,
            &self.pm_clone_folder_input,
            &self.pm_clone_token_input,
            &self.pm_default_ws_input,
            &self.gf_comment_input,
            &self.gf_merge_message_input,
            &self.gf_branch_search_input,
            &self.gf_create_pr_title_input,
            &self.gf_create_pr_target_input,
            &self.gf_create_pr_body_input,
            &self.gf_inline_comment_input,
            &self.gf_thread_reply_input,
            &self.gf_review_summary_input,
            &self.gf_agent_review_instructions_input,
            &self.gf_account_label_input,
            &self.gf_account_base_url_input,
            &self.gf_account_token_input,
            &self.gf_remote_query_input,
            &self.ext_search_input,
            &self.ext_name_input,
            &self.ext_title_input,
            &self.ext_desc_input,
            &self.ext_body_input,
            &self.ext_skills_input,
            &self.ext_kv_key_input,
            &self.ext_kv_val_input,
            &self.model_search_input,
        ]
    }

    pub(crate) fn is_any_text_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.all_text_inputs()
            .into_iter()
            .any(|input| input.read(cx).focus_handle().is_focused(window))
    }

    pub(crate) fn persist_shortcuts(&self) {
        if let Some(store) = self.settings_store.as_deref()
            && let Err(err) = save_shortcut_overrides(store, &self.state.shortcut_overrides)
        {
            eprintln!("agent-desk: {err}");
        }
    }

    pub(crate) fn persist_split_layouts(&self) {
        if let Some(store) = self.settings_store.as_deref()
            && let Err(err) = self.state.split_workspace.save_to_store(store)
        {
            eprintln!("agent-desk: {err}");
        }
    }

    pub(crate) fn handle_composer_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.prompt_mention_popup.is_open()
            || self.state.attachments.at_mention.query.is_some()
        {
            self.state.prompt_mention_popup.dismiss();
            self.state.attachments.at_mention.dismiss();
            self.composer.update(cx, |composer, _cx| {
                composer.set_popup_capture(false);
            });
            cx.notify();
            return;
        }
        if self.state.agent_picker_open
            || self.state.model_picker_open
            || self.state.skill_picker_open
            || self.state.workflows.attach_popover_open
        {
            self.state.close_composer_pickers();
            cx.notify();
            return;
        }
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn handle_shortcuts_recording_key(
        &mut self,
        ks: &Keystroke,
        cx: &mut Context<Self>,
    ) -> bool {
        let in_shortcuts_ui = self.state.active_modal == ActiveModal::Shortcuts
            || (self.state.active_modal == ActiveModal::Settings
                && self.state.remote_access.active_tab
                    == crate::remote_access_state::SettingsTab::Shortcuts);
        if !in_shortcuts_ui || self.state.shortcuts_modal.recording_action.is_none() {
            return false;
        }
        let mods = ks.modifiers;
        let unmodified = !mods.platform && !mods.control && !mods.alt && !mods.shift;
        if ks.key == "escape" && unmodified {
            self.state.shortcuts_modal.cancel_recording();
            cx.notify();
            return true;
        }
        if matches!(ks.key.as_str(), "backspace" | "delete") && unmodified {
            if let Some(action) = self.state.shortcuts_modal.recording_action {
                self.state
                    .shortcuts_modal
                    .unassign(&mut self.state.shortcut_overrides, action);
                self.persist_shortcuts();
            }
            cx.notify();
            return true;
        }
        if let Some(binding) = keystroke_to_binding(ks) {
            let outcome = self
                .state
                .shortcuts_modal
                .apply_recorded_binding(&mut self.state.shortcut_overrides, &binding);
            if outcome == RecordBindingOutcome::Assigned {
                self.persist_shortcuts();
            }
            cx.notify();
            return true;
        }
        true
    }

    pub(crate) fn open_shortcuts_modal(
        &mut self,
        tab: ShortcutsModalTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_previous_focus(window, cx);
        self.state.shortcuts_modal.open(tab);
        self.state.open_modal(ActiveModal::Shortcuts);
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn toggle_shortcuts_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.active_modal == ActiveModal::Shortcuts {
            self.close_active_modal(window, cx);
        } else {
            self.open_shortcuts_modal(ShortcutsModalTab::Help, window, cx);
        }
    }

    pub(crate) fn execute_shortcut_action(
        &mut self,
        action: ShortcutActionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ShortcutActionId::ToggleSidebar => {
                self.toggle_sidebar(cx);
            }
            ShortcutActionId::ToggleRightPane => {
                if self.state.new_session_draft.is_none() && self.state.active_session().is_some() {
                    self.toggle_right_pane(cx);
                }
            }
            ShortcutActionId::FocusSidebar => {
                if self.state.sidebar_collapsed {
                    self.toggle_sidebar(cx);
                }
                self.focused_column = Some(crate::shell_layout::FocusedColumn::Sidebar);
                self.sidebar_nav_item =
                    Some(crate::sidebar_view::active_sidebar_nav_item(&self.state));
                window.focus(&self.focus_handle);
                cx.notify();
            }
            ShortcutActionId::FocusInbox => {
                self.focused_column = Some(crate::shell_layout::FocusedColumn::Inbox);
                self.sidebar_nav_item = None;
                if let Some(row_ix) = crate::inbox_view::find_selected_inbox_row(
                    &self.inbox_rows,
                    &self.state.snapshot.sessions,
                    self.state.selected_session_id.as_deref(),
                ) {
                    self.inbox_list.scroll_to_reveal_item(row_ix);
                }
                window.focus(&self.focus_handle);
                cx.notify();
            }
            ShortcutActionId::FocusChat => {
                self.focused_column = Some(crate::shell_layout::FocusedColumn::Chat);
                self.sidebar_nav_item = None;
                if self.state.chat_view_mode == ChatViewMode::Chat {
                    let focus = self.composer.read(cx).focus_handle().clone();
                    window.focus(&focus);
                } else {
                    window.focus(&self.focus_handle);
                }
                cx.notify();
            }
            ShortcutActionId::OpenSpotlight => {
                self.toggle_spotlight_modal(window, cx);
            }
            ShortcutActionId::ShowAllSessions => {
                self.sidebar_nav_select_all(cx);
            }
            ShortcutActionId::ToggleRunningFilter => {
                self.update_selection_and_notify(cx, |state| state.toggle_only_active());
            }
            ShortcutActionId::ShowRecentlyFinished => {
                self.sidebar_nav_status_filter(
                    crate::state::SessionStatusFilter::RecentlyFinished,
                    cx,
                );
            }
            ShortcutActionId::OpenFeatures => {
                if self.state.chat_view_mode == ChatViewMode::Features {
                    self.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
                } else {
                    self.handle_open_features(None, window, cx);
                }
            }
            ShortcutActionId::OpenWorkflows => {
                if self.state.chat_view_mode == ChatViewMode::Workflows {
                    self.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
                } else {
                    self.handle_open_workflows(
                        crate::workflow_state::WorkflowTab::Runs,
                        None,
                        window,
                        cx,
                    );
                }
            }
            ShortcutActionId::OpenExtensions => {
                if self.state.chat_view_mode == ChatViewMode::Extensions {
                    self.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
                } else {
                    self.open_extensions_view(self.state.extensions.active_tab, false, cx);
                }
            }
            ShortcutActionId::OpenPullRequests => {
                if self.state.chat_view_mode == ChatViewMode::PullRequests {
                    self.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
                } else {
                    self.open_pull_requests_view(true, cx);
                }
            }
            ShortcutActionId::ToggleDiffView => {
                if self.state.new_session_draft.is_none()
                    && self.state.selected_session_id.is_some()
                {
                    let next = if self.state.chat_view_mode == ChatViewMode::Diff {
                        ChatViewMode::Chat
                    } else {
                        ChatViewMode::Diff
                    };
                    self.handle_set_chat_view_mode(next, cx);
                }
            }
            ShortcutActionId::FocusPrompt => {
                if self.state.chat_view_mode != ChatViewMode::Chat {
                    self.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
                }
                let focus = self.composer.read(cx).focus_handle().clone();
                window.focus(&focus);
            }
            ShortcutActionId::NewSession => {
                self.handle_begin_new_session_draft(window, cx);
            }
            ShortcutActionId::SplitRight => {
                self.handle_split_focused_pane(SplitDirection::Column, None, cx);
            }
            ShortcutActionId::SplitDown => {
                self.handle_split_focused_pane(SplitDirection::Row, None, cx);
            }
            ShortcutActionId::FocusNextPane => {
                self.handle_cycle_split_pane(1, cx);
            }
            ShortcutActionId::ClosePane => {
                self.handle_close_focused_split_pane(cx);
            }
            ShortcutActionId::OpenSettings => {
                if self.state.active_modal == ActiveModal::Settings {
                    self.close_active_modal(window, cx);
                } else {
                    self.open_settings_modal(
                        crate::remote_access_state::SettingsTab::General,
                        window,
                        cx,
                    );
                }
            }
            ShortcutActionId::ToggleTheme => {
                self.toggle_theme_mode(cx);
            }
            ShortcutActionId::OpenShortcutsHelp => {
                self.toggle_shortcuts_modal(window, cx);
            }
        }
    }

    pub(crate) fn handle_focused_column_key_down(
        &mut self,
        ks: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(column) = self.focused_column else {
            return false;
        };
        let Some(nav_key) = classify_column_nav_key(ks) else {
            return false;
        };
        match column {
            crate::shell_layout::FocusedColumn::Sidebar => {
                let items = crate::sidebar_view::build_sidebar_nav_items(&self.state);
                match nav_key {
                    ColumnNavKey::Prev => {
                        self.sidebar_nav_item = crate::sidebar_view::step_sidebar_nav_item(
                            &items,
                            self.sidebar_nav_item.as_ref(),
                            -1,
                        );
                        cx.notify();
                        true
                    }
                    ColumnNavKey::Next => {
                        self.sidebar_nav_item = crate::sidebar_view::step_sidebar_nav_item(
                            &items,
                            self.sidebar_nav_item.as_ref(),
                            1,
                        );
                        cx.notify();
                        true
                    }
                    ColumnNavKey::Confirm => {
                        let target = self.sidebar_nav_item.clone().unwrap_or_else(|| {
                            crate::sidebar_view::active_sidebar_nav_item(&self.state)
                        });
                        self.activate_sidebar_nav_item(target, window, cx);
                        true
                    }
                }
            }
            crate::shell_layout::FocusedColumn::Inbox => match nav_key {
                ColumnNavKey::Prev => self.handle_inbox_nav_step(-1, cx),
                ColumnNavKey::Next => self.handle_inbox_nav_step(1, cx),
                ColumnNavKey::Confirm => {
                    self.execute_shortcut_action(ShortcutActionId::FocusChat, window, cx);
                    true
                }
            },
            crate::shell_layout::FocusedColumn::Chat => false,
        }
    }

    pub(crate) fn render_shortcuts_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let modal_state = &self.state.shortcuts_modal;
        let effective = resolve_effective_bindings(&self.state.shortcut_overrides);
        let override_count = self.state.shortcut_overrides.len();

        let help_tab = header_button(
            "shortcuts-tab-help",
            "Shortcuts",
            modal_state.tab == ShortcutsModalTab::Help,
            p,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.state.shortcuts_modal.set_tab(ShortcutsModalTab::Help);
            cx.notify();
        }));
        let customize_tab = header_button(
            "shortcuts-tab-customize",
            "Customize",
            modal_state.tab == ShortcutsModalTab::Customize,
            p,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.state
                .shortcuts_modal
                .set_tab(ShortcutsModalTab::Customize);
            cx.notify();
        }));

        let header = div()
            .w_full()
            .px(px(16.0))
            .py(px(12.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Desktop Shortcuts"),
                    )
                    .child(help_tab)
                    .child(customize_tab),
            )
            .child(
                header_button("shortcuts-modal-close-btn", "Close", false, p).on_click(
                    cx.listener(|this, _event, window, cx| {
                        this.close_active_modal(window, cx);
                    }),
                ),
            );

        let mut content = div().w_full().flex().flex_col().gap(px(12.0));

        if modal_state.tab == ShortcutsModalTab::Help {
            content = content.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("Tip: Press Esc while focused in the prompt composer to exit and use single-key shortcuts."),
            );

            for category in SHORTCUT_CATEGORY_ORDER {
                let mut rows = div().w_full().flex().flex_col().gap(px(6.0));
                for def in SHORTCUT_DEFINITIONS
                    .iter()
                    .filter(|d| d.category == *category)
                {
                    let display = effective
                        .get(&def.id)
                        .and_then(|opt| format_binding_mac(opt.as_deref()));
                    let key_chip = if let Some(label) = display {
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(p.border_strong)
                            .bg(p.bg_raised)
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(label)
                    } else {
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("Unassigned")
                    };
                    rows = rows.child(
                        div()
                            .w_full()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_raised)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_primary)
                                            .child(def.label),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(p.text_muted)
                                            .child(def.description),
                                    ),
                            )
                            .child(key_chip),
                    );
                }

                content = content.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_muted)
                                .child(category.label()),
                        )
                        .child(rows),
                );
            }
        } else {
            let mut reset_all_btn = div()
                .id("shortcuts-reset-all-btn")
                .flex_shrink_0()
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(5.0))
                .border_1()
                .text_xs()
                .font_weight(FontWeight::MEDIUM);
            if override_count == 0 {
                reset_all_btn = reset_all_btn
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .text_color(p.text_muted)
                    .child("Reset defaults");
            } else {
                reset_all_btn = reset_all_btn
                    .border_color(p.border_strong)
                    .bg(p.bg_raised)
                    .hover(|s| s.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_color(p.text_secondary)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state
                            .shortcuts_modal
                            .reset_all(&mut this.state.shortcut_overrides);
                        this.persist_shortcuts();
                        cx.notify();
                    }))
                    .child(format!("Reset defaults ({override_count})"));
            }

            content = content.child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("Click any key chip to record a new shortcut. Press Backspace while recording to unassign, or Esc to cancel."),
                    )
                    .child(reset_all_btn),
            );

            if let Some(conflict) = modal_state.pending_conflict.clone() {
                let target_label = definition_for(conflict.action).label;
                let conflict_label = definition_for(conflict.conflicting_action).label;
                let key_text =
                    format_binding_mac(Some(&conflict.binding)).unwrap_or(conflict.binding.clone());
                content = content.child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.accent_amber_border)
                        .bg(p.accent_amber_surface)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_xs()
                                .text_color(crate::theme::status_ink_for_hex(0xfcd34d, p))
                                .child(format!(
                                    "{key_text} is already assigned to \"{conflict_label}\". Reassign to \"{target_label}\"?"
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
                                        .id("shortcuts-conflict-reassign-btn")
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded(px(4.0))
                                        .bg(p.accent_amber)
                                        .hover(|s| s.bg(p.accent_amber))
                                        .cursor_pointer()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.btn_primary_ink)
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            if this
                                                .state
                                                .shortcuts_modal
                                                .confirm_reassign(&mut this.state.shortcut_overrides)
                                            {
                                                this.persist_shortcuts();
                                            }
                                            cx.notify();
                                        }))
                                        .child("Reassign"),
                                )
                                .child(
                                    header_button("shortcuts-conflict-cancel-btn", "Cancel", false, p)
                                        .on_click(cx.listener(|this, _event, _window, cx| {
                                            this.state.shortcuts_modal.cancel_conflict();
                                            cx.notify();
                                        })),
                                ),
                        ),
                );
            }

            for category in SHORTCUT_CATEGORY_ORDER {
                let mut rows = div().w_full().flex().flex_col().gap(px(6.0));
                for def in SHORTCUT_DEFINITIONS
                    .iter()
                    .filter(|d| d.category == *category)
                {
                    let action_id = def.id;
                    let is_recording = modal_state.recording_action == Some(action_id);
                    let is_modified = self.state.shortcut_overrides.contains_key(&action_id);
                    let eff_opt = effective.get(&action_id).and_then(Option::as_deref);
                    let display = format_binding_mac(eff_opt);
                    let sys_warn = eff_opt.is_some_and(is_system_reserved_binding);

                    let mut info = div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .child(def.label),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(p.text_muted)
                                .child(def.description),
                        );
                    if sys_warn {
                        info = info.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(crate::theme::status_ink_for_hex(0xfbbf24, p))
                                .child("Warning: This shortcut may be intercepted by macOS."),
                        );
                    }

                    let record_btn = div()
                        .id(SharedString::from(format!("shortcut-rec-{action_id:?}")))
                        .min_w(px(92.0))
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(if is_recording {
                            p.focus_ring
                        } else {
                            p.border_strong
                        })
                        .bg(if is_recording {
                            crate::theme::status_tint_for_hex(0x2563eb, 0.200, p)
                        } else {
                            p.bg_raised
                        })
                        .hover(|s| s.bg(p.bg_hover))
                        .cursor_pointer()
                        .flex()
                        .justify_center()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if is_recording {
                            crate::theme::status_ink_for_hex(0xbfdbfe, p)
                        } else if display.is_some() {
                            p.text_primary
                        } else {
                            p.text_muted
                        })
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.state.shortcuts_modal.start_recording(action_id);
                            window.focus(&this.focus_handle);
                            cx.notify();
                        }))
                        .child(if is_recording {
                            "Press a key...".to_string()
                        } else {
                            display.unwrap_or_else(|| "Unassigned".to_string())
                        });

                    let mut reset_btn = div()
                        .id(SharedString::from(format!("shortcut-rst-{action_id:?}")))
                        .px(px(7.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .border_1()
                        .text_xs();
                    if is_modified {
                        reset_btn = reset_btn
                            .border_color(p.border_strong)
                            .bg(p.bg_raised)
                            .hover(|s| s.bg(p.bg_hover))
                            .cursor_pointer()
                            .text_color(p.text_secondary)
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.state
                                    .shortcuts_modal
                                    .reset_one(&mut this.state.shortcut_overrides, action_id);
                                this.persist_shortcuts();
                                cx.notify();
                            }))
                            .child("↺");
                    } else {
                        reset_btn = reset_btn
                            .border_color(p.border_hairline)
                            .bg(p.bg_raised)
                            .text_color(p.text_muted)
                            .child("↺");
                    }

                    rows = rows.child(
                        div()
                            .w_full()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_raised)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(info)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .flex_shrink_0()
                                    .child(record_btn)
                                    .child(reset_btn),
                            ),
                    );
                }

                content = content.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_muted)
                                .child(category.label()),
                        )
                        .child(rows),
                );
            }
        }

        let footer = div()
            .w_full()
            .px(px(16.0))
            .py(px(10.0))
            .border_t_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("Esc to close · Auto-saved to state.db"),
            )
            .when(modal_state.tab == ShortcutsModalTab::Help, |el| {
                el.child(
                    div()
                        .id("shortcuts-go-customize-btn")
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(p.btn_primary_bg)
                        .hover(|s| s.bg(p.btn_primary_hover))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.btn_primary_ink)
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.state
                                .shortcuts_modal
                                .set_tab(ShortcutsModalTab::Customize);
                            cx.notify();
                        }))
                        .child("Customize Shortcuts"),
                )
            });

        div()
            .id("shortcuts-modal-dialog")
            .w(px(640.0))
            .max_w_full()
            .max_h(px(620.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("shortcuts-modal-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .track_scroll(&self.shortcuts_modal_scroll)
                    .p(px(16.0))
                    .child(content),
            )
            .child(footer)
    }

    // ---------------------------------------------------------------------
    // Quote Reply
    // ---------------------------------------------------------------------

    pub(crate) fn handle_set_quote_reply(
        &mut self,
        quote: QuotedSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.state.current_quote_target_key() else {
            return;
        };
        if self.state.chat_view_mode != ChatViewMode::Chat {
            self.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
        }
        self.state.quote_reply.set(key, quote);
        self.sync_composer_state(cx);
        let focus = self.composer.read(cx).focus_handle().clone();
        window.focus(&focus);
        cx.notify();
    }

    pub(crate) fn handle_toggle_quote_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.quote_reply.is_editing() {
            self.handle_cancel_quote_edit(window, cx);
            return;
        }
        let Some(quote) = self.state.active_pending_quote().cloned() else {
            return;
        };
        self.state.quote_reply.toggle_editing();
        self.quote_edit_input.update(cx, |input, cx| {
            input.restore_text(quote.text, cx);
        });
        let focus = self.quote_edit_input.read(cx).focus_handle().clone();
        window.focus(&focus);
        cx.notify();
    }

    pub(crate) fn handle_save_quote_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.state.current_quote_target_key() else {
            return;
        };
        let text = self.quote_edit_input.read(cx).content().to_string();
        self.state.quote_reply.update_text(&key, &text);
        self.state.quote_reply.close_editing();
        self.sync_composer_state(cx);
        let focus = self.composer.read(cx).focus_handle().clone();
        window.focus(&focus);
        cx.notify();
    }

    pub(crate) fn handle_cancel_quote_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.quote_reply.close_editing();
        let focus = self.composer.read(cx).focus_handle().clone();
        window.focus(&focus);
        cx.notify();
    }

    pub(crate) fn handle_clear_quote_reply(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.state.current_quote_target_key() {
            self.state.quote_reply.clear(&key);
        }
        self.sync_composer_state(cx);
        cx.notify();
    }

    pub(crate) fn handle_branch_quote_to_subsession(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.new_session_draft.is_some() {
            return;
        }
        let Some(sess) = self.state.active_session().cloned() else {
            return;
        };
        let Some(quote) = self.state.active_pending_quote().cloned() else {
            return;
        };
        let parent_key = self.state.current_quote_target_key();
        self.handle_begin_sub_session_draft(sess.id, window, cx);
        if self.state.new_session_draft.is_some() {
            if let Some(key) = parent_key {
                self.state.quote_reply.clear(&key);
            }
            self.state.quote_reply.set("draft", quote);
            self.sync_composer_state(cx);
            cx.notify();
        }
    }

    pub(crate) fn render_quote_reply_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let tinted = |color: gpui::Rgba, alpha: f32| gpui::Rgba { a: alpha, ..color };
        let hover_bg = p.bg_hover;
        let quote = self.state.active_pending_quote()?;
        let is_editing = self.state.quote_reply.is_editing();
        let author_label = quote
            .author
            .as_deref()
            .filter(|a| !a.trim().is_empty())
            .map(|a| format!("Quote · {a}"))
            .unwrap_or_else(|| "Quote".to_string());
        let can_branch_sub = self.state.new_session_draft.is_none()
            && self.state.active_session().is_some_and(|sess| {
                sess.agent_type == AgentType::Antigravity
                    && !sess.is_multi_agent
                    && !sess.workspace_path.trim().is_empty()
                    && std::path::Path::new(sess.workspace_path.trim()).is_dir()
            });

        let mut bar = div()
            .w_full()
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(tinted(p.accent_primary, 0.35))
            .border_l_4()
            .bg(tinted(p.accent_primary, 0.10))
            .flex()
            .flex_col()
            .gap(px(6.0));

        let mut actions = div()
            .flex()
            .items_center()
            .gap(px(5.0))
            .flex_shrink_0()
            .child(
                div()
                    .id("quote-edit-toggle-btn")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .text_color(p.text_secondary)
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.handle_toggle_quote_edit(window, cx);
                    }))
                    .child(if is_editing { "Done" } else { "Edit" }),
            );
        if can_branch_sub && !is_editing {
            let sub_hover = tinted(p.diff_renamed_ink, 0.24);
            actions = actions.child(
                div()
                    .id("quote-branch-sub-btn")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(tinted(p.diff_renamed_ink, 0.45))
                    .bg(tinted(p.diff_renamed_ink, 0.14))
                    .hover(move |s| s.bg(sub_hover))
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .text_color(p.diff_renamed_ink)
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.handle_branch_quote_to_subsession(window, cx);
                    }))
                    .child("Sub-session"),
            );
        }
        actions = actions.child(
            div()
                .id("quote-clear-btn")
                .w(px(20.0))
                .h(px(20.0))
                .rounded(px(4.0))
                .flex()
                .items_center()
                .justify_center()
                .hover(move |s| s.bg(hover_bg))
                .cursor_pointer()
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_clear_quote_reply(cx);
                }))
                .child(crate::icons::icon(
                    crate::icons::IconName::X,
                    p.text_muted,
                    px(12.0),
                )),
        );

        bar = bar.child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .flex_1()
                        .min_w(px(0.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.link_ink)
                                .child(author_label),
                        )
                        .when(!is_editing, |el| {
                            el.child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(p.text_secondary)
                                    .child(quote_preview_snippet(quote, 140)),
                            )
                        }),
                )
                .child(actions),
        );

        if is_editing {
            let save_hover = p.btn_primary_hover;
            bar = bar.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(self.quote_edit_input.clone())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("quote-edit-cancel-btn")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    .bg(p.bg_raised)
                                    .hover(move |s| s.bg(hover_bg))
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .text_color(p.text_secondary)
                                    .on_click(cx.listener(|this, _event, window, cx| {
                                        this.handle_cancel_quote_edit(window, cx);
                                    }))
                                    .child("Cancel"),
                            )
                            .child(
                                div()
                                    .id("quote-edit-save-btn")
                                    .px(px(10.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .bg(p.btn_primary_bg)
                                    .hover(move |s| s.bg(save_hover))
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.btn_primary_ink)
                                    .on_click(cx.listener(|this, _event, window, cx| {
                                        this.handle_save_quote_edit(window, cx);
                                    }))
                                    .child("Save"),
                            ),
                    ),
            );
        }

        Some(bar)
    }

    // ---------------------------------------------------------------------
    // Split Panes
    // ---------------------------------------------------------------------

    pub(crate) fn ensure_visible_split_sessions_loaded(&mut self) {
        let scope = self.state.active_split_scope();
        let Some(layout) = self.state.split_workspace.layout_for_scope(&scope) else {
            return;
        };
        let mut session_ids = Vec::new();
        collect_visible_session_ids(&layout.root, &mut session_ids);
        for sid in session_ids {
            if self.state.messages_by_session.contains_key(&sid) {
                continue;
            }
            let Some(session) = self
                .state
                .snapshot
                .sessions
                .iter()
                .find(|s| s.id == sid)
                .cloned()
            else {
                continue;
            };
            if let Ok(messages) = agent_desk_core::workspace::load_session_messages_with_store(
                &self.paths,
                &session,
                self.settings_store.as_deref(),
            ) {
                self.state.set_messages(sid, messages);
            }
        }
    }

    pub(crate) fn sync_secondary_pane_scrolls(&mut self) {
        let scope = self.state.active_split_scope();
        let mut pane_ids = Vec::new();
        if let Some(layout) = self.state.split_workspace.layout_for_scope(&scope) {
            collect_pane_ids(&layout.root, &mut pane_ids);
        }
        self.secondary_pane_scrolls
            .retain(|id, _| pane_ids.iter().any(|pid| pid == id));
        for pid in pane_ids {
            self.secondary_pane_scrolls.entry(pid).or_default();
        }
    }

    pub(crate) fn has_active_subagent_in_split_layout(&self) -> bool {
        let scope = self.state.active_split_scope();
        let Some(layout) = self.state.split_workspace.layout_for_scope(&scope) else {
            return false;
        };
        let mut pairs = Vec::new();
        collect_visible_subagents(&layout.root, &mut pairs);
        pairs.into_iter().any(|(parent_id, sub_id)| {
            self.subagent_info_cache
                .get(&sub_id)
                .filter(|s| s.parent_id == parent_id)
                .is_some_and(is_subagent_active)
                || self
                    .state
                    .pending_permissions
                    .values()
                    .any(|p| p.session_id == sub_id)
        })
    }

    fn current_active_split_layout(&self) -> Option<&SplitWorkspaceLayout> {
        let scope = self.state.active_split_scope();
        self.state.split_workspace.layout_for_scope(&scope)
    }

    pub(crate) fn handle_split_focused_pane(
        &mut self,
        direction: SplitDirection,
        explicit_session_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(target_sid) = explicit_session_id
            .or_else(|| self.state.selected_session_id.clone())
            .or_else(|| self.state.snapshot.sessions.first().map(|s| s.id.clone()))
        else {
            return;
        };
        if self.state.chat_view_mode == ChatViewMode::Workflows {
            self.state.set_chat_view_mode(ChatViewMode::Chat);
        }
        if self.state.new_session_draft.is_some() {
            self.state.cancel_new_session_draft();
        }
        let now_ms = now_epoch_ms();
        let scope = self.state.active_split_scope();
        self.state.sync_split_layout_with_selection(now_ms);
        let Some(layout) = self.state.split_workspace.ensure_scope_layout(
            &scope,
            self.state.selected_session_id.as_deref(),
            now_ms,
        ) else {
            self.handle_voice_target_changed(cx);
            return;
        };
        let anchor_id = layout.focused_pane_id.clone();
        match layout.split_pane(
            &anchor_id,
            direction,
            SplitLeafTarget::Session {
                session_id: target_sid.clone(),
            },
        ) {
            Ok(_) => {
                self.state.select_session(target_sid);
                self.ensure_visible_split_sessions_loaded();
                self.sync_secondary_pane_scrolls();
                self.sync_chat_list_reset();
                self.sync_composer_state(cx);
                self.persist_split_layouts();
            }
            Err(msg) => {
                self.state.load_error = Some(msg.to_string());
            }
        }
        self.handle_voice_target_changed(cx);
        cx.notify();
    }

    pub(crate) fn handle_open_session_in_split(
        &mut self,
        session_id: String,
        direction: SplitDirection,
        cx: &mut Context<Self>,
    ) {
        let scope = self.state.active_split_scope();
        let now_ms = now_epoch_ms();
        if let Some(existing) = self
            .state
            .split_workspace
            .layout_for_scope(&scope)
            .and_then(|layout| {
                layout.find_leaf_by_target(&SplitLeafTarget::Session {
                    session_id: session_id.clone(),
                })
            })
            .map(|leaf| leaf.id.clone())
        {
            self.handle_focus_split_pane(existing, cx);
            return;
        }
        if self.state.selected_session_id.is_none() {
            self.update_selection_and_notify(cx, move |state| {
                state.select_session(session_id);
            });
            return;
        }
        self.state.sync_split_layout_with_selection(now_ms);
        self.handle_split_focused_pane(direction, Some(session_id), cx);
    }

    pub(crate) fn handle_split_specific_pane(
        &mut self,
        pane_id: String,
        direction: SplitDirection,
        cx: &mut Context<Self>,
    ) {
        let scope = self.state.active_split_scope();
        let now_ms = now_epoch_ms();
        let Some(layout) = self
            .state
            .split_workspace
            .layout_for_scope_mut(&scope, now_ms)
        else {
            return;
        };
        let Some(target) = layout.find_leaf_by_id(&pane_id).map(|l| l.target.clone()) else {
            return;
        };
        match layout.split_pane(&pane_id, direction, target) {
            Ok(_) => {
                if let Some(sid) = layout.focused_session_id() {
                    self.state.select_session(sid);
                }
                self.ensure_visible_split_sessions_loaded();
                self.sync_secondary_pane_scrolls();
                self.sync_chat_list_reset();
                self.sync_composer_state(cx);
                self.handle_voice_target_changed(cx);
                self.persist_split_layouts();
            }
            Err(msg) => {
                self.state.load_error = Some(msg.to_string());
            }
        }
        cx.notify();
    }

    pub(crate) fn handle_focus_split_pane(&mut self, pane_id: String, cx: &mut Context<Self>) {
        let scope = self.state.active_split_scope();
        let now_ms = now_epoch_ms();
        let Some(layout) = self
            .state
            .split_workspace
            .layout_for_scope_mut(&scope, now_ms)
        else {
            return;
        };
        if !layout.focus_pane(&pane_id) {
            return;
        }
        let target_sid = layout.focused_session_id();
        if let Some(sid) = target_sid {
            self.state.select_session(sid);
        }
        self.ensure_visible_split_sessions_loaded();
        self.sync_chat_list_reset();
        self.sync_inbox_list(false);
        self.sync_composer_state(cx);
        self.sync_subagent_polling(cx);
        self.handle_voice_target_changed(cx);
        self.persist_split_layouts();
        cx.notify();
    }

    pub(crate) fn handle_cycle_split_pane(&mut self, delta: i32, cx: &mut Context<Self>) {
        let scope = self.state.active_split_scope();
        let now_ms = now_epoch_ms();
        let Some(layout) = self
            .state
            .split_workspace
            .layout_for_scope_mut(&scope, now_ms)
        else {
            return;
        };
        if !layout.is_split() {
            return;
        }
        let Some(next_id) = layout.cycle_focus_pane(delta) else {
            return;
        };
        self.handle_focus_split_pane(next_id, cx);
    }

    pub(crate) fn handle_close_split_pane(&mut self, pane_id: String, cx: &mut Context<Self>) {
        let scope = self.state.active_split_scope();
        let now_ms = now_epoch_ms();
        let Some(layout) = self
            .state
            .split_workspace
            .layout_for_scope_mut(&scope, now_ms)
        else {
            return;
        };
        if !layout.close_pane(&pane_id) {
            return;
        }
        let next_sid = layout.focused_session_id();
        if let Some(sid) = next_sid {
            self.state.select_session(sid);
        }
        self.ensure_visible_split_sessions_loaded();
        self.sync_secondary_pane_scrolls();
        self.sync_chat_list_reset();
        self.sync_inbox_list(false);
        self.sync_composer_state(cx);
        self.sync_subagent_polling(cx);
        self.handle_voice_target_changed(cx);
        self.persist_split_layouts();
        cx.notify();
    }

    pub(crate) fn handle_close_focused_split_pane(&mut self, cx: &mut Context<Self>) {
        let Some(pane_id) = self
            .current_active_split_layout()
            .filter(|layout| layout.is_split())
            .map(|layout| layout.focused_pane_id.clone())
        else {
            return;
        };
        self.handle_close_split_pane(pane_id, cx);
    }

    pub(crate) fn handle_maximize_split_pane(&mut self, pane_id: String, cx: &mut Context<Self>) {
        let scope = self.state.active_split_scope();
        let now_ms = now_epoch_ms();
        let Some(layout) = self
            .state
            .split_workspace
            .layout_for_scope_mut(&scope, now_ms)
        else {
            return;
        };
        if !layout.maximize_pane(&pane_id) {
            return;
        }
        let next_sid = layout.focused_session_id();
        if let Some(sid) = next_sid {
            self.state.select_session(sid);
        }
        self.ensure_visible_split_sessions_loaded();
        self.sync_secondary_pane_scrolls();
        self.sync_chat_list_reset();
        self.sync_inbox_list(false);
        self.sync_composer_state(cx);
        self.sync_subagent_polling(cx);
        self.handle_voice_target_changed(cx);
        self.persist_split_layouts();
        cx.notify();
    }

    pub(crate) fn handle_open_subagent_in_split(
        &mut self,
        parent_session_id: String,
        subagent_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now_ms = now_epoch_ms();
        let scope = self.state.active_split_scope();
        self.state.sync_split_layout_with_selection(now_ms);
        let Some(layout) = self.state.split_workspace.ensure_scope_layout(
            &scope,
            Some(parent_session_id.as_str()),
            now_ms,
        ) else {
            self.handle_open_subagent(parent_session_id, subagent_id, window, cx);
            return;
        };
        match layout.open_or_focus_subagent(parent_session_id.clone(), subagent_id.clone()) {
            Ok(_) => {
                self.state.select_session(parent_session_id.clone());
                self.sync_secondary_pane_scrolls();
                self.sync_chat_list_reset();
                self.sync_composer_state(cx);
                self.sync_subagent_polling(cx);
                self.handle_voice_target_changed(cx);
                self.persist_split_layouts();
                self.request_subagent_messages_load(parent_session_id, subagent_id, true, cx);
                cx.notify();
            }
            Err(_) => {
                self.handle_open_subagent(parent_session_id, subagent_id, window, cx);
            }
        }
    }

    pub(crate) fn on_root_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Column resize drags take priority over split-pane divider drags
        // (spec §4.5).
        if self.column_drag.is_some() {
            if event.pressed_button != Some(MouseButton::Left) {
                self.finish_column_drag(cx);
                return;
            }
            self.on_column_drag_move(f32::from(event.position.x), cx);
            return;
        }
        if let Some(drag) = self.diff_split_drag {
            if event.pressed_button != Some(MouseButton::Left) {
                self.diff_split_drag = None;
                self.persist_shell_layout();
                cx.notify();
                return;
            }
            let next_pct = compute_diff_split_drag_pct(drag, f32::from(event.position.x));
            if (self.state.shell_layout.diff_split_pct - next_pct).abs() > f32::EPSILON {
                self.state.shell_layout.diff_split_pct = next_pct;
                cx.notify();
            }
            return;
        }
        if self.chat_selection.as_ref().is_some_and(|s| s.dragging) {
            if event.pressed_button != Some(MouseButton::Left) {
                self.finish_chat_text_selection_drag(cx);
                return;
            }
            self.update_chat_text_selection_drag(event.position, cx);
            return;
        }
        let Some(drag) = self.active_split_drag.clone() else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.active_split_drag = None;
            self.persist_split_layouts();
            cx.notify();
            return;
        }
        let cursor_pos = match drag.direction {
            SplitDirection::Column => f32::from(event.position.x),
            SplitDirection::Row => f32::from(event.position.y),
        };
        let next_left_pct = compute_drag_new_left_pct(&drag, cursor_pos);
        let scope = self.state.active_split_scope();
        if let Some(layout) = self
            .state
            .split_workspace
            .layout_for_scope_mut(&scope, now_epoch_ms())
        {
            layout.resize_branch_pair(&drag.branch_id, drag.left_index, next_left_pct);
            cx.notify();
        }
    }

    pub(crate) fn on_root_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_link_press.clear();
        // Column resize drags finalize before split-pane drags (spec §4.5).
        if self.column_drag.is_some() {
            self.finish_column_drag(cx);
            return;
        }
        if self.diff_split_drag.take().is_some() {
            self.persist_shell_layout();
            cx.notify();
            return;
        }
        if self.chat_selection.as_ref().is_some_and(|s| s.dragging) {
            self.finish_chat_text_selection_drag(cx);
            return;
        }
        if self.active_split_drag.take().is_some() {
            self.persist_split_layouts();
            cx.notify();
        }
    }

    pub(crate) fn render_split_header_controls(
        &self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.detached_session_id.is_some() {
            return div();
        }
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let is_split = self
            .current_active_split_layout()
            .is_some_and(SplitWorkspaceLayout::is_split);
        let focused_pane_id = self
            .current_active_split_layout()
            .map(|l| l.focused_pane_id.clone());
        let sub_sid = session_id.to_string();
        let win_sid = session_id.to_string();
        let can_sub_split = self.state.snapshot.sessions.iter().any(|s| {
            s.id == session_id
                && s.agent_type == AgentType::Antigravity
                && !s.workspace_path.trim().is_empty()
        });

        let split_right_tip = self.shortcut_tooltip("Split right", ShortcutActionId::SplitRight);
        let split_down_tip = self.shortcut_tooltip("Split down", ShortcutActionId::SplitDown);
        let mut row = div()
            .flex()
            .items_center()
            .gap(px(3.0))
            .flex_shrink_0()
            .when(can_sub_split, |el| {
                el.child(
                    crate::ui_kit::with_tooltip(
                        crate::ui_kit::icon_button(
                            "new-sub-in-split-btn",
                            crate::icons::IconName::GitBranchPlus,
                            px(26.0),
                            px(14.0),
                            false,
                            p,
                        ),
                        "New sub-session in split",
                        p,
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        let parent_id = sub_sid.clone();
                        this.handle_split_focused_pane(SplitDirection::Column, None, cx);
                        this.handle_begin_sub_session_draft(parent_id, window, cx);
                    })),
                )
            })
            .child(
                crate::ui_kit::with_tooltip(
                    crate::ui_kit::icon_button(
                        "split-right-btn",
                        crate::icons::IconName::Columns2,
                        px(26.0),
                        px(14.0),
                        false,
                        p,
                    ),
                    split_right_tip,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_split_focused_pane(SplitDirection::Column, None, cx);
                })),
            )
            .child(
                crate::ui_kit::with_tooltip(
                    crate::ui_kit::icon_button(
                        "split-down-btn",
                        crate::icons::IconName::Rows2,
                        px(26.0),
                        px(14.0),
                        false,
                        p,
                    ),
                    split_down_tip,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_split_focused_pane(SplitDirection::Row, None, cx);
                })),
            )
            .child(
                crate::ui_kit::with_tooltip(
                    crate::ui_kit::icon_button(
                        "open-session-new-window-btn",
                        crate::icons::IconName::ExternalLink,
                        px(26.0),
                        px(14.0),
                        false,
                        p,
                    ),
                    "Open in new window",
                    p,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.open_session_in_new_window(win_sid.clone(), cx);
                })),
            );

        if is_split && let Some(pid) = focused_pane_id {
            let max_pid = pid.clone();
            let close_pid = pid;
            row = row
                .child(
                    crate::ui_kit::with_tooltip(
                        crate::ui_kit::icon_button(
                            "split-maximize-btn",
                            crate::icons::IconName::Maximize2,
                            px(26.0),
                            px(13.0),
                            false,
                            p,
                        ),
                        "Maximize pane",
                        p,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_maximize_split_pane(max_pid.clone(), cx);
                    })),
                )
                .child(
                    crate::ui_kit::with_tooltip(
                        crate::ui_kit::icon_button(
                            "split-close-btn",
                            crate::icons::IconName::X,
                            px(26.0),
                            px(14.0),
                            false,
                            p,
                        ),
                        "Close pane",
                        p,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_close_split_pane(close_pid.clone(), cx);
                    })),
                );
        }

        row
    }

    pub(crate) fn render_split_workspace_grid(
        &self,
        now_ms: i64,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let Some(layout) = self.current_active_split_layout().cloned() else {
            return self.render_chat(now_ms, 0.0, window, cx).into_any_element();
        };
        if !layout.is_split() {
            return self.render_chat(now_ms, 0.0, window, cx).into_any_element();
        }
        div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .h_full()
            .bg(p.bg_session_detail)
            .text_color(p.text_primary)
            .child(self.render_split_node(
                &layout,
                &layout.root,
                &layout.focused_pane_id,
                now_ms,
                window,
                cx,
            ))
            .into_any_element()
    }

    fn render_split_node(
        &self,
        layout: &SplitWorkspaceLayout,
        node: &SplitLayoutNode,
        focused_pane_id: &str,
        now_ms: i64,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            SplitLayoutNode::Leaf(leaf) => {
                let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
                let is_focused = leaf.id == focused_pane_id;
                let border_color = if is_focused {
                    p.focus_ring
                } else {
                    p.border_hairline
                };
                let body: AnyElement = match &leaf.target {
                    SplitLeafTarget::Session { session_id } => {
                        if is_focused {
                            self.render_chat(now_ms, 0.0, window, cx).into_any_element()
                        } else {
                            self.render_secondary_session_pane(&leaf.id, session_id, now_ms, cx)
                                .into_any_element()
                        }
                    }
                    SplitLeafTarget::Subagent {
                        parent_session_id,
                        subagent_id,
                    } => self
                        .render_subagent_split_pane(
                            &leaf.id,
                            parent_session_id,
                            subagent_id,
                            is_focused,
                            now_ms,
                            cx,
                        )
                        .into_any_element(),
                };
                let focus_pid = leaf.id.clone();
                div()
                    .id(SharedString::from(format!("split-leaf-{}", leaf.id)))
                    .size_full()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .border_1()
                    .border_color(border_color)
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .when(!is_focused, |el| {
                        el.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _event, _window, cx| {
                                this.handle_focus_split_pane(focus_pid.clone(), cx);
                            }),
                        )
                    })
                    .child(body)
                    .into_any_element()
            }
            SplitLayoutNode::Split(branch) => {
                let is_col = branch.direction == SplitDirection::Column;
                let mut container = div()
                    .size_full()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .flex()
                    .when(is_col, |el| el.flex_row())
                    .when(!is_col, |el| el.flex_col());

                let branch_frac = layout.branch_axis_fraction(&branch.id, branch.direction);
                let count = branch.children.len();
                for idx in 0..count {
                    let pct = branch
                        .sizes
                        .get(idx)
                        .copied()
                        .unwrap_or(100.0 / count as f32);
                    let child = &branch.children[idx];
                    container = container.child(
                        div()
                            .flex_basis(relative((pct / 100.0).clamp(0.05, 1.0)))
                            .flex_grow()
                            .flex_shrink()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .h_full()
                            .w_full()
                            .overflow_hidden()
                            .child(self.render_split_node(
                                layout,
                                child,
                                focused_pane_id,
                                now_ms,
                                window,
                                cx,
                            )),
                    );

                    if idx + 1 < count {
                        let is_dragging = self
                            .active_split_drag
                            .as_ref()
                            .is_some_and(|d| d.branch_id == branch.id && d.left_index == idx);
                        let drag_branch_id = branch.id.clone();
                        let direction = branch.direction;
                        let initial_left_pct = branch.sizes.get(idx).copied().unwrap_or(50.0);
                        let initial_right_pct = branch.sizes.get(idx + 1).copied().unwrap_or(50.0);
                        let pair_total = initial_left_pct + initial_right_pct;
                        let divider_id =
                            SharedString::from(format!("split-divider-{}-{idx}", branch.id));

                        let cursor = if is_col {
                            CursorStyle::ResizeLeftRight
                        } else {
                            CursorStyle::ResizeUpDown
                        };
                        let divider_p =
                            crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
                        let focus_ring = divider_p.focus_ring;
                        let divider = div()
                            .id(divider_id)
                            .flex_shrink_0()
                            .when(is_col, |el| el.w(px(SPLIT_DIVIDER_SIZE_PX)).h_full())
                            .when(!is_col, |el| el.h(px(SPLIT_DIVIDER_SIZE_PX)).w_full())
                            .bg(if is_dragging {
                                focus_ring
                            } else {
                                divider_p.border_hairline
                            })
                            .hover(move |style| style.bg(focus_ring))
                            .cursor(cursor)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    if event.click_count >= 2 {
                                        let scope = this.state.active_split_scope();
                                        if let Some(layout) = this
                                            .state
                                            .split_workspace
                                            .layout_for_scope_mut(&scope, now_epoch_ms())
                                        {
                                            layout.reset_branch_sizes(&drag_branch_id);
                                            this.persist_split_layouts();
                                            cx.notify();
                                        }
                                        return;
                                    }
                                    let vp = window.viewport_size();
                                    // Effective Column-3 width honors the
                                    // persisted shell layout and collapse
                                    // state (spec §4.5).
                                    let column3_w = crate::shell_layout::column3_width(
                                        &this.state.shell_layout,
                                        f32::from(vp.width),
                                        this.state.sidebar_collapsed,
                                    );
                                    let axis_span_px = compute_split_axis_span_px(
                                        f32::from(vp.height),
                                        column3_w,
                                        direction,
                                        branch_frac,
                                    );
                                    let start_pos_px = match direction {
                                        SplitDirection::Column => f32::from(event.position.x),
                                        SplitDirection::Row => f32::from(event.position.y),
                                    };
                                    this.active_split_drag = Some(ActiveSplitDrag {
                                        branch_id: drag_branch_id.clone(),
                                        left_index: idx,
                                        direction,
                                        start_pos_px,
                                        initial_left_pct,
                                        pair_total,
                                        axis_span_px,
                                    });
                                    cx.notify();
                                }),
                            );
                        container = container.child(divider);
                    }
                }

                container.into_any_element()
            }
        }
    }

    fn render_secondary_session_pane(
        &self,
        pane_id: &str,
        session_id: &str,
        now_ms: i64,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let sess_opt = self
            .state
            .snapshot
            .sessions
            .iter()
            .find(|s| s.id == session_id);
        let title = sess_opt
            .map(|s| {
                let t = s.title.trim();
                if t.is_empty() { s.id.as_str() } else { t }
            })
            .unwrap_or(session_id)
            .to_string();
        let agent_label = sess_opt
            .map(|s| s.agent_type.display_name().to_string())
            .unwrap_or_default();
        let status_indicator = sess_opt
            .map(|s| {
                let st = self.state.effective_session_status(s);
                let waiting_subagents = self.state.effective_waiting_subagents(s);
                crate::ui_kit::resolve_session_status_indicator(st, waiting_subagents)
            })
            .and_then(|ind| {
                crate::ui_kit::session_status_indicator(
                    gpui::ElementId::Name(format!("split-spin-{pane_id}-{session_id}").into()),
                    ind,
                    px(13.0),
                    true,
                    p,
                )
            });
        let pending_count = self
            .state
            .pending_permissions
            .values()
            .filter(|perm| perm.belongs_to_session(session_id))
            .count();

        let split_col_pid = pane_id.to_string();
        let split_row_pid = pane_id.to_string();
        let max_pid = pane_id.to_string();
        let close_pid = pane_id.to_string();

        let mut header = div()
            .w_full()
            .min_h(px(44.0))
            .px(px(12.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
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
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(title),
                    )
                    .when(!agent_label.is_empty(), |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(p.bg_raised)
                                .text_size(px(10.0))
                                .text_color(p.text_secondary)
                                .child(agent_label),
                        )
                    })
                    .when_some(status_indicator, |el, indicator_el| el.child(indicator_el))
                    .when(pending_count > 0, |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(px(999.0))
                                .bg(p.accent_amber_surface)
                                .border_1()
                                .border_color(p.accent_amber_border)
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.accent_amber_ink)
                                .child(format!("{pending_count} pending")),
                        )
                    }),
            );

        let pane_controls = div()
            .flex()
            .items_center()
            .gap(px(2.0))
            .flex_shrink_0()
            .child(
                crate::ui_kit::with_tooltip(
                    crate::ui_kit::icon_button(
                        SharedString::from(format!("sec-split-r-{pane_id}")),
                        crate::icons::IconName::Columns2,
                        px(24.0),
                        px(13.0),
                        false,
                        p,
                    ),
                    "Split right",
                    p,
                )
                .on_mouse_down(MouseButton::Left, |_e, _w, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _e, _w, cx| {
                    cx.stop_propagation();
                    this.handle_split_specific_pane(
                        split_col_pid.clone(),
                        SplitDirection::Column,
                        cx,
                    );
                })),
            )
            .child(
                crate::ui_kit::with_tooltip(
                    crate::ui_kit::icon_button(
                        SharedString::from(format!("sec-split-d-{pane_id}")),
                        crate::icons::IconName::Rows2,
                        px(24.0),
                        px(13.0),
                        false,
                        p,
                    ),
                    "Split down",
                    p,
                )
                .on_mouse_down(MouseButton::Left, |_e, _w, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _e, _w, cx| {
                    cx.stop_propagation();
                    this.handle_split_specific_pane(split_row_pid.clone(), SplitDirection::Row, cx);
                })),
            )
            .child(
                crate::ui_kit::with_tooltip(
                    crate::ui_kit::icon_button(
                        SharedString::from(format!("sec-max-{pane_id}")),
                        crate::icons::IconName::Maximize2,
                        px(24.0),
                        px(12.0),
                        false,
                        p,
                    ),
                    "Maximize pane",
                    p,
                )
                .on_mouse_down(MouseButton::Left, |_e, _w, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _e, _w, cx| {
                    cx.stop_propagation();
                    this.handle_maximize_split_pane(max_pid.clone(), cx);
                })),
            )
            .child(
                crate::ui_kit::with_tooltip(
                    crate::ui_kit::icon_button(
                        SharedString::from(format!("sec-close-{pane_id}")),
                        crate::icons::IconName::X,
                        px(24.0),
                        px(13.0),
                        false,
                        p,
                    ),
                    "Close pane",
                    p,
                )
                .on_mouse_down(MouseButton::Left, |_e, _w, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _e, _w, cx| {
                    cx.stop_propagation();
                    this.handle_close_split_pane(close_pid.clone(), cx);
                })),
            );
        header = header.child(pane_controls);

        let msgs = self
            .state
            .messages_by_session
            .get(session_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let start = msgs.len().saturating_sub(SECONDARY_PANE_MAX_MESSAGES);
        let visible_msgs = &msgs[start..];
        let session_subagents = sess_opt.map(|s| s.subagents.as_slice()).unwrap_or(&[]);
        let slots = build_secondary_pane_subagent_slots(visible_msgs, session_subagents);
        let open_split_ids = self.active_split_subagent_ids();
        let view_entity = cx.entity().clone();

        let mut msg_list = div().w_full().flex().flex_col().gap(px(8.0));
        if visible_msgs.is_empty() {
            msg_list = msg_list.child(
                div()
                    .w_full()
                    .py(px(24.0))
                    .flex()
                    .justify_center()
                    .text_size(px(12.5))
                    .text_color(p.text_muted)
                    .child("No messages in this session yet."),
            );
        }
        for (slot_ix, slot) in slots.into_iter().enumerate() {
            match slot {
                SecondaryPaneChatSlot::Message { message_index } => {
                    if let Some(msg) = visible_msgs.get(message_index) {
                        msg_list = msg_list.child(self.render_compact_pane_message(
                            pane_id,
                            session_id,
                            message_index,
                            msg,
                            now_ms,
                            false,
                            cx,
                        ));
                    }
                }
                SecondaryPaneChatSlot::SubagentGroup { entries } => {
                    msg_list = msg_list.child(self.render_inline_subagent_group_for_session(
                        &format!("sec-{pane_id}-inline-{slot_ix}"),
                        session_id,
                        session_subagents,
                        &entries,
                        &open_split_ids,
                        p,
                        view_entity.clone(),
                    ));
                }
                SecondaryPaneChatSlot::SubagentsFallback { subagent_ids } => {
                    if let Some(sess) = sess_opt
                        && let Some(card) = self.render_subagents_fallback_for_session(
                            &format!("sec-{pane_id}-fallback"),
                            sess,
                            &subagent_ids,
                            &open_split_ids,
                            p,
                            view_entity.clone(),
                        )
                    {
                        msg_list = msg_list.child(card);
                    }
                }
            }
        }
        if let Some(turn) = self.state.streaming_turns.get(session_id) {
            let view_ent = cx.entity();
            let link_ctx = Some(crate::markdown::MarkdownFileLinkCtx {
                view_entity: &view_ent,
                session_id,
            });
            let mut stream_card = div()
                .w_full()
                .min_w(px(0.0))
                .p(px(10.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(p.status_positive_border)
                .bg(p.bg_card)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(crate::ui_kit::status_spinner(
                            SharedString::from(format!("sec-stream-spin-{pane_id}")),
                            crate::ui_kit::StatusSpinnerTone::Running,
                            px(11.0),
                            p,
                        ))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.status_positive_ink)
                                .child("Streaming..."),
                        ),
                );

            if !turn.blocks.is_empty() {
                let block_count = turn.blocks.len();
                for (b_idx, block) in turn.blocks.iter().enumerate() {
                    let is_last = b_idx.saturating_add(1) == block_count;
                    match block {
                        agent_desk_core::streaming::StreamingBlock::Thinking { text, .. } => {
                            let label = crate::chat_view::streaming_thinking_header_label(
                                is_last, false, text,
                            );
                            stream_card = stream_card.child(
                                div()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .px(px(7.0))
                                    .py(px(4.0))
                                    .rounded(px(5.0))
                                    .bg(p.bg_deep)
                                    .text_size(px(11.5))
                                    .text_color(p.text_muted)
                                    .child(label),
                            );
                        }
                        agent_desk_core::streaming::StreamingBlock::ToolGroup { calls, .. } => {
                            let mut tools_col = div()
                                .w_full()
                                .min_w(px(0.0))
                                .px(px(7.0))
                                .py(px(5.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(p.border_hairline)
                                .bg(p.bg_deep)
                                .flex()
                                .flex_col()
                                .gap(px(3.0));
                            for (c_idx, call) in calls.iter().enumerate() {
                                let st_icon: gpui::AnyElement = match call.status {
                                    agent_desk_core::acp::AcpToolStatus::Running => {
                                        crate::ui_kit::status_spinner(
                                            SharedString::from(format!(
                                                "sec-step-spin-{pane_id}-{b_idx}-{c_idx}"
                                            )),
                                            crate::ui_kit::StatusSpinnerTone::Running,
                                            px(11.0),
                                            p,
                                        )
                                    }
                                    agent_desk_core::acp::AcpToolStatus::Completed => {
                                        crate::icons::icon(
                                            crate::icons::IconName::CheckCircle,
                                            p.status_positive_ink,
                                            px(11.0),
                                        )
                                        .into_any_element()
                                    }
                                    agent_desk_core::acp::AcpToolStatus::Failed => {
                                        crate::icons::icon(
                                            crate::icons::IconName::XCircle,
                                            p.status_negative_ink,
                                            px(11.0),
                                        )
                                        .into_any_element()
                                    }
                                };
                                tools_col = tools_col.child(
                                    div()
                                        .w_full()
                                        .min_w(px(0.0))
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .child(st_icon)
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .truncate()
                                                .font_family("Menlo")
                                                .text_size(px(11.0))
                                                .text_color(p.text_secondary)
                                                .child(call.title.clone()),
                                        ),
                                );
                            }
                            stream_card = stream_card.child(tools_col);
                        }
                        agent_desk_core::streaming::StreamingBlock::AssistantText { id, text } => {
                            stream_card = stream_card.child(
                                crate::markdown::render_markdown_with_file_links(
                                    text,
                                    &format!("sec-stream-{pane_id}-{id}"),
                                    p,
                                    p.text_primary,
                                    link_ctx,
                                ),
                            );
                        }
                    }
                }
            } else if turn.assistant_text.trim().is_empty() {
                stream_card = stream_card.child(
                    div()
                        .text_size(px(12.0))
                        .text_color(p.text_muted)
                        .child("Thinking..."),
                );
            } else {
                stream_card = stream_card.child(crate::markdown::render_markdown_with_file_links(
                    &turn.assistant_text,
                    &format!("sec-stream-{pane_id}"),
                    p,
                    p.text_primary,
                    link_ctx,
                ));
            }

            msg_list = msg_list.child(stream_card);
        }

        let scroll_handle = self.secondary_pane_scrolls.get(pane_id);
        let mut body_scroll = div()
            .id(SharedString::from(format!("sec-pane-scroll-{pane_id}")))
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .p(px(12.0))
            .child(msg_list);
        if let Some(handle) = scroll_handle {
            body_scroll = body_scroll.track_scroll(handle);
        }

        let footer = div()
            .w_full()
            .px(px(12.0))
            .py(px(7.0))
            .border_t_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .text_size(px(11.5))
            .text_color(p.text_muted)
            .child("Click this pane to focus and compose...");

        div()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .bg(p.bg_session_detail)
            .flex()
            .flex_col()
            .child(header)
            .child(body_scroll)
            .child(footer)
    }

    fn render_subagent_split_pane(
        &self,
        pane_id: &str,
        parent_session_id: &str,
        subagent_id: &str,
        is_focused: bool,
        now_ms: i64,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let tinted = |color: gpui::Rgba, alpha: f32| gpui::Rgba { a: alpha, ..color };
        let sub_info = self
            .subagent_info_cache
            .get(subagent_id)
            .filter(|cached| cached.parent_id == parent_session_id);
        let name = subagent_display_name(subagent_id, sub_info);
        let role = sub_info
            .map(|s| s.role.trim())
            .filter(|r| !r.is_empty())
            .map(str::to_string);
        let subagent_perm_count = self
            .state
            .pending_permissions
            .values()
            .filter(|perm| perm.session_id == subagent_id)
            .count();
        let has_perm = subagent_perm_count > 0;
        let status_indicator = if let Some(sub) = sub_info {
            crate::ui_kit::resolve_subagent_status_indicator(sub, has_perm)
        } else if has_perm {
            crate::ui_kit::SessionStatusIndicator::Spinner(crate::ui_kit::StatusSpinnerTone::Warn)
        } else {
            crate::ui_kit::SessionStatusIndicator::Hidden
        };
        let status_indicator_el = crate::ui_kit::session_status_indicator(
            gpui::ElementId::Name(format!("sub-split-spin-{pane_id}-{subagent_id}").into()),
            status_indicator,
            px(13.0),
            true,
            p,
        );
        let can_stop = has_perm || sub_info.is_some_and(is_subagent_active);
        let is_stopping = self.state.subagent_stopping_ids.contains(subagent_id);

        let refresh_pid = parent_session_id.to_string();
        let refresh_sid = subagent_id.to_string();
        let stop_pid = parent_session_id.to_string();
        let stop_sid = subagent_id.to_string();
        let close_pane_id = pane_id.to_string();
        let hover_bg = p.bg_hover;

        let mut controls = div()
            .flex()
            .items_center()
            .gap(px(3.0))
            .flex_shrink_0()
            .child(
                crate::ui_kit::with_tooltip(
                    crate::ui_kit::icon_button(
                        SharedString::from(format!("sub-split-refresh-{pane_id}")),
                        crate::icons::IconName::RefreshCw,
                        px(24.0),
                        px(13.0),
                        false,
                        p,
                    ),
                    "Refresh subagent",
                    p,
                )
                .on_mouse_down(MouseButton::Left, |_e, _w, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _e, _w, cx| {
                    cx.stop_propagation();
                    this.request_subagent_messages_load(
                        refresh_pid.clone(),
                        refresh_sid.clone(),
                        true,
                        cx,
                    );
                    this.trigger_background_reload(false, cx);
                })),
            );
        if can_stop {
            let stop_btn = div()
                .id(SharedString::from(format!("sub-split-stop-{pane_id}")))
                .px(px(7.0))
                .py(px(3.0))
                .rounded(px(5.0))
                .border_1()
                .border_color(if is_stopping {
                    p.border_hairline
                } else {
                    p.status_negative_border
                })
                .bg(if is_stopping {
                    p.bg_raised
                } else {
                    p.status_negative_surface
                })
                .hover(move |s| s.bg(if is_stopping { p.bg_raised } else { hover_bg }))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if is_stopping {
                    p.text_muted
                } else {
                    p.status_negative_ink
                })
                .on_mouse_down(MouseButton::Left, |_e, _w, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _e, _w, cx| {
                    cx.stop_propagation();
                    if !is_stopping {
                        this.handle_stop_subagent(stop_pid.clone(), stop_sid.clone(), cx);
                    }
                }))
                .child(crate::icons::icon(
                    crate::icons::IconName::Square,
                    if is_stopping {
                        p.text_muted
                    } else {
                        p.status_negative_ink
                    },
                    px(9.0),
                ))
                .child(if is_stopping { "Stopping..." } else { "Stop" });
            controls = controls.child(stop_btn);
        }
        controls = controls.child(
            crate::ui_kit::with_tooltip(
                crate::ui_kit::icon_button(
                    SharedString::from(format!("sub-split-close-{pane_id}")),
                    crate::icons::IconName::X,
                    px(24.0),
                    px(13.0),
                    false,
                    p,
                ),
                "Close subagent pane",
                p,
            )
            .on_mouse_down(MouseButton::Left, |_e, _w, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _e, _w, cx| {
                cx.stop_propagation();
                this.handle_close_split_pane(close_pane_id.clone(), cx);
            })),
        );

        let header = div()
            .w_full()
            .min_h(px(44.0))
            .px(px(12.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(if is_focused { p.bg_raised } else { p.bg_card })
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
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(tinted(p.diff_renamed_ink, 0.14))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.diff_renamed_ink)
                            .child("Subagent"),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(name),
                    )
                    .when_some(role, |el, r| {
                        el.child(
                            div()
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(p.text_muted)
                                .child(r),
                        )
                    })
                    .when_some(status_indicator_el, |el, indicator_el| {
                        el.child(indicator_el)
                    }),
            )
            .child(controls);

        let msgs = self
            .state
            .subagent_messages
            .get(subagent_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut msg_list = div().w_full().flex().flex_col().gap(px(8.0));
        if msgs.is_empty() {
            let empty_msg = if self.state.subagent_loading.as_deref() == Some(subagent_id) {
                "Loading subagent progress..."
            } else {
                "No messages recorded for this subagent yet."
            };
            msg_list = msg_list.child(
                div()
                    .w_full()
                    .py(px(24.0))
                    .flex()
                    .justify_center()
                    .text_size(px(12.5))
                    .text_color(p.text_muted)
                    .child(empty_msg),
            );
        } else {
            let start = msgs.len().saturating_sub(SECONDARY_PANE_MAX_MESSAGES);
            for (ix, msg) in msgs[start..].iter().enumerate() {
                msg_list = msg_list.child(self.render_compact_pane_message(
                    pane_id,
                    parent_session_id,
                    ix,
                    msg,
                    now_ms,
                    true,
                    cx,
                ));
            }
        }

        let scroll_handle = self.secondary_pane_scrolls.get(pane_id);
        let mut body_scroll = div()
            .id(SharedString::from(format!("sub-pane-scroll-{pane_id}")))
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .p(px(12.0))
            .child(msg_list);
        if let Some(handle) = scroll_handle {
            body_scroll = body_scroll.track_scroll(handle);
        }

        let status_note = if sub_info.is_some_and(|s| s.status == SessionStatus::Running) {
            "Read-only · Live progress updates automatically"
        } else {
            "Read-only · Use Quote to follow up in parent session"
        };
        let show_mic = is_focused
            && crate::voice_state::should_show_subagent_mic(
                self.state.voice.settings.enabled,
                self.state.voice.stt_supported,
                subagent_perm_count,
                self.state.voice.speaking,
                self.state.voice.listening,
            );

        div()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .bg(p.bg_session_detail)
            .flex()
            .flex_col()
            .child(header)
            .child(body_scroll)
            .child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(12.0))
                    .py(px(6.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(p.text_muted)
                            .child(status_note),
                    )
                    .when(show_mic, |el| {
                        el.child(
                            self.render_voice_mic_button(
                                SharedString::from(format!(
                                    "subagent-split-voice-mic-btn-{pane_id}"
                                )),
                                crate::voice_state::VoiceSttOrigin::Subagent,
                                None,
                                24.0,
                                p,
                                cx,
                            )
                            .on_mouse_down(MouseButton::Left, |_e, _w, cx| cx.stop_propagation()),
                        )
                    }),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_compact_pane_message(
        &self,
        pane_id: &str,
        source_session_id: &str,
        ix: usize,
        msg: &ChatMessage,
        now_ms: i64,
        is_subagent: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let tinted = |color: gpui::Rgba, alpha: f32| gpui::Rgba { a: alpha, ..color };
        let hover_bg = p.bg_hover;
        let role_key = msg.role.trim().to_ascii_lowercase();
        let is_user = role_key == "user";
        let rel_time = format_relative_time(msg.created_at_ms, now_ms);
        let quote_opt = quote_from_chat_message(msg, source_session_id)
            .or_else(|| quote_from_tool_output(msg, source_session_id));

        let mut meta_right = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
        if !rel_time.is_empty() {
            meta_right = meta_right.child(
                div()
                    .text_size(px(10.0))
                    .text_color(p.text_muted)
                    .child(rel_time),
            );
        }
        if let Some(quote) = quote_opt {
            let btn = div()
                .id(SharedString::from(format!(
                    "pane-quote-{pane_id}-{ix}-{}",
                    msg.id
                )))
                .flex_shrink_0()
                .px(px(6.0))
                .py(px(1.5))
                .rounded(px(4.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_raised)
                .hover(move |style| style.bg(hover_bg))
                .cursor_pointer()
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_secondary)
                .on_mouse_down(MouseButton::Left, |_e, _w, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _e, window, cx| {
                    cx.stop_propagation();
                    this.handle_set_quote_reply(quote.clone(), window, cx);
                }))
                .child("Quote");
            meta_right = meta_right.child(btn);
        }

        let body_text = if !msg.content.trim().is_empty() {
            msg.content.clone()
        } else if !msg.tool_name.trim().is_empty() {
            crate::chat_view::format_tool_step_label(&msg.tool_name, &msg.tool_args, "")
        } else {
            String::new()
        };

        div()
            .w_full()
            .p(px(9.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(if is_user {
                p.msg_user_border
            } else if is_subagent && role_key == "system" {
                tinted(p.diff_renamed_ink, 0.35)
            } else {
                p.border_hairline
            })
            .bg(if is_user { p.msg_user_bg } else { p.bg_card })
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
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if is_user {
                                p.msg_user_ink
                            } else {
                                p.text_secondary
                            })
                            .child(role_display_name(&msg.role).to_string()),
                    )
                    .child(meta_right),
            )
            .when(!body_text.is_empty(), |el| {
                let view_ent = cx.entity();
                el.child(crate::markdown::render_markdown_with_file_links(
                    &body_text,
                    &format!("pane-{pane_id}-m{ix}"),
                    p,
                    if is_user {
                        p.msg_user_ink
                    } else {
                        p.text_primary
                    },
                    Some(crate::markdown::MarkdownFileLinkCtx {
                        view_entity: &view_ent,
                        session_id: source_session_id,
                    }),
                ))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::models::PromptAttachment;
    use gpui::Modifiers;

    fn ks(key: &str, key_char: Option<&str>, mods: Modifiers) -> Keystroke {
        Keystroke {
            modifiers: mods,
            key: key.to_string(),
            key_char: key_char.map(str::to_string),
        }
    }

    #[test]
    fn resolve_shortcut_dispatch_gates_inputs_ime_and_modals() {
        let effective = resolve_effective_bindings(&HashMap::new());

        // Single key fires outside text inputs when no modal is open.
        let r_ks = ks("r", Some("r"), Modifiers::default());
        assert_eq!(
            resolve_shortcut_dispatch(&r_ks, &effective, &ActiveModal::None, false, false),
            Some(ShortcutActionId::ToggleRunningFilter)
        );
        // Blocked inside focused text input or during IME composition.
        assert_eq!(
            resolve_shortcut_dispatch(&r_ks, &effective, &ActiveModal::None, true, false),
            None
        );
        assert_eq!(
            resolve_shortcut_dispatch(&r_ks, &effective, &ActiveModal::None, false, true),
            None
        );

        // `Mod+K` fires even inside focused text input and inside other modals.
        let cmd_k = ks(
            "k",
            None,
            Modifiers {
                platform: true,
                ..Modifiers::default()
            },
        );
        assert_eq!(
            resolve_shortcut_dispatch(&cmd_k, &effective, &ActiveModal::None, true, false),
            Some(ShortcutActionId::OpenSpotlight)
        );
        assert_eq!(
            resolve_shortcut_dispatch(&cmd_k, &effective, &ActiveModal::LabelManager, false, false),
            Some(ShortcutActionId::OpenSpotlight)
        );

        // `?` toggles shortcuts modal closed when Shortcuts modal is open, blocked in other modals.
        let q_ks = ks(
            "/",
            Some("?"),
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        );
        assert_eq!(
            resolve_shortcut_dispatch(&q_ks, &effective, &ActiveModal::Shortcuts, false, false),
            Some(ShortcutActionId::OpenShortcutsHelp)
        );
        assert_eq!(
            resolve_shortcut_dispatch(&q_ks, &effective, &ActiveModal::LabelManager, false, false),
            None
        );

        // New sidebar / workspace shortcuts dispatch outside inputs and stay blocked inside inputs.
        for (key, expected) in [
            ("a", ShortcutActionId::ShowAllSessions),
            ("f", ShortcutActionId::ShowRecentlyFinished),
            ("e", ShortcutActionId::OpenExtensions),
            ("p", ShortcutActionId::OpenPullRequests),
            ("t", ShortcutActionId::ToggleTheme),
        ] {
            let keystroke = ks(key, Some(key), Modifiers::default());
            assert_eq!(
                resolve_shortcut_dispatch(&keystroke, &effective, &ActiveModal::None, false, false),
                Some(expected)
            );
            assert_eq!(
                resolve_shortcut_dispatch(&keystroke, &effective, &ActiveModal::None, true, false),
                None
            );
        }

        // `Mod+Alt+B` toggles the right pane even when a text input is focused.
        let cmd_alt_b = ks(
            "b",
            None,
            Modifiers {
                platform: true,
                alt: true,
                ..Modifiers::default()
            },
        );
        assert_eq!(
            resolve_shortcut_dispatch(&cmd_alt_b, &effective, &ActiveModal::None, false, false),
            Some(ShortcutActionId::ToggleRightPane)
        );
        assert_eq!(
            resolve_shortcut_dispatch(&cmd_alt_b, &effective, &ActiveModal::None, true, false),
            Some(ShortcutActionId::ToggleRightPane)
        );

        // `Mod+,` opens Settings even inside inputs and toggles Settings closed when already open.
        let cmd_comma = ks(
            ",",
            None,
            Modifiers {
                platform: true,
                ..Modifiers::default()
            },
        );
        assert_eq!(
            resolve_shortcut_dispatch(&cmd_comma, &effective, &ActiveModal::None, true, false),
            Some(ShortcutActionId::OpenSettings)
        );
        assert_eq!(
            resolve_shortcut_dispatch(&cmd_comma, &effective, &ActiveModal::Settings, false, false),
            Some(ShortcutActionId::OpenSettings)
        );

        // `Mod+1`/`Mod+2`/`Mod+3` focus columns 1, 2, 3 even while a text input is focused.
        for (digit, expected) in [
            ("1", ShortcutActionId::FocusSidebar),
            ("2", ShortcutActionId::FocusInbox),
            ("3", ShortcutActionId::FocusChat),
        ] {
            let cmd_digit = ks(
                digit,
                None,
                Modifiers {
                    platform: true,
                    ..Modifiers::default()
                },
            );
            assert_eq!(
                resolve_shortcut_dispatch(&cmd_digit, &effective, &ActiveModal::None, true, false),
                Some(expected)
            );
            assert_eq!(
                resolve_shortcut_dispatch(&cmd_digit, &effective, &ActiveModal::None, false, false),
                Some(expected)
            );
        }
    }

    #[test]
    fn split_drag_span_and_delta_compute_nested_pixels_accurately() {
        // Column direction consumes the effective Column-3 width directly;
        // the caller resolves it via `shell_layout::column3_width`.
        let span = compute_split_axis_span_px(900.0, 1000.0, SplitDirection::Column, 0.5);
        assert!((span - 500.0).abs() < 0.01);

        let collapsed_span = compute_split_axis_span_px(900.0, 1240.0, SplitDirection::Column, 1.0);
        assert!((collapsed_span - 1240.0).abs() < 0.01);

        let drag = ActiveSplitDrag {
            branch_id: "b1".to_string(),
            left_index: 0,
            direction: SplitDirection::Column,
            start_pos_px: 400.0,
            initial_left_pct: 50.0,
            pair_total: 100.0,
            axis_span_px: 500.0,
        };
        assert!((compute_drag_new_left_pct(&drag, 450.0) - 60.0).abs() < 0.01);
        assert!((compute_drag_new_left_pct(&drag, 1200.0) - 100.0).abs() < 0.01);
    }

    #[test]
    fn composer_allows_empty_submit_when_pending_quote_present() {
        assert!(!composer_allows_empty_submit(&[], false, false));
        assert!(composer_allows_empty_submit(&[], false, true));

        let ready = vec![ComposerAttachmentItem::ready_upload(
            1,
            PromptAttachment::default(),
            None,
        )];
        assert!(composer_allows_empty_submit(&ready, false, false));
    }

    #[test]
    fn classify_column_nav_key_accepts_arrows_jk_enter_and_rejects_modifiers() {
        assert_eq!(
            classify_column_nav_key(&ks("up", None, Modifiers::default())),
            Some(ColumnNavKey::Prev)
        );
        assert_eq!(
            classify_column_nav_key(&ks("k", Some("k"), Modifiers::default())),
            Some(ColumnNavKey::Prev)
        );
        assert_eq!(
            classify_column_nav_key(&ks("down", None, Modifiers::default())),
            Some(ColumnNavKey::Next)
        );
        assert_eq!(
            classify_column_nav_key(&ks("j", Some("j"), Modifiers::default())),
            Some(ColumnNavKey::Next)
        );
        assert_eq!(
            classify_column_nav_key(&ks("enter", None, Modifiers::default())),
            Some(ColumnNavKey::Confirm)
        );
        assert_eq!(
            classify_column_nav_key(&ks(
                "j",
                None,
                Modifiers {
                    platform: true,
                    ..Modifiers::default()
                }
            )),
            None
        );
        assert_eq!(
            classify_column_nav_key(&ks(
                "down",
                None,
                Modifiers {
                    shift: true,
                    ..Modifiers::default()
                }
            )),
            None
        );
    }
}
