//! GPUI `AgentDeskView` keyboard navigation dispatch and action builders for
//! dropdown menus, popovers, and context menus.

use std::path::Path;

use agent_desk_core::auto_approve::AutoApproveScope;
use agent_desk_core::automation::{AutomationActionKind, AutomationScheduleKind};
use agent_desk_core::extensions::MCPTransport;
use agent_desk_core::gitforge::GitProvider;
use agent_desk_core::models::{AgentType, Session, SessionLifecycleState};
use gpui::{Context, Entity, Keystroke, Window};

use crate::composer::ComposerView;
use crate::extensions_state::ExtensionsModalKind;
use crate::gitforge_state::GitForgeAccountsTab;
use crate::inbox_state::{
    SessionMenuItem, build_inbox_view_switcher_model, build_session_context_menu_items,
    flatten_inbox_switcher_targets, inbox_switcher_scroll_child_index,
};
use crate::menu_nav::{
    ComposerPlusAction, ComposerThreadAction, HeaderSessionMenuAction, MenuNavKey,
    WorkflowAttachPopoverAction, apply_menu_nav_key, classify_menu_nav_key,
    composer_plus_menu_entries, cycle_index, move_cherry_pick_branch_index, next_focus_index,
};
use crate::project_manager_state::ProjectManagerTab;
use crate::remote_access_state::SettingsTab;
use crate::sidebar_view::{GroupMenuItem, ProjectMenuItem, SidebarPopoverTarget, group_menu_model};
use crate::state::{ActiveHeaderPopover, ActiveModal, ChatViewMode, normalize_project_key};
use crate::view::{
    AgentDeskView, is_session_active_for_metadata, lifecycle_api_value,
    normalize_project_path_for_compare, now_epoch_ms, session_has_queued_prompts,
};
use crate::workflow_state::{
    WorkflowAttachDraft, WorkflowRunLauncherMode, filter_workflow_templates_by_query,
    filter_workflow_templates_for_project, workflow_starter_presets,
};
use crate::workflow_view::{
    active_attach_project_context, active_attach_workspace_filter,
    collect_workflow_attachable_sessions, composer_attach_exclude_session_id,
    is_workflow_attach_disabled,
};

impl AgentDeskView {
    /// Ordered interactive actions rendered inside `ActiveHeaderPopover::SessionMenu`.
    /// Each entry is `(action, enabled)` so visual indices and keyboard navigation
    /// stay strictly aligned.
    pub(crate) fn header_session_menu_actions(
        &self,
        sess: &Session,
    ) -> Vec<(HeaderSessionMenuAction, bool)> {
        let is_child = !sess.parent_session_id.trim().is_empty();
        let can_create_sub = sess.agent_type == AgentType::Antigravity
            && (!sess.workspace_path.trim().is_empty()
                || agent_desk_core::metadata::resolve_root_session_id(
                    &self.state.snapshot.sessions,
                    &sess.id,
                )
                .and_then(|rid| {
                    self.state
                        .snapshot
                        .sessions
                        .iter()
                        .find(|candidate| candidate.id == rid)
                })
                .is_some_and(|root| !root.workspace_path.trim().is_empty()));

        let mut actions = vec![
            (HeaderSessionMenuAction::TogglePin, true),
            (
                HeaderSessionMenuAction::ToggleAutoApprove,
                !self.auto_approve_pending,
            ),
            (HeaderSessionMenuAction::ToggleThinking, true),
        ];

        if !is_child {
            actions.push((HeaderSessionMenuAction::OpenGroupPicker, true));
        }
        if can_create_sub {
            actions.push((HeaderSessionMenuAction::CreateSubSession, true));
        }
        if is_child {
            actions.push((
                HeaderSessionMenuAction::OpenParent(sess.parent_session_id.trim().to_string()),
                true,
            ));
            actions.push((HeaderSessionMenuAction::DetachFromParent, true));
        } else if self.state.can_attach_parent(&sess.id) {
            actions.push((HeaderSessionMenuAction::AttachParent, true));
        }

        actions.push((HeaderSessionMenuAction::ToggleVoice, true));
        actions.push((HeaderSessionMenuAction::OpenVoiceSettings, true));

        if !sess.workspace_path.trim().is_empty() {
            if !self.state.editors.editors.is_empty() {
                actions.push((
                    HeaderSessionMenuAction::OpenDefaultEditor(sess.workspace_path.clone()),
                    true,
                ));
            }
            actions.push((
                HeaderSessionMenuAction::OpenInFinder(sess.workspace_path.clone()),
                true,
            ));
        }

        actions.push((HeaderSessionMenuAction::MoveProject, true));
        actions.push((HeaderSessionMenuAction::DeleteSession, true));
        actions
    }

    pub(crate) fn execute_header_session_menu_action(
        &mut self,
        sess: &Session,
        action: HeaderSessionMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu_nav_index = None;
        match action {
            HeaderSessionMenuAction::TogglePin => {
                let is_pinned = sess.pinned_at_ms.is_some();
                self.state.close_header_popover();
                self.mutate_session_pin(
                    sess.id.clone(),
                    !is_pinned,
                    sess.pinned_at_ms,
                    false,
                    window,
                    cx,
                );
            }
            HeaderSessionMenuAction::ToggleAutoApprove => {
                if self.auto_approve_pending {
                    return;
                }
                let session_direct = self
                    .state
                    .auto_approve
                    .sessions
                    .iter()
                    .any(|(k, &v)| v && k.trim() == sess.id.trim());
                self.state.close_header_popover();
                self.toggle_auto_approve(
                    AutoApproveScope::Session,
                    Some(sess.id.clone()),
                    !session_direct,
                    cx,
                );
            }
            HeaderSessionMenuAction::ToggleThinking => {
                self.state.close_header_popover();
                self.handle_toggle_all_thinking(cx);
            }
            HeaderSessionMenuAction::OpenGroupPicker => {
                self.state.active_header_popover = ActiveHeaderPopover::Group;
                cx.notify();
            }
            HeaderSessionMenuAction::CreateSubSession => {
                self.state.close_header_popover();
                self.handle_begin_sub_session_draft(sess.id.clone(), window, cx);
            }
            HeaderSessionMenuAction::OpenParent(target_pid) => {
                self.state.close_header_popover();
                self.update_selection_and_notify(cx, move |state| {
                    state.select_session_from_spotlight(&target_pid);
                });
            }
            HeaderSessionMenuAction::DetachFromParent => {
                self.state.close_header_popover();
                self.mutate_session_parent(sess.id.clone(), None, false, window, cx);
            }
            HeaderSessionMenuAction::AttachParent => {
                self.state.close_header_popover();
                self.open_attach_parent_modal(sess.id.clone(), window, cx);
            }
            HeaderSessionMenuAction::ToggleVoice => {
                self.state.close_header_popover();
                self.handle_toggle_voice_enabled(cx);
            }
            HeaderSessionMenuAction::OpenVoiceSettings => {
                self.state.close_header_popover();
                self.open_voice_settings_modal(window, cx);
            }
            HeaderSessionMenuAction::OpenDefaultEditor(ws_path) => {
                self.state.close_header_popover();
                self.handle_open_project_in_editor(ws_path, None, cx);
            }
            HeaderSessionMenuAction::OpenInFinder(ws_path) => {
                self.state.close_header_popover();
                self.handle_open_folder(ws_path, cx);
            }
            HeaderSessionMenuAction::MoveProject => {
                self.state.close_header_popover();
                self.open_move_project_modal(sess.id.clone(), window, cx);
            }
            HeaderSessionMenuAction::DeleteSession => {
                self.state.close_header_popover();
                self.open_delete_session_modal(sess.id.clone(), window, cx);
            }
        }
    }

    /// Ordered interactive actions rendered inside the Composer Thread popover.
    pub(crate) fn composer_thread_menu_actions(&self, sess: &Session) -> Vec<ComposerThreadAction> {
        let is_child = !sess.parent_session_id.trim().is_empty();
        let parent_id = sess.parent_session_id.trim().to_string();
        let root_id = if is_child {
            agent_desk_core::metadata::resolve_root_session_id(
                &self.state.snapshot.sessions,
                &sess.id,
            )
            .unwrap_or_else(|| parent_id.clone())
        } else {
            sess.id.clone()
        };
        let mut thread_sessions: Vec<&Session> = self
            .state
            .snapshot
            .sessions
            .iter()
            .filter(|candidate| candidate.parent_session_id.trim() == root_id)
            .collect();
        thread_sessions.sort_by_key(|b| std::cmp::Reverse(b.updated_at_ms));

        let can_create_sub = sess.agent_type == AgentType::Antigravity
            && (!sess.workspace_path.trim().is_empty()
                || self
                    .state
                    .snapshot
                    .sessions
                    .iter()
                    .find(|candidate| candidate.id == root_id)
                    .is_some_and(|root| !root.workspace_path.trim().is_empty()));
        let can_attach = !is_child && self.state.can_attach_parent(&sess.id);

        let mut actions = Vec::new();
        if is_child {
            actions.push(ComposerThreadAction::OpenParent(parent_id));
        }
        for sub in thread_sessions {
            actions.push(ComposerThreadAction::SelectSession(sub.id.clone()));
        }
        if can_create_sub {
            actions.push(ComposerThreadAction::CreateSubSession);
        }
        if is_child {
            actions.push(ComposerThreadAction::DetachFromParent);
        } else if can_attach {
            actions.push(ComposerThreadAction::AttachParent);
        }
        actions
    }

    pub(crate) fn execute_composer_thread_action(
        &mut self,
        sess: &Session,
        action: ComposerThreadAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composer_thread_menu_open = false;
        self.menu_nav_index = None;
        match action {
            ComposerThreadAction::OpenParent(pid) => {
                self.update_selection_and_notify(cx, move |state| {
                    state.select_session_from_spotlight(&pid);
                });
            }
            ComposerThreadAction::SelectSession(sid) => {
                self.update_selection_and_notify(cx, move |state| {
                    state.select_session_from_spotlight(&sid);
                });
            }
            ComposerThreadAction::CreateSubSession => {
                let target_sid = if !sess.parent_session_id.trim().is_empty() {
                    agent_desk_core::metadata::resolve_root_session_id(
                        &self.state.snapshot.sessions,
                        &sess.id,
                    )
                    .unwrap_or_else(|| sess.parent_session_id.trim().to_string())
                } else {
                    sess.id.clone()
                };
                self.handle_begin_sub_session_draft(target_sid, window, cx);
            }
            ComposerThreadAction::DetachFromParent => {
                self.mutate_session_parent(sess.id.clone(), None, false, window, cx);
            }
            ComposerThreadAction::AttachParent => {
                self.open_attach_parent_modal(sess.id.clone(), window, cx);
            }
        }
    }

    /// Ordered interactive actions rendered inside the Workflow Attach picker modal.
    pub(crate) fn workflow_attach_popover_actions(&self) -> Vec<WorkflowAttachPopoverAction> {
        let mut actions = vec![WorkflowAttachPopoverAction::Custom];
        let attachable = collect_workflow_attachable_sessions(
            &self.state,
            active_attach_workspace_filter(&self.state),
            composer_attach_exclude_session_id(&self.state),
        );
        if let Some(target_opt) = attachable
            .into_iter()
            .find(|opt| opt.disabled_reason.is_none())
        {
            actions.push(WorkflowAttachPopoverAction::Handoff(target_opt.id));
        }
        let (project_name, workspace_path) = active_attach_project_context(&self.state);
        let project_templates = filter_workflow_templates_for_project(
            &self.state.workflows.templates,
            project_name,
            workspace_path,
        );
        if project_templates.is_empty() {
            for preset in workflow_starter_presets() {
                actions.push(WorkflowAttachPopoverAction::Preset(preset.key.to_string()));
            }
        } else {
            let visible = filter_workflow_templates_by_query(
                &project_templates,
                &self.state.workflows.attach_popover_search_query,
            );
            for tpl in visible {
                actions.push(WorkflowAttachPopoverAction::Template(tpl.id));
            }
        }
        actions
    }

    pub(crate) fn execute_workflow_attach_popover_action(
        &mut self,
        action: WorkflowAttachPopoverAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu_nav_index = None;
        match action {
            WorkflowAttachPopoverAction::Custom => {
                self.clear_wf_attach_search_input(cx);
                self.open_workflow_attach_modal_with_draft(
                    Some(WorkflowAttachDraft::from_custom()),
                    window,
                    cx,
                );
            }
            WorkflowAttachPopoverAction::Handoff(target_id) => {
                let found = self
                    .state
                    .snapshot
                    .sessions
                    .iter()
                    .find(|sess| sess.id == target_id)
                    .or_else(|| self.state.synthetic_sessions.get(&target_id))
                    .cloned();
                if let Some(sess) = found {
                    self.clear_wf_attach_search_input(cx);
                    self.open_workflow_attach_modal_with_draft(
                        Some(WorkflowAttachDraft::from_existing_session(&sess)),
                        window,
                        cx,
                    );
                }
            }
            WorkflowAttachPopoverAction::Preset(preset_key) => {
                if let Some(preset) = workflow_starter_presets()
                    .into_iter()
                    .find(|p| p.key == preset_key)
                {
                    self.state
                        .workflows
                        .set_attach(Some(WorkflowAttachDraft::from_starter_preset(&preset)));
                    self.clear_wf_attach_search_input(cx);
                    self.sync_composer_state(cx);
                    let focus_handle = self.composer.read(cx).focus_handle().clone();
                    window.focus(&focus_handle);
                    cx.notify();
                }
            }
            WorkflowAttachPopoverAction::Template(tpl_id) => {
                if let Some(tpl) = self
                    .state
                    .workflows
                    .templates
                    .iter()
                    .find(|t| t.id == tpl_id)
                    .cloned()
                {
                    self.state
                        .workflows
                        .set_attach(Some(WorkflowAttachDraft::from_template(&tpl)));
                    self.clear_wf_attach_search_input(cx);
                    self.sync_composer_state(cx);
                    let focus_handle = self.composer.read(cx).focus_handle().clone();
                    window.focus(&focus_handle);
                    cx.notify();
                }
            }
        }
    }

    /// Handles keyboard navigation (`↑/↓`, `Home`/`End`, `Enter`/`Space`, `←`/`Backspace`,
    /// `Tab`/`Shift+Tab`) when any dropdown, popover, or context menu is open.
    ///
    /// Returns `true` if the keystroke was consumed.
    pub(crate) fn handle_open_menu_key_down(
        &mut self,
        ks: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.state.active_modal != ActiveModal::None
            || self.state.image_lightbox.is_some()
            || self.is_any_text_input_focused(window, cx)
        {
            return false;
        }

        // Quick single-key shortcuts active while the Sidebar Project `…` menu is open.
        if let Some(popover) = self.sidebar_popover.as_ref()
            && let SidebarPopoverTarget::Project { project_name } = &popover.target
            && !ks.modifiers.platform
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && !ks.modifiers.shift
            && let Some(action) = crate::sidebar_view::project_menu_action_for_key(&ks.key)
        {
            let target_project = project_name.clone();
            let items = self.sidebar_project_menu_items(&target_project);
            let available = items.iter().any(|item| {
                matches!(item, ProjectMenuItem::Action { action: item_action, .. } if *item_action == action)
            });
            if available {
                self.menu_nav_index = None;
                self.sidebar_project_menu_action(target_project, action, window, cx);
                return true;
            }
        }

        let Some(nav_key) = classify_menu_nav_key(ks, true) else {
            return false;
        };

        // 1. Agent / Model picker (when search input isn't focused, e.g. locked/empty model list)
        if self.state.agent_picker_open || self.state.model_picker_open {
            match nav_key {
                MenuNavKey::TabNext => {
                    self.handle_cycle_agent_picker_tab(false, window, cx);
                    return true;
                }
                MenuNavKey::TabPrev => {
                    self.handle_cycle_agent_picker_tab(true, window, cx);
                    return true;
                }
                MenuNavKey::MovePrev => {
                    self.handle_model_picker_navigate(-1, cx);
                    return true;
                }
                MenuNavKey::MoveNext => {
                    self.handle_model_picker_navigate(1, cx);
                    return true;
                }
                MenuNavKey::MoveFirst | MenuNavKey::MoveLast => {
                    let options = self.current_model_picker_options();
                    let mask = vec![true; options.len()];
                    self.model_picker_nav_index =
                        apply_menu_nav_key(self.model_picker_nav_index, &mask, nav_key);
                    if let Some(ix) = self.model_picker_nav_index {
                        let offset = usize::from(self.state.models_refresh_error.is_some());
                        self.model_picker_scroll
                            .scroll_to_item(ix.saturating_add(offset));
                    }
                    cx.notify();
                    return true;
                }
                MenuNavKey::Confirm => {
                    self.handle_submit_model_search(window, cx);
                    return true;
                }
                MenuNavKey::Back => return false,
            }
        }

        // 3. Composer `+` menu
        if self.composer_plus_menu_open {
            let entries = composer_plus_menu_entries(is_workflow_attach_disabled(&self.state));
            let mask: Vec<bool> = entries.iter().map(|(_, enabled)| *enabled).collect();
            match nav_key {
                MenuNavKey::MovePrev
                | MenuNavKey::MoveNext
                | MenuNavKey::MoveFirst
                | MenuNavKey::MoveLast => {
                    self.menu_nav_index = apply_menu_nav_key(self.menu_nav_index, &mask, nav_key);
                    cx.notify();
                    return true;
                }
                MenuNavKey::Confirm => {
                    if let Some(idx) = self.menu_nav_index
                        && let Some((action, true)) = entries.get(idx)
                    {
                        self.composer_plus_menu_open = false;
                        self.menu_nav_index = None;
                        match action {
                            ComposerPlusAction::AttachFile => {
                                self.handle_pick_attachment_files(window, cx);
                            }
                            ComposerPlusAction::ReferenceFile => {
                                self.handle_insert_at_mention_trigger(window, cx);
                            }
                            ComposerPlusAction::InsertSkill => {
                                self.handle_toggle_skill_picker(window, cx);
                            }
                            ComposerPlusAction::AttachWorkflow => {
                                self.handle_toggle_workflow_attach_popover(window, cx);
                            }
                        }
                    }
                    return true;
                }
                MenuNavKey::Back | MenuNavKey::TabNext | MenuNavKey::TabPrev => return false,
            }
        }

        // 4. Composer Draft Project menu
        if self.composer_draft_project_menu_open {
            let projects = self.state.selectable_draft_projects();
            let mask = vec![true; projects.len()];
            match nav_key {
                MenuNavKey::MovePrev
                | MenuNavKey::MoveNext
                | MenuNavKey::MoveFirst
                | MenuNavKey::MoveLast => {
                    self.menu_nav_index = apply_menu_nav_key(self.menu_nav_index, &mask, nav_key);
                    if let Some(idx) = self.menu_nav_index {
                        self.draft_project_scroll.scroll_to_item(idx);
                    }
                    cx.notify();
                    return true;
                }
                MenuNavKey::Confirm => {
                    if let Some(idx) = self.menu_nav_index
                        && let Some((name, ws_path)) = projects.get(idx)
                    {
                        self.composer_draft_project_menu_open = false;
                        self.menu_nav_index = None;
                        if self.state.set_draft_project(name.clone(), ws_path.clone()) {
                            self.sync_composer_state(cx);
                            self.request_skills_discovery(cx);
                        }
                        let handle = self.composer.read(cx).focus_handle().clone();
                        window.focus(&handle);
                        cx.notify();
                    }
                    return true;
                }
                MenuNavKey::Back | MenuNavKey::TabNext | MenuNavKey::TabPrev => return false,
            }
        }

        // 5. Composer Thread menu
        if self.composer_thread_menu_open
            && let Some(sess) = self.state.active_session().cloned()
        {
            let actions = self.composer_thread_menu_actions(&sess);
            let mask = vec![true; actions.len()];
            match nav_key {
                MenuNavKey::MovePrev
                | MenuNavKey::MoveNext
                | MenuNavKey::MoveFirst
                | MenuNavKey::MoveLast => {
                    self.menu_nav_index = apply_menu_nav_key(self.menu_nav_index, &mask, nav_key);
                    cx.notify();
                    return true;
                }
                MenuNavKey::Confirm => {
                    if let Some(idx) = self.menu_nav_index
                        && let Some(action) = actions.get(idx)
                    {
                        self.execute_composer_thread_action(&sess, action.clone(), window, cx);
                    }
                    return true;
                }
                MenuNavKey::Back | MenuNavKey::TabNext | MenuNavKey::TabPrev => return false,
            }
        }

        // 6. Composer Skill picker
        if self.state.skill_picker_open {
            let skills: Vec<String> = self
                .state
                .active_skills()
                .into_iter()
                .map(|s| s.name.clone())
                .collect();
            let mask = vec![true; skills.len()];
            match nav_key {
                MenuNavKey::MovePrev
                | MenuNavKey::MoveNext
                | MenuNavKey::MoveFirst
                | MenuNavKey::MoveLast => {
                    self.menu_nav_index = apply_menu_nav_key(self.menu_nav_index, &mask, nav_key);
                    if let Some(idx) = self.menu_nav_index {
                        self.skill_picker_scroll.scroll_to_item(idx);
                    }
                    cx.notify();
                    return true;
                }
                MenuNavKey::Confirm => {
                    if let Some(idx) = self.menu_nav_index
                        && let Some(skill_name) = skills.get(idx)
                    {
                        self.menu_nav_index = None;
                        self.handle_select_skill(skill_name.clone(), window, cx);
                    }
                    return true;
                }
                MenuNavKey::Back | MenuNavKey::TabNext | MenuNavKey::TabPrev => return false,
            }
        }

        // 7. Composer Workflow Attach popover
        if self.state.workflows.attach_popover_open && !is_workflow_attach_disabled(&self.state) {
            let actions = self.workflow_attach_popover_actions();
            let mask = vec![true; actions.len()];
            match nav_key {
                MenuNavKey::MovePrev
                | MenuNavKey::MoveNext
                | MenuNavKey::MoveFirst
                | MenuNavKey::MoveLast => {
                    self.menu_nav_index = apply_menu_nav_key(self.menu_nav_index, &mask, nav_key);
                    cx.notify();
                    return true;
                }
                MenuNavKey::Confirm => {
                    if let Some(idx) = self.menu_nav_index
                        && let Some(action) = actions.get(idx)
                    {
                        self.execute_workflow_attach_popover_action(action.clone(), window, cx);
                    }
                    return true;
                }
                MenuNavKey::Back | MenuNavKey::TabNext | MenuNavKey::TabPrev => return false,
            }
        }

        // 8. Inbox View Switcher dropdown
        if self.inbox_view_switcher_open {
            let model = build_inbox_view_switcher_model(&self.state, now_epoch_ms());
            let targets = flatten_inbox_switcher_targets(&model);
            let mask = vec![true; targets.len()];
            match nav_key {
                MenuNavKey::MovePrev
                | MenuNavKey::MoveNext
                | MenuNavKey::MoveFirst
                | MenuNavKey::MoveLast => {
                    self.menu_nav_index = apply_menu_nav_key(self.menu_nav_index, &mask, nav_key);
                    if let Some(idx) = self.menu_nav_index {
                        self.inbox_view_switcher_scroll
                            .scroll_to_item(inbox_switcher_scroll_child_index(idx));
                    }
                    cx.notify();
                    return true;
                }
                MenuNavKey::Confirm => {
                    if let Some(idx) = self.menu_nav_index
                        && let Some(target) = targets.get(idx)
                    {
                        self.activate_inbox_switcher_target(target.clone(), cx);
                    }
                    return true;
                }
                MenuNavKey::Back | MenuNavKey::TabNext | MenuNavKey::TabPrev => return false,
            }
        }

        // 9. Session Context Menu
        if let Some(menu_state) = self.session_context_menu.clone() {
            let items = build_session_context_menu_items(&self.state, &menu_state.session_id);
            let mask: Vec<bool> = items
                .iter()
                .map(|item| {
                    matches!(
                        item,
                        SessionMenuItem::Action {
                            locked_reason: None,
                            ..
                        }
                    )
                })
                .collect();
            match nav_key {
                MenuNavKey::MovePrev
                | MenuNavKey::MoveNext
                | MenuNavKey::MoveFirst
                | MenuNavKey::MoveLast => {
                    self.menu_nav_index = apply_menu_nav_key(self.menu_nav_index, &mask, nav_key);
                    cx.notify();
                    return true;
                }
                MenuNavKey::Confirm => {
                    if let Some(idx) = self.menu_nav_index
                        && let Some(SessionMenuItem::Action {
                            action,
                            locked_reason: None,
                            ..
                        }) = items.get(idx)
                    {
                        self.menu_nav_index = None;
                        self.handle_session_menu_action(menu_state.session_id, *action, window, cx);
                    }
                    return true;
                }
                MenuNavKey::Back | MenuNavKey::TabNext | MenuNavKey::TabPrev => return false,
            }
        }

        // 10. Sidebar Project / Group popover
        if let Some(popover) = self.sidebar_popover.clone() {
            match popover.target {
                SidebarPopoverTarget::Project { project_name } => {
                    let items = self.sidebar_project_menu_items(&project_name);
                    let mask: Vec<bool> = items
                        .iter()
                        .map(|item| matches!(item, ProjectMenuItem::Action { .. }))
                        .collect();
                    match nav_key {
                        MenuNavKey::MovePrev
                        | MenuNavKey::MoveNext
                        | MenuNavKey::MoveFirst
                        | MenuNavKey::MoveLast => {
                            self.menu_nav_index =
                                apply_menu_nav_key(self.menu_nav_index, &mask, nav_key);
                            cx.notify();
                            return true;
                        }
                        MenuNavKey::Confirm => {
                            if let Some(idx) = self.menu_nav_index
                                && let Some(ProjectMenuItem::Action { action, .. }) = items.get(idx)
                            {
                                self.menu_nav_index = None;
                                self.sidebar_project_menu_action(project_name, *action, window, cx);
                            }
                            return true;
                        }
                        MenuNavKey::Back | MenuNavKey::TabNext | MenuNavKey::TabPrev => {
                            return false;
                        }
                    }
                }
                SidebarPopoverTarget::Group {
                    project_name,
                    project_id,
                    group_id,
                } => {
                    let has_workspace = self
                        .state
                        .resolve_project_workspace_for_name(&project_name)
                        .is_some();
                    let items = group_menu_model(has_workspace);
                    let mask: Vec<bool> = items
                        .iter()
                        .map(|item| matches!(item, GroupMenuItem::Action { .. }))
                        .collect();
                    match nav_key {
                        MenuNavKey::MovePrev
                        | MenuNavKey::MoveNext
                        | MenuNavKey::MoveFirst
                        | MenuNavKey::MoveLast => {
                            self.menu_nav_index =
                                apply_menu_nav_key(self.menu_nav_index, &mask, nav_key);
                            cx.notify();
                            return true;
                        }
                        MenuNavKey::Confirm => {
                            if let Some(idx) = self.menu_nav_index
                                && let Some(GroupMenuItem::Action { action, .. }) = items.get(idx)
                            {
                                self.menu_nav_index = None;
                                self.sidebar_group_menu_action(
                                    project_name,
                                    project_id,
                                    group_id,
                                    *action,
                                    window,
                                    cx,
                                );
                            }
                            return true;
                        }
                        MenuNavKey::Back | MenuNavKey::TabNext | MenuNavKey::TabPrev => {
                            return false;
                        }
                    }
                }
            }
        }

        // 11. Chat Header popovers
        if self.state.active_header_popover != ActiveHeaderPopover::None
            && let Some(sess) = self.state.active_session().cloned()
        {
            return self.handle_header_popover_key_down(&sess, nav_key, window, cx);
        }

        false
    }

    fn handle_header_popover_key_down(
        &mut self,
        sess: &Session,
        nav_key: MenuNavKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match self.state.active_header_popover {
            ActiveHeaderPopover::None => false,
            ActiveHeaderPopover::SessionMenu => {
                let actions = self.header_session_menu_actions(sess);
                let mask: Vec<bool> = actions.iter().map(|(_, enabled)| *enabled).collect();
                match nav_key {
                    MenuNavKey::MovePrev
                    | MenuNavKey::MoveNext
                    | MenuNavKey::MoveFirst
                    | MenuNavKey::MoveLast => {
                        self.menu_nav_index =
                            apply_menu_nav_key(self.menu_nav_index, &mask, nav_key);
                        cx.notify();
                        true
                    }
                    MenuNavKey::Confirm => {
                        if let Some(idx) = self.menu_nav_index
                            && let Some((action, true)) = actions.get(idx)
                        {
                            self.execute_header_session_menu_action(
                                sess,
                                action.clone(),
                                window,
                                cx,
                            );
                        }
                        true
                    }
                    MenuNavKey::Back | MenuNavKey::TabNext | MenuNavKey::TabPrev => false,
                }
            }
            ActiveHeaderPopover::EditorPicker => {
                let editors = self.state.editors.editors.clone();
                let mask = vec![true; editors.len()];
                match nav_key {
                    MenuNavKey::MovePrev
                    | MenuNavKey::MoveNext
                    | MenuNavKey::MoveFirst
                    | MenuNavKey::MoveLast => {
                        self.menu_nav_index =
                            apply_menu_nav_key(self.menu_nav_index, &mask, nav_key);
                        cx.notify();
                        true
                    }
                    MenuNavKey::Confirm => {
                        if let Some(idx) = self.menu_nav_index
                            && let Some(ed) = editors.get(idx)
                        {
                            self.menu_nav_index = None;
                            self.state.close_header_popover();
                            self.handle_open_project_in_editor(
                                sess.workspace_path.clone(),
                                Some(ed.id.clone()),
                                cx,
                            );
                        }
                        true
                    }
                    MenuNavKey::Back => {
                        self.state.active_header_popover = ActiveHeaderPopover::SessionMenu;
                        self.menu_nav_index = None;
                        cx.notify();
                        true
                    }
                    MenuNavKey::TabNext | MenuNavKey::TabPrev => false,
                }
            }
            ActiveHeaderPopover::Lifecycle => {
                let options: Vec<Option<SessionLifecycleState>> = if sess.lifecycle_state.is_some()
                {
                    vec![
                        Some(SessionLifecycleState::Active),
                        Some(SessionLifecycleState::OnHold),
                        Some(SessionLifecycleState::Complete),
                        Some(SessionLifecycleState::Dropped),
                        None, // Clear state
                    ]
                } else {
                    vec![
                        Some(SessionLifecycleState::Active),
                        Some(SessionLifecycleState::OnHold),
                        Some(SessionLifecycleState::Complete),
                        Some(SessionLifecycleState::Dropped),
                    ]
                };
                let mask = vec![true; options.len()];
                match nav_key {
                    MenuNavKey::MovePrev
                    | MenuNavKey::MoveNext
                    | MenuNavKey::MoveFirst
                    | MenuNavKey::MoveLast => {
                        self.menu_nav_index =
                            apply_menu_nav_key(self.menu_nav_index, &mask, nav_key);
                        cx.notify();
                        true
                    }
                    MenuNavKey::Confirm => {
                        if let Some(idx) = self.menu_nav_index
                            && let Some(opt) = options.get(idx)
                        {
                            self.menu_nav_index = None;
                            let raw_val = lifecycle_api_value(*opt);
                            self.mutate_session_lifecycle(sess.id.clone(), raw_val, window, cx);
                        }
                        true
                    }
                    MenuNavKey::Back | MenuNavKey::TabNext | MenuNavKey::TabPrev => false,
                }
            }
            ActiveHeaderPopover::Group => {
                let project_groups = self.state.groups_for_session(sess);
                let resolved_project_id =
                    self.state.resolve_project_id_for_name(&sess.project_name);
                // Index 0 = "No group", 1..=groups.len() = groups, last (optional) = "Manage groups..."
                let total = 1 + project_groups.len() + usize::from(resolved_project_id.is_some());
                let mask = vec![true; total];
                match nav_key {
                    MenuNavKey::MovePrev
                    | MenuNavKey::MoveNext
                    | MenuNavKey::MoveFirst
                    | MenuNavKey::MoveLast => {
                        self.menu_nav_index =
                            apply_menu_nav_key(self.menu_nav_index, &mask, nav_key);
                        if let Some(idx) = self.menu_nav_index
                            && idx <= project_groups.len()
                        {
                            self.group_popover_scroll.scroll_to_item(idx);
                        }
                        cx.notify();
                        true
                    }
                    MenuNavKey::Confirm => {
                        let Some(idx) = self.menu_nav_index else {
                            return true;
                        };
                        let current_gid = sess.group_id.trim();
                        if idx == 0 {
                            self.menu_nav_index = None;
                            if current_gid.is_empty() {
                                self.state.close_header_popover();
                                cx.notify();
                            } else {
                                self.mutate_session_group(sess.id.clone(), None, window, cx);
                            }
                        } else if let Some(grp) = project_groups.get(idx - 1) {
                            self.menu_nav_index = None;
                            if current_gid == grp.id.as_str() {
                                self.state.close_header_popover();
                                cx.notify();
                            } else {
                                self.mutate_session_group(
                                    sess.id.clone(),
                                    Some(grp.id.clone()),
                                    window,
                                    cx,
                                );
                            }
                        } else if let Some(pid) = resolved_project_id {
                            self.menu_nav_index = None;
                            self.open_group_manager_modal(pid, window, cx);
                        }
                        true
                    }
                    MenuNavKey::Back => {
                        self.state.active_header_popover = ActiveHeaderPopover::SessionMenu;
                        self.menu_nav_index = None;
                        cx.notify();
                        true
                    }
                    MenuNavKey::TabNext | MenuNavKey::TabPrev => false,
                }
            }
            ActiveHeaderPopover::Labels => {
                let label_ids: Vec<String> = self
                    .state
                    .snapshot
                    .labels
                    .iter()
                    .map(|l| l.id.clone())
                    .collect();
                // 0..label_ids.len() = toggle label, last = "Manage labels..."
                let total = label_ids.len() + 1;
                let mask = vec![true; total];
                match nav_key {
                    MenuNavKey::MovePrev
                    | MenuNavKey::MoveNext
                    | MenuNavKey::MoveFirst
                    | MenuNavKey::MoveLast => {
                        self.menu_nav_index =
                            apply_menu_nav_key(self.menu_nav_index, &mask, nav_key);
                        if let Some(idx) = self.menu_nav_index
                            && idx < label_ids.len()
                        {
                            self.labels_popover_scroll.scroll_to_item(idx);
                        }
                        cx.notify();
                        true
                    }
                    MenuNavKey::Confirm => {
                        let Some(idx) = self.menu_nav_index else {
                            return true;
                        };
                        if let Some(lid) = label_ids.get(idx) {
                            // Keep popover open and retain highlight index for multi-label toggling.
                            self.toggle_session_label(sess.id.clone(), lid.clone(), window, cx);
                        } else {
                            self.menu_nav_index = None;
                            self.open_label_manager_modal(window, cx);
                        }
                        true
                    }
                    MenuNavKey::Back | MenuNavKey::TabNext | MenuNavKey::TabPrev => false,
                }
            }
        }
    }

    /// Returns the ordered visible text inputs inside the currently active modal
    /// (or Extensions modal) for `Tab` / `Shift+Tab` focus cycling.
    pub(crate) fn active_modal_focus_ring(&self) -> Vec<Entity<ComposerView>> {
        if self.state.active_modal == ActiveModal::None
            && self.state.chat_view_mode == ChatViewMode::Extensions
        {
            return match self.state.extensions.active_modal {
                ExtensionsModalKind::None => Vec::new(),
                ExtensionsModalKind::SubagentEditor => vec![
                    self.ext_name_input.clone(),
                    self.ext_title_input.clone(),
                    self.ext_desc_input.clone(),
                    self.ext_body_input.clone(),
                    self.ext_skills_input.clone(),
                ],
                ExtensionsModalKind::SkillEditor => {
                    let mut v = Vec::new();
                    if self.state.extensions.skill_draft.editing_path.is_none() {
                        v.push(self.ext_name_input.clone());
                    }
                    v.push(self.ext_desc_input.clone());
                    v.push(self.ext_body_input.clone());
                    v.push(self.ext_skills_input.clone());
                    v
                }
                ExtensionsModalKind::SkillOverlayEditor => vec![self.ext_skills_input.clone()],
                ExtensionsModalKind::SkillDuplicate => vec![self.ext_name_input.clone()],
                ExtensionsModalKind::McpEditor => {
                    let mut v = vec![self.ext_name_input.clone(), self.ext_title_input.clone()];
                    if self.state.extensions.mcp_draft.transport == MCPTransport::Stdio {
                        v.push(self.ext_desc_input.clone());
                    }
                    v.push(self.ext_body_input.clone());
                    v.push(self.ext_kv_key_input.clone());
                    v.push(self.ext_kv_val_input.clone());
                    v
                }
                ExtensionsModalKind::McpImportJson => vec![self.ext_desc_input.clone()],
            };
        }

        match &self.state.active_modal {
            ActiveModal::WorkflowTemplateEditor { .. } => {
                let mut v = vec![
                    self.wf_tpl_name_input.clone(),
                    self.wf_tpl_desc_input.clone(),
                ];
                if !self.state.workflows.template_editor.steps.is_empty() {
                    v.push(self.wf_step_title_input.clone());
                    v.push(self.wf_step_prompt_input.clone());
                }
                v
            }
            ActiveModal::WorkflowRunLauncher { .. } => {
                let mut v = vec![
                    self.wf_run_name_input.clone(),
                    self.wf_run_session_title_input.clone(),
                    self.wf_run_input_title_input.clone(),
                    self.wf_run_input_desc_input.clone(),
                ];
                if self.state.workflows.run_launcher.mode == WorkflowRunLauncherMode::Custom
                    && !self.state.workflows.run_launcher.custom_steps.is_empty()
                {
                    v.push(self.wf_step_title_input.clone());
                    v.push(self.wf_step_prompt_input.clone());
                }
                v
            }
            ActiveModal::WorkflowAttachEditor => vec![
                self.wf_step_title_input.clone(),
                self.wf_step_prompt_input.clone(),
            ],
            ActiveModal::AutomationJobEditor => {
                let mut v = vec![self.aut_name_input.clone()];
                if let Some(ed) = self.state.automations.editor.as_ref() {
                    match ed.schedule_kind {
                        AutomationScheduleKind::Once => {
                            v.push(self.aut_once_datetime_input.clone());
                        }
                        AutomationScheduleKind::Daily | AutomationScheduleKind::Weekly => {
                            v.push(self.aut_time_of_day_input.clone());
                        }
                        AutomationScheduleKind::Monthly => {
                            v.push(self.aut_time_of_day_input.clone());
                            v.push(self.aut_days_of_month_input.clone());
                        }
                        AutomationScheduleKind::Interval => {
                            v.push(self.aut_interval_minutes_input.clone());
                        }
                    }
                    if ed.schedule_kind != AutomationScheduleKind::Once {
                        v.push(self.aut_skip_date_from_input.clone());
                        v.push(self.aut_skip_date_to_input.clone());
                    }
                    match ed.action_kind {
                        AutomationActionKind::Session => {
                            v.push(self.aut_prompt_input.clone());
                        }
                        AutomationActionKind::Workflow => {
                            v.push(self.aut_input_title_input.clone());
                            v.push(self.aut_input_desc_input.clone());
                        }
                    }
                }
                v
            }
            ActiveModal::ProjectManager => match self.state.project_manager.active_tab {
                ProjectManagerTab::CreateLocal => vec![
                    self.pm_create_name_input.clone(),
                    self.pm_create_parent_input.clone(),
                ],
                ProjectManagerTab::CloneGit => vec![
                    self.pm_clone_url_input.clone(),
                    self.pm_clone_parent_input.clone(),
                    self.pm_clone_folder_input.clone(),
                    self.pm_clone_token_input.clone(),
                ],
                ProjectManagerTab::ManageAndEditors => vec![self.pm_default_ws_input.clone()],
                ProjectManagerTab::ImportLocal => Vec::new(),
            },
            ActiveModal::GitForgeAccounts => match self.state.gitforge.accounts_tab {
                GitForgeAccountsTab::Accounts => vec![
                    self.gf_account_label_input.clone(),
                    self.gf_account_base_url_input.clone(),
                    self.gf_account_token_input.clone(),
                ],
                GitForgeAccountsTab::Repos => {
                    if self.state.gitforge.picker_account_id.is_some() {
                        vec![self.gf_remote_query_input.clone()]
                    } else {
                        Vec::new()
                    }
                }
            },
            ActiveModal::Settings => match self.state.remote_access.active_tab {
                SettingsTab::General => vec![self.pm_default_ws_input.clone()],
                SettingsTab::Git => {
                    let mut v = Vec::new();
                    if self.state.remote_access.show_add_git_account {
                        v.push(self.gf_account_label_input.clone());
                        if self.state.gitforge.new_account_provider == GitProvider::Gitlab {
                            v.push(self.gf_account_base_url_input.clone());
                        }
                        v.push(self.gf_account_token_input.clone());
                    }
                    if self.state.gitforge.picker_account_id.is_some() {
                        v.push(self.gf_remote_query_input.clone());
                    }
                    v
                }
                SettingsTab::Server => {
                    let mut v = Vec::new();
                    if self.state.remote_access.show_pin {
                        v.push(self.ra_pin_input.clone());
                    }
                    v.push(self.ra_name_input.clone());
                    v.push(self.ra_port_input.clone());
                    v.push(self.ra_roots_input.clone());
                    v
                }
                _ => Vec::new(),
            },
            ActiveModal::LabelManager => vec![self.label_name_input.clone()],
            ActiveModal::GroupManager { .. } => vec![self.group_name_input.clone()],
            _ => Vec::new(),
        }
    }

    /// Handles `Tab` / `Shift+Tab` inside modal forms to cycle focus cleanly
    /// between visible inputs (or merge methods in `GitForgeMergeConfirm`).
    pub(crate) fn handle_modal_tab_cycle(
        &mut self,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.state.active_modal == ActiveModal::GitForgeMergeConfirm {
            if let Some(dialog) = self.state.gitforge.merge_dialog.as_mut()
                && dialog.allowed_methods.len() > 1
            {
                let cur = dialog
                    .allowed_methods
                    .iter()
                    .position(|m| *m == dialog.selected_method)
                    .unwrap_or(0);
                let delta = if shift { -1 } else { 1 };
                if let Some(next) = cycle_index(dialog.allowed_methods.len(), cur, delta) {
                    dialog.selected_method = dialog.allowed_methods[next].clone();
                    cx.notify();
                }
                return true;
            }
            return false;
        }

        let ring = self.active_modal_focus_ring();
        if ring.is_empty() {
            return false;
        }
        let current = ring
            .iter()
            .position(|input| input.read(cx).focus_handle().is_focused(window));
        let Some(next_idx) = next_focus_index(ring.len(), current, shift) else {
            return false;
        };
        let handle = ring[next_idx].read(cx).focus_handle().clone();
        window.focus(&handle);
        cx.notify();
        true
    }

    /// Navigates selectable target branches inside `ActiveModal::GitForgeCherryPick`.
    pub(crate) fn handle_gitforge_cherry_pick_navigate(
        &mut self,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        if self.state.active_modal != ActiveModal::GitForgeCherryPick {
            return;
        }
        let Some(dialog) = self.state.gitforge.cherry_pick_dialog.as_ref() else {
            return;
        };
        if dialog.branches_loading {
            return;
        }
        let target_branch = dialog.pr.target_branch.clone();
        let current_branch = dialog.selected_branch.clone();
        let filtered: Vec<(String, bool)> = self
            .state
            .gitforge
            .filtered_cherry_pick_branches()
            .into_iter()
            .take(30)
            .map(|b| (b.name.clone(), b.name != target_branch))
            .collect();
        let refs: Vec<(&str, bool)> = filtered.iter().map(|(n, ok)| (n.as_str(), *ok)).collect();
        let Some(next_idx) = move_cherry_pick_branch_index(&current_branch, &refs, delta) else {
            return;
        };
        if let Some((next_name, _)) = filtered.get(next_idx)
            && let Some(dialog_mut) = self.state.gitforge.cherry_pick_dialog.as_mut()
        {
            dialog_mut.selected_branch = next_name.clone();
            self.gf_cherry_pick_scroll.scroll_to_item(next_idx);
            cx.notify();
        }
    }

    /// Handles keyboard navigation (`↑`/`↓`, `Home`/`End`, `Enter`/`Space`, `Tab`/`Shift+Tab`)
    /// when a modal dialog is open and focus is not inside a text input.
    pub(crate) fn handle_active_modal_key_down(
        &mut self,
        ks: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.state.image_lightbox.is_some() || self.is_any_text_input_focused(window, cx) {
            return false;
        }
        let has_ext_modal = self.state.active_modal == ActiveModal::None
            && self.state.chat_view_mode == ChatViewMode::Extensions
            && self.state.extensions.active_modal != ExtensionsModalKind::None;
        if self.state.active_modal == ActiveModal::None && !has_ext_modal {
            return false;
        }

        let Some(nav_key) = classify_menu_nav_key(ks, true) else {
            return false;
        };

        if matches!(nav_key, MenuNavKey::TabNext | MenuNavKey::TabPrev) {
            return self.handle_modal_tab_cycle(nav_key == MenuNavKey::TabPrev, window, cx);
        }

        match self.state.active_modal.clone() {
            ActiveModal::MoveProject { session_id } => {
                let session = self
                    .state
                    .snapshot
                    .sessions
                    .iter()
                    .chain(self.state.synthetic_sessions.values())
                    .find(|sess| sess.id == session_id);
                let current_ws_norm = session
                    .map(|s| normalize_project_path_for_compare(&s.workspace_path))
                    .unwrap_or_default();
                let current_proj_key = session
                    .map(|s| normalize_project_key(&s.project_name))
                    .unwrap_or_default();
                let blocked = self.state.has_active_workflow_for_session(&session_id)
                    || is_session_active_for_metadata(&self.state, &session_id)
                    || session_has_queued_prompts(&self.state, &session_id)
                    || self.state.metadata_pending;

                let projects = self.state.snapshot.projects.clone();
                let mask: Vec<bool> = projects
                    .iter()
                    .map(|proj| {
                        let proj_ws_norm = normalize_project_path_for_compare(&proj.path);
                        let is_current = (!current_ws_norm.is_empty()
                            && proj_ws_norm == current_ws_norm)
                            || (current_ws_norm.is_empty()
                                && !current_proj_key.is_empty()
                                && normalize_project_key(&proj.name) == current_proj_key);
                        let dir_exists =
                            !proj.path.trim().is_empty() && Path::new(proj.path.trim()).is_dir();
                        !is_current && !blocked && dir_exists
                    })
                    .collect();

                match nav_key {
                    MenuNavKey::MovePrev
                    | MenuNavKey::MoveNext
                    | MenuNavKey::MoveFirst
                    | MenuNavKey::MoveLast => {
                        self.modal_nav_index =
                            apply_menu_nav_key(self.modal_nav_index, &mask, nav_key);
                        if let Some(idx) = self.modal_nav_index {
                            self.move_project_scroll.scroll_to_item(idx);
                        }
                        cx.notify();
                        true
                    }
                    MenuNavKey::Confirm => {
                        if let Some(idx) = self.modal_nav_index
                            && mask.get(idx).copied() == Some(true)
                            && let Some(proj) = projects.get(idx)
                        {
                            self.modal_nav_index = None;
                            self.confirm_move_project(
                                session_id,
                                proj.id.clone(),
                                proj.path.clone(),
                                window,
                                cx,
                            );
                        }
                        true
                    }
                    _ => false,
                }
            }
            ActiveModal::AttachParent { session_id } => {
                let candidates: Vec<String> = self
                    .state
                    .valid_parent_candidates_for(&session_id)
                    .into_iter()
                    .map(|c| c.id.clone())
                    .collect();
                let mask = vec![!self.state.metadata_pending; candidates.len()];
                match nav_key {
                    MenuNavKey::MovePrev
                    | MenuNavKey::MoveNext
                    | MenuNavKey::MoveFirst
                    | MenuNavKey::MoveLast => {
                        self.modal_nav_index =
                            apply_menu_nav_key(self.modal_nav_index, &mask, nav_key);
                        if let Some(idx) = self.modal_nav_index {
                            self.attach_parent_scroll.scroll_to_item(idx);
                        }
                        cx.notify();
                        true
                    }
                    MenuNavKey::Confirm => {
                        if let Some(idx) = self.modal_nav_index
                            && mask.get(idx).copied() == Some(true)
                            && let Some(parent_id) = candidates.get(idx)
                        {
                            self.modal_nav_index = None;
                            self.mutate_session_parent(
                                session_id,
                                Some(parent_id.clone()),
                                true,
                                window,
                                cx,
                            );
                        }
                        true
                    }
                    _ => false,
                }
            }
            ActiveModal::DeleteSessionConfirm { session_id } => {
                if nav_key == MenuNavKey::Confirm && ks.key == "enter" {
                    let disabled = is_session_active_for_metadata(&self.state, &session_id)
                        || self.state.metadata_pending;
                    if !disabled {
                        self.confirm_delete_session(session_id, window, cx);
                    }
                    return true;
                }
                false
            }
            ActiveModal::AutomationDeleteConfirm => {
                if nav_key == MenuNavKey::Confirm && ks.key == "enter" {
                    let deleting = self.state.automations.deleting_job_id.is_some();
                    let has_job = self
                        .state
                        .automations
                        .confirm_delete_job
                        .as_ref()
                        .is_some_and(|(id, _)| !id.is_empty());
                    if !deleting && has_job {
                        self.handle_automation_confirm_delete(window, cx);
                    }
                    return true;
                }
                false
            }
            ActiveModal::GitForgeMergeConfirm => {
                if nav_key == MenuNavKey::Confirm && ks.key == "enter" {
                    self.confirm_gitforge_merge(window, cx);
                    return true;
                }
                false
            }
            ActiveModal::GitForgeCherryPick => match nav_key {
                MenuNavKey::MovePrev => {
                    self.handle_gitforge_cherry_pick_navigate(-1, cx);
                    true
                }
                MenuNavKey::MoveNext => {
                    self.handle_gitforge_cherry_pick_navigate(1, cx);
                    true
                }
                MenuNavKey::Confirm if ks.key == "enter" => {
                    self.confirm_gitforge_cherry_pick(cx);
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }
}
