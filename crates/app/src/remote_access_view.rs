use std::path::PathBuf;

use agent_desk_core::auto_approve::{AutoApproveScope, normalize_project_key};
use agent_desk_core::desktop_notifications::{
    DesktopNotificationPermission, DesktopNotificationSettingsPatch,
};
use agent_desk_core::gitforge::GitProvider;
use agent_desk_core::hooks::{
    default_antigravity_hooks_path, inspect_antigravity_hooks, install_antigravity_hooks,
    uninstall_antigravity_hooks,
};
use agent_desk_core::models::CoreError;
use agent_desk_core::network::{AccessEndpoint, access_url_priority, slugify_node_id};
use agent_desk_core::notifications::{
    NotificationKind, NotificationPreferences, NotificationPreferencesPatch,
};
use agent_desk_core::qr::QrMatrix;
use agent_desk_core::settings_store::{SettingsStore, generate_access_pin};
use agent_desk_core::tunnel::TunnelState;
use agent_desk_core::voice::settings::{
    VoiceAnnounceScope, VoiceCompletionVerbosity, VoiceInputMode, VoiceLang, VoiceSettingsPatch,
};
use agent_desk_server::{EmbeddedServerHandle, ServerRuntimeStatus};
use gpui::{
    AnyElement, App, Bounds, Context, Div, Element, ElementId, FontWeight, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, Rgba, SharedString, Stateful, Style, Window,
    div, fill, point, prelude::*, px, relative, rgb, size,
};

use crate::icons::{IconName, agent_logo, icon};
use crate::notification_center_state::NotificationCenterState;
use crate::notifications::{DesktopNavDotState, DesktopNotificationBadge};
use crate::remote_access_state::{
    AGENT_MODEL_LIST_MAX_HEIGHT_PX, SettingsNavGroup, SettingsTab,
    agent_model_list_scrollbar_thumb, agent_model_list_should_occlude_scroll,
};
use crate::shortcuts::{
    SHORTCUT_CATEGORY_ORDER, SHORTCUT_DEFINITIONS, definition_for, format_binding_mac,
    is_system_reserved_binding, resolve_effective_bindings,
};
use crate::state::ActiveModal;
use crate::theme::{self, COLOR_SCHEME_META, ColorSchemeId, ThemeMode, ThemeTokens};
use crate::ui_kit;
use crate::view::AgentDeskView;

const QR_QUIET_ZONE_MODULES: usize = 4;

/// Status pill state for the Tier-1 Notification Center & Events section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tier1NotificationBadge {
    Synced,
    LocalOnly,
    Off,
}

fn tier1_notification_badge(
    prefs: &NotificationPreferences,
    server_online: bool,
) -> Tier1NotificationBadge {
    if !prefs.enabled {
        return Tier1NotificationBadge::Off;
    }
    if server_online {
        Tier1NotificationBadge::Synced
    } else {
        Tier1NotificationBadge::LocalOnly
    }
}

#[derive(Debug, Clone, Copy)]
struct Tier1EventToggleSpec {
    kind: NotificationKind,
    row_id: &'static str,
    switch_id: &'static str,
    title: &'static str,
    description: &'static str,
}

#[derive(Debug, Clone, Copy)]
struct Tier1EventGroupSpec {
    id: &'static str,
    label: &'static str,
    icon: IconName,
    link_tab: Option<(SettingsTab, &'static str)>,
    items: &'static [Tier1EventToggleSpec],
}

const TIER1_SESSION_TOGGLES: &[Tier1EventToggleSpec] = &[
    Tier1EventToggleSpec {
        kind: NotificationKind::SessionDone,
        row_id: "s-notif-pref-session-done-row",
        switch_id: "s-notif-pref-session-done-sw",
        title: "Agent completes a task",
        description: "Notify when an agent finishes a turn without errors.",
    },
    Tier1EventToggleSpec {
        kind: NotificationKind::SessionError,
        row_id: "s-notif-pref-session-error-row",
        switch_id: "s-notif-pref-session-error-sw",
        title: "Agent encounters an error",
        description: "Notify when a running turn stops with an error.",
    },
    Tier1EventToggleSpec {
        kind: NotificationKind::SessionPermission,
        row_id: "s-notif-pref-session-permission-row",
        switch_id: "s-notif-pref-session-permission-sw",
        title: "Approval needed",
        description: "Notify when an agent asks for tool or command approval.",
    },
];

const TIER1_GIT_TOGGLES: &[Tier1EventToggleSpec] = &[Tier1EventToggleSpec {
    kind: NotificationKind::GitNewPr,
    row_id: "s-notif-pref-git-new-pr-row",
    switch_id: "s-notif-pref-git-new-pr-sw",
    title: "New pull / merge requests",
    description: "Notify when new PRs or MRs appear in watched repositories. Works together with per-repo notify_new_pr (Push) toggles in Git Integration.",
}];

const TIER1_WORKFLOW_TOGGLES: &[Tier1EventToggleSpec] = &[
    Tier1EventToggleSpec {
        kind: NotificationKind::WorkflowCheckpoint,
        row_id: "s-notif-pref-workflow-checkpoint-row",
        switch_id: "s-notif-pref-workflow-checkpoint-sw",
        title: "Workflow checkpoint",
        description: "Notify when a workflow pauses at a checkpoint waiting for review.",
    },
    Tier1EventToggleSpec {
        kind: NotificationKind::WorkflowStatus,
        row_id: "s-notif-pref-workflow-status-row",
        switch_id: "s-notif-pref-workflow-status-sw",
        title: "Workflow completed or failed",
        description: "Notify when a workflow run finishes or stops with an error.",
    },
    Tier1EventToggleSpec {
        kind: NotificationKind::AutomationStatus,
        row_id: "s-notif-pref-automation-status-row",
        switch_id: "s-notif-pref-automation-status-sw",
        title: "Scheduled automation",
        description: "Notify when a scheduled automation run completes or fails.",
    },
];

const TIER1_UPDATE_TOGGLES: &[Tier1EventToggleSpec] = &[Tier1EventToggleSpec {
    kind: NotificationKind::AppUpdate,
    row_id: "s-notif-pref-app-update-row",
    switch_id: "s-notif-pref-app-update-sw",
    title: "App updates",
    description: "Notify when a new version of Agent Desk is available to install.",
}];

const TIER1_EVENT_GROUPS: &[Tier1EventGroupSpec] = &[
    Tier1EventGroupSpec {
        id: "s-notif-group-session",
        label: "Session",
        icon: IconName::MessageSquare,
        link_tab: None,
        items: TIER1_SESSION_TOGGLES,
    },
    Tier1EventGroupSpec {
        id: "s-notif-group-git",
        label: "Git",
        icon: IconName::GitPullRequest,
        link_tab: Some((SettingsTab::Git, "Git Integration")),
        items: TIER1_GIT_TOGGLES,
    },
    Tier1EventGroupSpec {
        id: "s-notif-group-workflow",
        label: "Workflow & Automation",
        icon: IconName::Workflow,
        link_tab: None,
        items: TIER1_WORKFLOW_TOGGLES,
    },
    Tier1EventGroupSpec {
        id: "s-notif-group-updates",
        label: "App Updates",
        icon: IconName::Download,
        link_tab: None,
        items: TIER1_UPDATE_TOGGLES,
    },
];

pub(crate) trait NotificationPreferencesSink {
    fn notification_preferences(&self) -> NotificationPreferences;
    fn update_notification_preferences(
        &self,
        patch: &NotificationPreferencesPatch,
    ) -> Result<NotificationPreferences, CoreError>;
}

impl NotificationPreferencesSink for EmbeddedServerHandle {
    fn notification_preferences(&self) -> NotificationPreferences {
        EmbeddedServerHandle::notification_preferences(self)
    }

    fn update_notification_preferences(
        &self,
        patch: &NotificationPreferencesPatch,
    ) -> Result<NotificationPreferences, CoreError> {
        EmbeddedServerHandle::update_notification_preferences(self, patch)
    }
}

/// Hydrates Tier-1 [`NotificationPreferences`] into the Notification Center state,
/// preferring the live server hub when online and falling back to `state.db` offline.
pub(crate) fn hydrate_notification_preferences(
    notification_center: &mut NotificationCenterState,
    server_handle: Option<&dyn NotificationPreferencesSink>,
    settings_store: Option<&SettingsStore>,
) {
    if let Some(handle) = server_handle {
        notification_center.apply_preferences(handle.notification_preferences());
        return;
    }
    if let Some(store) = settings_store {
        match store.load_notification_preferences() {
            Ok(prefs) => notification_center.apply_preferences(prefs),
            Err(err) => notification_center
                .set_error(format!("Failed to load notification preferences: {err}")),
        }
    }
}

/// Applies `patch` to Tier-1 preferences and persists it: through the embedded server
/// (which broadcasts `NotificationPreferencesUpdated` to the Mobile PWA) when online,
/// or directly via `SettingsStore` when the server is offline / store-only.
fn apply_and_persist_notification_preferences(
    notification_center: &mut NotificationCenterState,
    patch: &NotificationPreferencesPatch,
    server_handle: Option<&dyn NotificationPreferencesSink>,
    settings_store: Option<&SettingsStore>,
) {
    if patch.is_empty() {
        return;
    }
    if let Some(handle) = server_handle {
        match handle.update_notification_preferences(patch) {
            Ok(prefs) => notification_center.apply_preferences(prefs),
            Err(err) => notification_center
                .set_error(format!("Failed to save notification preferences: {err}")),
        }
        return;
    }
    let base = settings_store
        .and_then(|store| store.load_notification_preferences().ok())
        .unwrap_or_else(|| notification_center.preferences.clone());
    let next = base.apply_patch(patch);
    if let Some(store) = settings_store
        && let Err(err) = store.save_notification_preferences(&next)
    {
        notification_center.set_error(format!("Failed to save notification preferences: {err}"));
        return;
    }
    notification_center.apply_preferences(next);
}

fn resolve_home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Returns `color` with its alpha channel replaced (keeps RGB channels).
fn token_alpha(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

struct QrCodeElement {
    matrix: QrMatrix,
    target_size_px: f32,
}

impl IntoElement for QrCodeElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for QrCodeElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = px(self.target_size_px).into();
        style.size.height = px(self.target_size_px).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        window.paint_quad(fill(bounds, rgb(0xffffff)));

        let total_modules = self
            .matrix
            .size
            .saturating_add(QR_QUIET_ZONE_MODULES.saturating_mul(2));
        if total_modules == 0 {
            return;
        }
        let width_f32: f32 = bounds.size.width.into();
        let height_f32: f32 = bounds.size.height.into();
        let module_px = (width_f32.min(height_f32) / total_modules as f32)
            .floor()
            .max(2.0);
        let grid_px = module_px * total_modules as f32;
        let origin_x: f32 = f32::from(bounds.left()) + ((width_f32 - grid_px) * 0.5).floor();
        let origin_y: f32 = f32::from(bounds.top()) + ((height_f32 - grid_px) * 0.5).floor();
        let dark_color = rgb(0x09090b);

        for row in 0..self.matrix.size {
            for col in 0..self.matrix.size {
                if self.matrix.is_dark(row, col) {
                    let x =
                        origin_x + (col.saturating_add(QR_QUIET_ZONE_MODULES) as f32) * module_px;
                    let y =
                        origin_y + (row.saturating_add(QR_QUIET_ZONE_MODULES) as f32) * module_px;
                    window.paint_quad(fill(
                        Bounds::new(point(px(x), px(y)), size(px(module_px), px(module_px))),
                        dark_color,
                    ));
                }
            }
        }
    }
}

impl AgentDeskView {
    /// Opens the unified Settings modal on the given tab.
    pub(crate) fn open_settings_modal(
        &mut self,
        tab: SettingsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_previous_focus(window, cx);
        self.state.remote_access.active_tab = tab;
        self.state.remote_access.error = None;
        self.state.remote_access.notice = None;
        self.state.remote_access.editing_workspace_dir = false;
        self.state.remote_access.show_add_git_account = false;
        self.state.shortcuts_modal.cancel_recording();
        self.state.shortcuts_modal.cancel_conflict();
        if let Some(handle) = &self.server_handle {
            let live = handle.live_settings();
            let running_port = handle.local_addr().port();
            self.tunnel_state = handle.tunnel_state();
            self.state
                .remote_access
                .populate_from_live(&live, running_port);
            self.state.default_workspace_dir = handle.default_workspace_dir();
            self.state.editors = handle.editors_snapshot();
            if let Some(gf) = handle.git_forge() {
                self.state.gitforge.apply_snapshot(gf.state_snapshot());
            }
        } else {
            self.state.remote_access.error = Some(
                "Embedded server is not running — check whether the port is already in use, then reopen the app."
                    .to_string(),
            );
            if self.state.default_workspace_dir.is_empty() {
                self.state.default_workspace_dir =
                    resolve_home_dir().to_string_lossy().into_owned();
            }
        }
        let server_online = matches!(self.server_status, ServerRuntimeStatus::Running { .. });
        let server_sink: Option<&dyn NotificationPreferencesSink> = if server_online {
            self.server_handle
                .as_deref()
                .map(|h| h as &dyn NotificationPreferencesSink)
        } else {
            None
        };
        hydrate_notification_preferences(
            &mut self.state.notification_center,
            server_sink,
            self.settings_store.as_deref(),
        );
        let default_ws = self.state.default_workspace_dir.clone();
        self.state.project_manager.default_workspace_dir_draft = default_ws.clone();
        self.pm_default_ws_input.update(cx, |input, cx| {
            input.restore_text(default_ws, cx);
        });
        if self.state.voice.available_voices.is_empty() {
            self.handle_refresh_voice_list(cx);
        }
        self.sync_remote_access_inputs(cx);
        self.update_repo_error = None;
        let configured_update_repo = self.update_state.settings.repo.clone();
        self.update_repo_draft = configured_update_repo.clone();
        self.update_repo_input.update(cx, |input, cx| {
            input.restore_text(configured_update_repo, cx);
        });
        self.state.open_modal(ActiveModal::Settings);
        self.refresh_hooks_status(cx);
        window.focus(&self.focus_handle);
        cx.notify();
    }

    /// Legacy entry point: opens the Settings modal straight on the
    /// Remote Access & QR tab (chat header, spotlight, sidebar shortcuts).
    pub(crate) fn open_remote_access_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_modal(SettingsTab::RemoteAccess, window, cx);
    }

    pub(crate) fn sync_remote_access_inputs(&mut self, cx: &mut Context<Self>) {
        let pin = self.state.remote_access.pin_draft.clone();
        let name = self.state.remote_access.name_draft.clone();
        let port = self.state.remote_access.port_draft.clone();
        let roots = self.state.remote_access.roots_draft.clone();
        self.ra_pin_input.update(cx, |input, cx| {
            input.restore_text(pin, cx);
        });
        self.ra_name_input.update(cx, |input, cx| {
            input.restore_text(name, cx);
        });
        self.ra_port_input.update(cx, |input, cx| {
            input.restore_text(port, cx);
        });
        self.ra_roots_input.update(cx, |input, cx| {
            input.restore_text(roots, cx);
        });
    }

    pub(crate) fn refresh_hooks_status(&mut self, cx: &mut Context<Self>) {
        let home_dir = resolve_home_dir();
        let hooks_path = default_antigravity_hooks_path(&home_dir);
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { inspect_antigravity_hooks(&hooks_path) })
                .await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(status) => {
                        view.state.remote_access.hooks_status = Some(status);
                    }
                    Err(err) => {
                        view.state.remote_access.error =
                            Some(format!("Could not read hooks.json: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn toggle_ngrok_tunnel(&mut self, cx: &mut Context<Self>) {
        if self.state.remote_access.tunnel_busy {
            return;
        }
        let Some(handle) = self.server_handle.clone() else {
            return;
        };
        let should_stop = matches!(
            self.tunnel_state,
            TunnelState::Starting | TunnelState::Running { .. }
        );
        self.state.remote_access.tunnel_busy = true;
        self.state.remote_access.error = None;
        self.state.remote_access.notice = None;
        if !should_stop {
            self.state.remote_access.selected_kind = None;
        }
        cx.notify();

        cx.spawn(async move |this, cx| {
            let next_state = cx
                .background_executor()
                .spawn(async move {
                    if should_stop {
                        handle.stop_tunnel()
                    } else {
                        handle.start_tunnel()
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.tunnel_state = next_state;
                view.state.remote_access.tunnel_busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn toggle_auto_start_tunnel(&mut self, cx: &mut Context<Self>) {
        if self.state.remote_access.saving {
            return;
        }
        let Some(handle) = self.server_handle.clone() else {
            return;
        };
        let next_value = !self.state.remote_access.auto_start_tunnel_draft;
        self.state.remote_access.auto_start_tunnel_draft = next_value;
        self.state.remote_access.saving = true;
        self.state.remote_access.error = None;
        cx.notify();

        let home_dir = resolve_home_dir();
        let live = handle.live_settings();
        let next_settings = agent_desk_core::settings_store::RemoteServerSettings {
            port: live.configured_port,
            access_token: live.access_token,
            node_name: live.node_name,
            allowed_roots: live
                .allowed_roots
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            auto_start_tunnel: next_value,
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { handle.apply_live_settings(&next_settings, &home_dir) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.remote_access.saving = false;
                match result {
                    Ok(applied) => {
                        view.state.remote_access.auto_start_tunnel_draft =
                            applied.settings.auto_start_tunnel;
                    }
                    Err(err) => {
                        view.state.remote_access.auto_start_tunnel_draft = !next_value;
                        view.state.remote_access.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn quick_generate_and_apply_pin(&mut self, cx: &mut Context<Self>) {
        let pin = generate_access_pin();
        self.state.remote_access.pin_draft = pin.clone();
        self.state.remote_access.show_pin = true;
        self.ra_pin_input.update(cx, |input, cx| {
            input.restore_text(pin, cx);
        });
        self.save_remote_access_settings(cx);
    }

    pub(crate) fn save_remote_access_settings(&mut self, cx: &mut Context<Self>) {
        if self.state.remote_access.saving {
            return;
        }
        let Some(handle) = self.server_handle.clone() else {
            self.state.remote_access.error = Some("Embedded server is not running.".to_string());
            cx.notify();
            return;
        };
        let home_dir = resolve_home_dir();
        let parsed = match self.state.remote_access.parse_form_to_settings(&home_dir) {
            Ok(settings) => settings,
            Err(err) => {
                self.state.remote_access.error = Some(err);
                self.state.remote_access.notice = None;
                cx.notify();
                return;
            }
        };

        self.state.remote_access.saving = true;
        self.state.remote_access.error = None;
        self.state.remote_access.notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let applied = handle.apply_live_settings(&parsed, &home_dir)?;
                    let status = handle.status();
                    Ok::<_, String>((applied, status))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.remote_access.saving = false;
                match res {
                    Ok((applied, status)) => {
                        view.server_status = status;
                        view.state.remote_access.port_restart_pending =
                            applied.port_restart_required;
                        view.state.remote_access.name_draft = applied.settings.node_name.clone();
                        view.state.remote_access.notice = Some(if applied.port_restart_required {
                            format!(
                                "Saved and applied! The new port {} takes effect when you reopen the app.",
                                applied.settings.configured_port
                            )
                        } else {
                            "Server settings saved and applied.".to_string()
                        });
                    }
                    Err(err) => {
                        view.state.remote_access.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn install_or_update_hooks_from_modal(&mut self, cx: &mut Context<Self>) {
        if self.state.remote_access.hooks_busy {
            return;
        }
        let target_port = self
            .server_handle
            .as_ref()
            .map(|h| h.live_settings().configured_port);
        let home_dir = resolve_home_dir();
        let hooks_path = default_antigravity_hooks_path(&home_dir);

        self.state.remote_access.hooks_busy = true;
        self.state.remote_access.error = None;
        self.state.remote_access.notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let exe_path = std::env::current_exe()
                        .map_err(|err| format!("Could not determine the app path: {err}"))?;
                    install_antigravity_hooks(&hooks_path, &exe_path, target_port)
                        .map_err(|err| format!("Failed to install hooks: {err}"))?;
                    inspect_antigravity_hooks(&hooks_path)
                        .map_err(|err| format!("Could not re-read hooks: {err}"))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.remote_access.hooks_busy = false;
                match res {
                    Ok(status) => {
                        view.state.remote_access.hooks_status = Some(status);
                        view.state.remote_access.notice = Some(
                            "Installed / updated the \"agent-desk\" key in hooks.json.".to_string(),
                        );
                    }
                    Err(err) => {
                        view.state.remote_access.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn uninstall_hooks_from_modal(&mut self, cx: &mut Context<Self>) {
        if self.state.remote_access.hooks_busy {
            return;
        }
        let home_dir = resolve_home_dir();
        let hooks_path = default_antigravity_hooks_path(&home_dir);

        self.state.remote_access.hooks_busy = true;
        self.state.remote_access.error = None;
        self.state.remote_access.notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let removed = uninstall_antigravity_hooks(&hooks_path)
                        .map_err(|err| format!("Failed to uninstall hooks: {err}"))?;
                    let status = inspect_antigravity_hooks(&hooks_path)
                        .map_err(|err| format!("Could not re-read hooks: {err}"))?;
                    Ok::<_, String>((removed, status))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.remote_access.hooks_busy = false;
                match res {
                    Ok((removed, status)) => {
                        view.state.remote_access.hooks_status = Some(status);
                        view.state.remote_access.notice = Some(if removed {
                            "Removed the \"agent-desk\" key from hooks.json.".to_string()
                        } else {
                            "No \"agent-desk\" key found in hooks.json.".to_string()
                        });
                    }
                    Err(err) => {
                        view.state.remote_access.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Persists `state.theme`; save errors are logged to stderr, never fatal.
    fn persist_theme_selection(&self) {
        if let Err(err) = theme::save_theme(self.settings_store.as_deref(), &self.state.theme) {
            eprintln!("agent-desk: {err}");
        }
    }

    /// Sets the Dark/Light polarity of the theme and persists it.
    pub(crate) fn set_theme_mode(&mut self, mode: ThemeMode, cx: &mut Context<Self>) {
        if self.state.theme.mode == mode {
            return;
        }
        self.state.theme.mode = mode;
        self.persist_theme_selection();
        cx.notify();
    }

    /// Flips Dark ↔ Light and persists the result.
    /// Consumed by the sidebar footer theme button.
    pub(crate) fn toggle_theme_mode(&mut self, cx: &mut Context<Self>) {
        self.state.theme.toggle_mode();
        self.persist_theme_selection();
        cx.notify();
    }

    /// Selects a color scheme (one of the 8 curated palettes) and persists it.
    pub(crate) fn set_color_scheme(&mut self, scheme: ColorSchemeId, cx: &mut Context<Self>) {
        if self.state.theme.scheme == scheme {
            return;
        }
        self.state.theme.set_scheme(scheme);
        self.persist_theme_selection();
        cx.notify();
    }

    /// Unified two-column Settings modal matching Go `agent-manager`
    /// (`SettingsScreen.tsx`): topbar with host pill + close button, 224px
    /// grouped sidebar nav (`Workspace`, `Alerts & Input`, `Integrations`),
    /// and a scrollable right content pane with flat `settings-card` groups.
    pub(crate) fn render_settings_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let ra = &self.state.remote_access;
        let active_token = self
            .server_handle
            .as_ref()
            .and_then(|h| h.live_settings().access_token);
        let running_port = self
            .server_handle
            .as_ref()
            .map(|h| h.local_addr().port())
            .unwrap_or(0);
        let live_configured_port = self
            .server_handle
            .as_ref()
            .map(|h| h.live_settings().configured_port)
            .unwrap_or(7420);
        let node_name = self
            .server_handle
            .as_ref()
            .map(|h| h.live_settings().node_name)
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| "Mac".to_string());
        let node_online = matches!(self.server_status, ServerRuntimeStatus::Running { .. });

        let host_pill = div()
            .px(px(10.0))
            .py(px(4.0))
            .rounded(px(999.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(ui_kit::status_dot(
                if node_online {
                    p.status_positive
                } else {
                    p.status_negative
                },
                px(7.0),
            ))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .child(node_name),
            );

        let header = div()
            .h(px(52.0))
            .px(px(20.0))
            .rounded_t(px(11.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(p.bg_page)
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Settings"),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(match &self.server_status {
                                ServerRuntimeStatus::Running {
                                    bind_addr,
                                    auth_enabled,
                                    ..
                                } => format!(
                                    "{bind_addr} · {}",
                                    if *auth_enabled {
                                        "PIN protected"
                                    } else {
                                        "Open access"
                                    }
                                ),
                                ServerRuntimeStatus::Failed(err) => {
                                    format!("Server error: {err}")
                                }
                            }),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .child(host_pill)
                    .child(
                        ui_kit::with_tooltip(
                            ui_kit::icon_button(
                                "settings-close-btn",
                                IconName::X,
                                px(28.0),
                                px(15.0),
                                false,
                                p,
                            ),
                            "Close settings",
                            p,
                        )
                        .on_click(cx.listener(
                            |this, _event, window, cx| {
                                this.close_active_modal(window, cx);
                            },
                        )),
                    ),
            );

        // Left grouped navigation rail (224px, matching Go desktop layout)
        let mut nav = div()
            .id("settings-nav-rail")
            .w(px(224.0))
            .h_full()
            .flex_shrink_0()
            .rounded_bl(px(11.0))
            .border_r_1()
            .border_color(p.border_hairline)
            .bg(p.bg_deep)
            .px(px(12.0))
            .py(px(18.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(18.0));

        for (g_idx, group) in SettingsNavGroup::ALL.into_iter().enumerate() {
            let mut section = div().flex_shrink_0().flex().flex_col().gap(px(2.0)).child(
                div()
                    .px(px(10.0))
                    .pb(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_muted)
                    .child(group.label()),
            );

            for (t_idx, &tab) in group.tabs().iter().enumerate() {
                let is_active = ra.active_tab == tab;
                let hover_bg = p.menu_hover_bg;
                let trailing = self.render_settings_nav_meta(tab, live_configured_port, p);
                let mut item = div()
                    .id(("settings-tab", g_idx * 16 + t_idx))
                    .w_full()
                    .min_h(px(36.0))
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(if is_active {
                        p.border_hairline
                    } else {
                        token_alpha(p.border_hairline, 0.0)
                    })
                    .bg(if is_active {
                        p.bg_card
                    } else {
                        token_alpha(p.bg_card, 0.0)
                    })
                    .hover(move |s| if is_active { s } else { s.bg(hover_bg) })
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(9.0))
                    .child(icon(
                        tab.icon(),
                        if is_active {
                            p.text_primary
                        } else {
                            p.text_muted
                        },
                        px(15.0),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.0))
                            .font_weight(if is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_active {
                                p.text_primary
                            } else {
                                p.text_secondary
                            })
                            .child(tab.label()),
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state.remote_access.active_tab = tab;
                        this.state.remote_access.error = None;
                        this.state.remote_access.notice = None;
                        if tab != SettingsTab::Shortcuts {
                            this.state.shortcuts_modal.cancel_recording();
                            this.state.shortcuts_modal.cancel_conflict();
                        }
                        if tab == SettingsTab::Voice && this.state.voice.available_voices.is_empty()
                        {
                            this.handle_refresh_voice_list(cx);
                        }
                        if tab == SettingsTab::Notifications
                            && matches!(this.server_status, ServerRuntimeStatus::Running { .. })
                            && let Some(handle) = &this.server_handle
                        {
                            this.state
                                .notification_center
                                .apply_preferences(handle.notification_preferences());
                        }
                        cx.notify();
                    }));

                if let Some(meta) = trailing {
                    item = item.child(meta);
                }

                section = section.child(item);
            }

            nav = nav.child(section);
        }

        // Right scrollable pane with Go-style pane header + cards
        let active_tab = ra.active_tab;
        let pane_header = div()
            .w_full()
            .pb(px(16.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(px(20.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(active_tab.title()),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(p.text_muted)
                    .child(active_tab.description()),
            );

        let mut content = div()
            .w_full()
            .max_w(px(720.0))
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(22.0))
            .child(pane_header);

        if let Some(err) = ra.error.as_ref() {
            content = content.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(9.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .text_xs()
                    .text_color(p.status_negative_ink)
                    .child(err.clone()),
            );
        }
        if let Some(notice) = ra.notice.as_ref() {
            content = content.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(9.0))
                    .border_1()
                    .border_color(p.status_positive_border)
                    .bg(p.status_positive_surface)
                    .text_xs()
                    .text_color(p.status_positive_ink)
                    .child(notice.clone()),
            );
        }

        let mut tab_body = div()
            .id("settings-tab-body")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(20.0));

        tab_body = match active_tab {
            SettingsTab::General => self.append_general_tab(tab_body, live_configured_port, p, cx),
            SettingsTab::Agents => self.append_agents_tab(tab_body, p, cx),
            SettingsTab::Notifications => self.append_notifications_tab(tab_body, p, cx),
            SettingsTab::Voice => self.append_voice_tab(tab_body, p, cx),
            SettingsTab::Git => self.append_git_tab(tab_body, p, cx),
            SettingsTab::Shortcuts => self.append_shortcuts_tab(tab_body, p, cx),
            SettingsTab::RemoteAccess => {
                self.append_remote_access_tab(tab_body, active_token.as_deref(), p, cx)
            }
            SettingsTab::Server => {
                self.append_server_tab(tab_body, running_port, live_configured_port, p, cx)
            }
        };
        content = content.child(tab_body);

        let pane = div()
            .id("settings-scroll-body")
            .track_scroll(&self.remote_access_scroll)
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .rounded_br(px(11.0))
            .bg(p.bg_page)
            .px(px(28.0))
            .py(px(24.0))
            .flex()
            .flex_col()
            .child(content);

        div()
            .id("settings-modal")
            .w(px(1020.0))
            .max_w(relative(0.94))
            .h(px(760.0))
            .max_h(relative(0.9))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_page)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .child(nav)
                    .child(pane),
            )
    }

    fn render_settings_nav_meta(
        &self,
        tab: SettingsTab,
        live_configured_port: u16,
        p: &ThemeTokens,
    ) -> Option<AnyElement> {
        let count_pill = |count: usize| -> AnyElement {
            div()
                .min_w(px(19.0))
                .h(px(19.0))
                .px(px(6.0))
                .rounded(px(999.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_raised)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_secondary)
                .child(count.to_string())
                .into_any_element()
        };

        match tab {
            SettingsTab::General => {
                if matches!(self.server_status, ServerRuntimeStatus::Failed(_)) {
                    Some(ui_kit::status_dot(p.status_negative, px(6.0)).into_any_element())
                } else if self.state.remote_access.port_restart_pending {
                    Some(ui_kit::status_dot(p.accent_amber, px(6.0)).into_any_element())
                } else {
                    None
                }
            }
            SettingsTab::Agents => Some(count_pill(6)),
            SettingsTab::Notifications => {
                let server_online =
                    matches!(self.server_status, ServerRuntimeStatus::Running { .. });
                let dot_color = match self
                    .state
                    .desktop_notifications
                    .nav_dot(&self.state.notification_center.preferences, server_online)
                {
                    DesktopNavDotState::Positive => p.status_positive,
                    DesktopNavDotState::Warning => p.accent_amber,
                    DesktopNavDotState::Muted => p.border_strong,
                };
                Some(ui_kit::status_dot(dot_color, px(6.0)).into_any_element())
            }
            SettingsTab::Voice => Some(
                ui_kit::status_dot(
                    if self.state.voice.settings.enabled {
                        p.status_positive
                    } else {
                        p.border_strong
                    },
                    px(6.0),
                )
                .into_any_element(),
            ),
            SettingsTab::Git => {
                let gf = &self.state.gitforge;
                if gf.accounts.iter().any(|a| !a.last_error.trim().is_empty()) {
                    Some(ui_kit::status_dot(p.status_negative, px(6.0)).into_any_element())
                } else if !gf.watched_repos.is_empty() {
                    Some(count_pill(gf.watched_repos.len()))
                } else if !gf.accounts.is_empty() {
                    Some(count_pill(gf.accounts.len()))
                } else {
                    None
                }
            }
            SettingsTab::Shortcuts => {
                let count = self.state.shortcut_overrides.len();
                (count > 0).then(|| count_pill(count))
            }
            SettingsTab::RemoteAccess => match &self.tunnel_state {
                TunnelState::Running { .. } => {
                    Some(ui_kit::status_dot(p.status_positive, px(6.0)).into_any_element())
                }
                TunnelState::Starting => {
                    Some(ui_kit::status_dot(p.accent_amber, px(6.0)).into_any_element())
                }
                TunnelState::Error { .. } => {
                    Some(ui_kit::status_dot(p.status_negative, px(6.0)).into_any_element())
                }
                TunnelState::Stopped => None,
            },
            SettingsTab::Server => {
                if self
                    .state
                    .remote_access
                    .hooks_port_mismatch(live_configured_port)
                    || self.state.remote_access.port_restart_pending
                {
                    Some(ui_kit::status_dot(p.accent_amber, px(6.0)).into_any_element())
                } else {
                    None
                }
            }
        }
    }

    /// Reusable section container matching Go `.settings-section`.
    pub(crate) fn settings_section(
        &self,
        title: impl Into<SharedString>,
        meta: Option<SharedString>,
        trailing: Option<AnyElement>,
        content: AnyElement,
        p: &ThemeTokens,
    ) -> Div {
        let mut head = div()
            .w_full()
            .min_w_0()
            .px(px(2.0))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(title.into()),
            );
        if let Some(el) = trailing {
            head = head.child(el);
        } else if let Some(m) = meta {
            head = head.child(
                div()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(m),
            );
        }

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(head)
            .child(content)
    }

    /// Reusable card container matching Go `.settings-card`.
    pub(crate) fn settings_card(&self, p: &ThemeTokens) -> Div {
        div()
            .w_full()
            .min_w_0()
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .overflow_hidden()
            .flex()
            .flex_col()
    }

    /// Reusable row inside a `settings_card` with optional top divider.
    pub(crate) fn settings_row(
        &self,
        title: impl Into<SharedString>,
        desc: impl Into<SharedString>,
        control: AnyElement,
        with_divider: bool,
        p: &ThemeTokens,
    ) -> Div {
        let mut row = div()
            .w_full()
            .min_w_0()
            .px(px(18.0))
            .py(px(14.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0));
        if with_divider {
            row = row.border_t_1().border_color(p.border_hairline);
        }
        row.child(
            div()
                .flex_1()
                .min_w(px(160.0))
                .max_w_full()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child(title.into()),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(12.5))
                        .text_color(p.text_muted)
                        .child(desc.into()),
                ),
        )
        .child(
            div()
                .min_w_0()
                .max_w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .child(control),
        )
    }

    /// Switch matching Go's `Switch` (green default or amber for auto-approve).
    pub(crate) fn settings_switch(
        &self,
        id: impl Into<ElementId>,
        checked: bool,
        amber: bool,
        p: &ThemeTokens,
    ) -> Stateful<Div> {
        if !amber {
            return ui_kit::toggle_switch(id, checked, p);
        }
        let track = if checked { p.accent_amber } else { p.bg_hover };
        let knob = if checked {
            p.btn_primary_ink
        } else {
            p.text_muted
        };
        div()
            .id(id)
            .w(px(36.0))
            .h(px(20.0))
            .rounded_full()
            .flex_shrink_0()
            .bg(track)
            .p(px(2.0))
            .flex()
            .items_center()
            .when(checked, |el| el.justify_end())
            .cursor_pointer()
            .child(
                div()
                    .w(px(16.0))
                    .h(px(16.0))
                    .rounded_full()
                    .flex_shrink_0()
                    .bg(knob),
            )
    }

    /// Compact secondary/primary action button matching Go `.btn-secondary` / `.btn-primary`.
    pub(crate) fn settings_button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        icon_name: Option<IconName>,
        primary: bool,
        p: &ThemeTokens,
    ) -> Stateful<Div> {
        let idle_bg = if primary {
            p.btn_primary_bg
        } else {
            p.bg_raised
        };
        let hover_bg = if primary {
            p.btn_primary_hover
        } else {
            p.bg_hover
        };
        let fg = if primary {
            p.btn_primary_ink
        } else {
            p.text_primary
        };
        let border_color = if primary {
            p.btn_primary_bg
        } else {
            p.border_strong
        };
        let mut btn = div()
            .id(id)
            .flex_shrink_0()
            .h(px(30.0))
            .px(px(11.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(border_color)
            .bg(idle_bg)
            .hover(move |s| s.bg(hover_bg))
            .cursor_pointer()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .whitespace_nowrap()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg);
        if let Some(name) = icon_name {
            btn = btn.child(icon(name, fg, px(13.0)));
        }
        btn.child(label.into())
    }

    fn settings_segmented_option(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        active: bool,
        p: &ThemeTokens,
    ) -> Stateful<Div> {
        let active_bg = token_alpha(p.accent_primary, 0.16);
        let transparent = token_alpha(p.text_primary, 0.0);
        let hover_bg = p.bg_hover;
        div()
            .id(id)
            .cursor_pointer()
            .px(px(12.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .whitespace_nowrap()
            .text_xs()
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(if active {
                p.accent_primary
            } else {
                p.text_secondary
            })
            .bg(if active { active_bg } else { transparent })
            .hover(move |s| s.bg(if active { active_bg } else { hover_bg }))
            .child(label.into())
    }

    /// **General** tab mirroring Go `SettingsScreen` (`DevicePanel` + `Workspace & Projects`).
    fn append_general_tab(
        &self,
        mut body: Stateful<Div>,
        live_configured_port: u16,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let mode = self.state.theme.mode;
        let mode_dark = mode == ThemeMode::Dark;
        let mode_light = mode == ThemeMode::Light;

        // 1. Appearance section
        let theme_segmented = div()
            .max_w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(3.0))
            .p(px(3.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .child(
                self.settings_segmented_option("theme-mode-light", "Light", mode_light, p)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.set_theme_mode(ThemeMode::Light, cx);
                    })),
            )
            .child(
                self.settings_segmented_option("theme-mode-dark", "Dark", mode_dark, p)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.set_theme_mode(ThemeMode::Dark, cx);
                    })),
            );

        let mut grid = div().w_full().flex().flex_row().flex_wrap().gap(px(10.0));
        for (idx, meta) in COLOR_SCHEME_META.iter().enumerate() {
            let selected = self.state.theme.scheme == meta.id;
            let variant = match mode {
                ThemeMode::Dark => meta.dark,
                ThemeMode::Light => meta.light,
            };
            let mut swatches = div()
                .h(px(22.0))
                .w_full()
                .rounded(px(6.0))
                .overflow_hidden()
                .flex()
                .flex_row();
            for swatch in variant.swatches {
                swatches = swatches.child(div().flex_1().h_full().bg(rgb(swatch)));
            }
            let scheme = meta.id;
            let hover_border = p.border_strong;
            let hover_bg = p.bg_raised;
            grid = grid.child(
                div()
                    .id(("theme-scheme-card", idx))
                    .w(px(162.0))
                    .max_w_full()
                    .cursor_pointer()
                    .p(px(10.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(if selected {
                        p.accent_primary
                    } else {
                        p.border_hairline
                    })
                    .bg(if selected {
                        token_alpha(p.accent_primary, 0.10)
                    } else {
                        p.bg_raised
                    })
                    .hover(move |s| {
                        if selected {
                            s
                        } else {
                            s.border_color(hover_border).bg(hover_bg)
                        }
                    })
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(swatches)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(1.0))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_primary)
                                            .child(meta.label),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(p.text_muted)
                                            .child(variant.flavor_label),
                                    ),
                            )
                            .when(selected, |el| {
                                el.child(icon(IconName::Check, p.accent_primary, px(13.0)))
                            }),
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.set_color_scheme(scheme, cx);
                    })),
            );
        }

        let appearance_card = self
            .settings_card(p)
            .child(self.settings_row(
                "Theme",
                "Choose Light or Dark display mode.",
                theme_segmented.into_any_element(),
                false,
                p,
            ))
            .child(
                div()
                    .w_full()
                    .px(px(18.0))
                    .py(px(14.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child("Color theme"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(p.text_muted)
                                    .child("Choose a color palette. Automatically adapts to Light or Dark mode."),
                            ),
                    )
                    .child(grid),
            );
        body = body.child(self.settings_section(
            "Appearance",
            None,
            None,
            appearance_card.into_any_element(),
            p,
        ));

        // 2. Approvals section (Hooks status + Global & per-project Auto-Approve)
        let hooks_installed = self
            .state
            .remote_access
            .hooks_status
            .as_ref()
            .is_some_and(|st| st.installed);
        let hooks_mismatch = self
            .state
            .remote_access
            .hooks_port_mismatch(live_configured_port);
        let hooks_desc = if hooks_mismatch {
            "Installed for a different port — open Server & Hooks to update."
        } else if hooks_installed {
            "Active: Antigravity approval requests can be forwarded to your phone."
        } else {
            "Antigravity hooks are not installed yet. Configure them in Server & Hooks."
        };

        let auto_approve_global = self.state.auto_approve.global;
        let mut approvals_card = self
            .settings_card(p)
            .child(self.settings_row(
                "Approve commands from phone",
                hooks_desc,
                self.settings_button(
                    "settings-jump-hooks-btn",
                    if hooks_installed && !hooks_mismatch {
                        "Manage hooks"
                    } else {
                        "Configure"
                    },
                    Some(IconName::Server),
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.remote_access.active_tab = SettingsTab::Server;
                    cx.notify();
                }))
                .into_any_element(),
                false,
                p,
            ))
            .child(
                div()
                    .id("appearance-global-auto-approve-row")
                    .w_full()
                    .min_w_0()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        let next = !this.state.auto_approve.global;
                        this.toggle_auto_approve(AutoApproveScope::Global, None, next, cx);
                    }))
                    .child(self.settings_row(
                        "Auto-approve commands",
                        if auto_approve_global {
                            "On: Automatically approve commands and choose the recommended option for all sessions."
                        } else {
                            "Off: Only auto-approve in projects, sessions, or workflows where it is explicitly enabled."
                        },
                        self.settings_switch(
                            "appearance-global-auto-approve-switch",
                            auto_approve_global,
                            true,
                            p,
                        )
                        .into_any_element(),
                        true,
                        p,
                    )),
            );

        // Per-project auto-approve toggles (matches Go SettingsSheet)
        let mut project_names: Vec<String> = Vec::new();
        let mut seen_keys = std::collections::HashSet::new();
        for proj in &self.state.snapshot.projects {
            let trimmed = proj.name.trim();
            if trimmed.is_empty() {
                continue;
            }
            let key = normalize_project_key(trimmed);
            if seen_keys.insert(key) {
                project_names.push(trimmed.to_string());
            }
        }
        for sess in &self.state.snapshot.sessions {
            let trimmed = sess.project_name.trim();
            if trimmed.is_empty() {
                continue;
            }
            let key = normalize_project_key(trimmed);
            if seen_keys.insert(key) {
                project_names.push(trimmed.to_string());
            }
        }
        project_names.sort_by_key(|a| a.to_lowercase());

        if !project_names.is_empty() {
            let mut per_proj = div()
                .w_full()
                .px(px(18.0))
                .py(px(12.0))
                .border_t_1()
                .border_color(p.border_hairline)
                .bg(token_alpha(p.bg_deep, 0.35))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_muted)
                        .child("Per-project Auto-Approve"),
                );

            for (idx, name) in project_names.into_iter().enumerate() {
                let key = normalize_project_key(&name);
                let enabled = self
                    .state
                    .auto_approve
                    .projects
                    .get(&key)
                    .copied()
                    .unwrap_or(false);
                let target_name = name.clone();
                let desc = if !enabled && auto_approve_global {
                    "Inherited from Global Auto-Approve"
                } else if enabled {
                    "Auto-approve enabled for this project"
                } else {
                    "Manual approval required"
                };
                per_proj = per_proj.child(
                    div()
                        .id(("settings-proj-auto-approve", idx))
                        .w_full()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_card)
                        .cursor_pointer()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.toggle_auto_approve(
                                AutoApproveScope::Project,
                                Some(target_name.clone()),
                                !enabled,
                                cx,
                            );
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_primary)
                                        .truncate()
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(p.text_muted)
                                        .child(desc),
                                ),
                        )
                        .child(self.settings_switch(
                            ("settings-proj-auto-approve-sw", idx),
                            enabled,
                            true,
                            p,
                        )),
                );
            }
            approvals_card = approvals_card.child(per_proj);
        }

        body = body.child(self.settings_section(
            "Approvals",
            None,
            None,
            approvals_card.into_any_element(),
            p,
        ));

        // 3. Workspace & Projects section (Default dir + Default local editor)
        let editing_ws = self.state.remote_access.editing_workspace_dir;
        let ws_display = if self.state.default_workspace_dir.trim().is_empty() {
            "Not configured".to_string()
        } else {
            self.state.default_workspace_dir.clone()
        };
        let mut ws_card = self.settings_card(p).child(
            div()
                .w_full()
                .px(px(18.0))
                .py(px(14.0))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(180.0))
                        .max_w_full()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .child("Default workspace directory"),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(p.text_muted)
                                .child("Default root folder when creating new projects or cloning repositories from GitHub / GitLab."),
                        )
                        .when(!editing_ws, |el| {
                            el.child(
                                div()
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    .bg(p.bg_raised)
                                    .text_xs()
                                    .text_color(p.text_primary)
                                    .truncate()
                                    .child(ws_display),
                            )
                        }),
                )
                .when(!editing_ws, |el| {
                    el.child(
                        self.settings_button(
                            "settings-edit-ws-btn",
                            "Edit",
                            Some(IconName::Pencil),
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            let cur = this.state.default_workspace_dir.clone();
                            this.state.project_manager.default_workspace_dir_draft = cur.clone();
                            this.pm_default_ws_input.update(cx, |input, cx| {
                                input.restore_text(cur, cx);
                            });
                            this.state.remote_access.editing_workspace_dir = true;
                            cx.notify();
                        })),
                    )
                }),
        );

        if editing_ws {
            ws_card = ws_card.child(
                div()
                    .w_full()
                    .px(px(18.0))
                    .py(px(14.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .bg(token_alpha(p.bg_deep, 0.35))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(self.pm_default_ws_input.clone())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                self.settings_button(
                                    "settings-cancel-ws-btn",
                                    "Cancel",
                                    None,
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _event, _window, cx| {
                                        this.state.remote_access.editing_workspace_dir = false;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                self.settings_button(
                                    "settings-save-ws-btn",
                                    "Save",
                                    Some(IconName::Check),
                                    true,
                                    p,
                                )
                                .on_click(cx.listener(
                                    |this, _event, _window, cx| {
                                        this.handle_save_default_workspace_dir(cx);
                                        this.state.remote_access.editing_workspace_dir = false;
                                        cx.notify();
                                    },
                                )),
                            ),
                    ),
            );
        }

        // Default local editor row + selector pills + Refresh
        let editors = &self.state.editors;
        let mut editor_controls = div().flex().flex_wrap().items_center().gap(px(6.0));
        for (idx, ed) in editors.editors.iter().enumerate() {
            let is_def = editors.default_editor == ed.id;
            let ed_id = ed.id.clone();
            editor_controls = editor_controls.child(
                div()
                    .id(("settings-editor-pill", idx))
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(if is_def {
                        p.accent_primary
                    } else {
                        p.border_hairline
                    })
                    .bg(if is_def {
                        token_alpha(p.accent_primary, 0.14)
                    } else {
                        p.bg_raised
                    })
                    .text_xs()
                    .font_weight(if is_def {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if is_def {
                        p.accent_primary
                    } else {
                        p.text_secondary
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_set_default_editor(ed_id.clone(), cx);
                    }))
                    .child(ed.name.clone()),
            );
        }
        ws_card = ws_card.child(
            div()
                .w_full()
                .px(px(18.0))
                .py(px(14.0))
                .border_t_1()
                .border_color(p.border_hairline)
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(180.0))
                                .max_w_full()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(14.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_primary)
                                        .child("Default local editor"),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .text_color(p.text_muted)
                                        .child("Editor used when opening files from Git diffs or opening projects on this machine."),
                                ),
                        )
                        .child(
                            self.settings_button(
                                "settings-refresh-editors-btn",
                                "Refresh",
                                Some(IconName::RefreshCw),
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.handle_refresh_editors(cx);
                            })),
                        ),
                )
                .child(if editors.editors.is_empty() {
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("No supported desktop editors detected on this machine.")
                        .into_any_element()
                } else {
                    editor_controls.into_any_element()
                }),
        );
        body = body.child(self.settings_section(
            "Workspace & Projects",
            None,
            None,
            ws_card.into_any_element(),
            p,
        ));

        // 4. System section (Keep Awake + Host runtime summary)
        let host_meta = self
            .server_handle
            .as_ref()
            .map(|h| SharedString::from(h.live_settings().node_name));
        let keep_awake = self.keep_awake_enabled;
        let system_card = self.settings_card(p).child(
            div()
                .id("appearance-keep-awake-row")
                .w_full()
                .min_w_0()
                .cursor_pointer()
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.toggle_keep_awake(cx);
                }))
                .child(
                    self.settings_row(
                        "Prevent sleep (Keep Awake)",
                        if keep_awake {
                            "On: Keep this Mac awake using caffeinate while Agent Desk is running."
                        } else {
                            "Off: Allow this Mac to sleep normally per macOS settings."
                        },
                        self.settings_switch("appearance-keep-awake-switch", keep_awake, false, p)
                            .into_any_element(),
                        false,
                        p,
                    ),
                ),
        );
        body = body.child(self.settings_section(
            "System",
            host_meta,
            None,
            system_card.into_any_element(),
            p,
        ));

        // 5. App Updates section
        body = body.child(self.render_app_updates_section(p, cx));

        body
    }

    /// **Coding Agents** tab mirroring Go `CodingAgentsPanel` with default agent
    /// selection, enable/disable guardrails, per-agent default model overrides,
    /// binary resolution status, and per-agent model refresh.
    fn append_agents_tab(
        &self,
        mut body: Stateful<Div>,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        use agent_desk_core::coding_agents::INTEGRATED_CODING_AGENTS;

        let refreshing = self.state.models_refreshing;
        let enabled_count = INTEGRATED_CODING_AGENTS
            .iter()
            .filter(|a| self.state.is_agent_enabled(a))
            .count();
        let installed_count = INTEGRATED_CODING_AGENTS
            .iter()
            .filter(|a| {
                self.state
                    .discovery_status_for(a)
                    .is_some_and(|s| s.installed)
            })
            .count();
        let home_prefix = std::env::var("HOME").ok().filter(|h| !h.is_empty());
        let shorten_bin = |path: &str| -> String {
            if let Some(home) = home_prefix.as_deref()
                && let Some(rest) = path.strip_prefix(home)
            {
                return format!("~{rest}");
            }
            path.to_string()
        };

        let topbar = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(if self.state.models_refresh_error.is_some() {
                        p.status_negative
                    } else {
                        p.text_muted
                    })
                    .child(
                        if let Some(err) = self.state.models_refresh_error.as_ref() {
                            format!("Model discovery error: {err}")
                        } else {
                            format!(
                                "{enabled_count}/{} enabled · {installed_count} CLI installed",
                                INTEGRATED_CODING_AGENTS.len()
                            )
                        },
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        self.settings_button(
                            "settings-refresh-quotas-btn",
                            if self.state.quotas_refreshing {
                                "Refreshing quotas..."
                            } else {
                                "Refresh Quotas"
                            },
                            Some(IconName::RefreshCw),
                            false,
                            p,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.handle_refresh_coding_agent_quotas(None, cx);
                            },
                        )),
                    )
                    .child(
                        self.settings_button(
                            "settings-refresh-models-btn",
                            if refreshing {
                                "Scanning..."
                            } else {
                                "Refresh All"
                            },
                            Some(IconName::RefreshCw),
                            false,
                            p,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.handle_refresh_models(cx);
                            },
                        )),
                    ),
            );
        body = body.child(topbar);

        if let Some(err) = self.state.remote_access.agent_settings_error.as_ref() {
            body = body.child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(token_alpha(p.status_negative, 0.35))
                    .bg(token_alpha(p.status_negative, 0.1))
                    .text_xs()
                    .text_color(p.status_negative)
                    .child(err.clone()),
            );
        }

        let effective_default_agent = self.state.coding_agent_settings.effective_default_agent();
        let mut list_card = self.settings_card(p);
        for (idx, agent) in INTEGRATED_CODING_AGENTS.iter().enumerate() {
            let models = self.state.models_catalog.models_for(agent);
            let is_default = *agent == effective_default_agent;
            let is_enabled = self.state.is_agent_enabled(agent);
            let disable_guard = if is_enabled {
                self.state.can_disable_agent(agent).err()
            } else {
                None
            };
            let status = self.state.discovery_status_for(agent);
            let installed = status.is_some_and(|s| s.installed);
            let last_error = status.and_then(|s| s.last_error.clone());
            let binary_label = match status.and_then(|s| s.binary_path.as_deref()) {
                Some(path) if !path.trim().is_empty() => {
                    format!("Installed ({})", shorten_bin(path))
                }
                _ => "CLI not found".to_string(),
            };
            let model_summary = if models.is_empty() {
                "No models yet".to_string()
            } else if models.len() == 1 {
                "1 model".to_string()
            } else {
                format!("{} models", models.len())
            };
            let status_color = if !installed {
                p.border_strong
            } else if !models.is_empty() && last_error.is_none() {
                p.status_positive
            } else {
                p.accent_primary
            };
            let is_agent_refreshing = self.state.refreshing_agent.as_ref() == Some(agent);
            let saved_default_model = self
                .state
                .coding_agent_settings
                .default_model_for(agent)
                .map(str::to_string);
            let picker_open =
                self.state.remote_access.open_agent_model_picker.as_ref() == Some(agent);
            let model_button_label = match saved_default_model.as_deref() {
                None => "Auto (Agent default)".to_string(),
                Some(id) => match models.iter().find(|m| m.id == id) {
                    Some(info) if !info.name.trim().is_empty() => info.name.clone(),
                    Some(info) => info.id.clone(),
                    None => format!("{id} (saved)"),
                },
            };

            let mut block = div()
                .w_full()
                .px(px(18.0))
                .py(px(14.0))
                .flex()
                .flex_col()
                .gap(px(10.0));
            if idx > 0 {
                block = block.border_t_1().border_color(p.border_hairline);
            }

            let agent_for_default = agent.clone();
            let agent_for_refresh = agent.clone();
            let agent_for_toggle = agent.clone();
            let agent_for_picker = agent.clone();
            let agent_for_install_toggle = agent.clone();
            let toggle_blocked = disable_guard.is_some();
            let install_state = self.state.install_state_for(agent).cloned();
            let is_installing = install_state
                .as_ref()
                .is_some_and(agent_desk_core::coding_agent_install::InstallState::is_installing);
            let has_install_feedback = install_state.as_ref().is_some_and(|s| {
                s.phase != agent_desk_core::coding_agent_install::InstallPhase::Idle
            });
            let install_panel_open = self.state.remote_access.expanded_install_agent.as_ref()
                == Some(agent)
                || is_installing
                || (!installed && has_install_feedback);

            let header_row =
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.0))
                            .max_w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .w(px(34.0))
                                    .h(px(34.0))
                                    .rounded(px(8.0))
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    .bg(p.bg_raised)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .child(agent_logo(agent, p.text_primary, px(20.0))),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(14.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(if is_enabled {
                                                        p.text_primary
                                                    } else {
                                                        p.text_muted
                                                    })
                                                    .child(agent.display_name().to_string()),
                                            )
                                            .when(is_default, |el| {
                                                el.child(
                                                    div()
                                                        .px(px(7.0))
                                                        .py(px(1.0))
                                                        .rounded(px(999.0))
                                                        .border_1()
                                                        .border_color(token_alpha(
                                                            p.accent_primary,
                                                            0.35,
                                                        ))
                                                        .bg(token_alpha(p.accent_primary, 0.12))
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(p.accent_primary)
                                                        .child("Default"),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .text_xs()
                                            .text_color(p.text_muted)
                                            .child(
                                                ui_kit::status_dot(status_color, px(6.0))
                                                    .flex_shrink_0(),
                                            )
                                            .child(div().flex_1().min_w_0().truncate().child(
                                                format!("{binary_label} · {model_summary}"),
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .max_w_full()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .flex_shrink_0()
                            .when(!installed || install_panel_open, |el| {
                                el.child(
                                    self.settings_button(
                                        SharedString::from(format!(
                                            "settings-agent-install-toggle-{}",
                                            agent.as_str()
                                        )),
                                        if is_installing {
                                            "Installing..."
                                        } else if install_panel_open {
                                            "Hide Install"
                                        } else {
                                            "Install CLI"
                                        },
                                        Some(IconName::Download),
                                        !installed && !is_installing,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _event, _window, cx| {
                                            let cur = this
                                                .state
                                                .remote_access
                                                .expanded_install_agent
                                                .as_ref();
                                            this.state.remote_access.expanded_install_agent =
                                                if cur == Some(&agent_for_install_toggle) {
                                                    None
                                                } else {
                                                    Some(agent_for_install_toggle.clone())
                                                };
                                            cx.notify();
                                        },
                                    )),
                                )
                            })
                            .when(!is_default && is_enabled, |el| {
                                el.child(
                                    self.settings_button(
                                        SharedString::from(format!(
                                            "settings-agent-default-{}",
                                            agent.as_str()
                                        )),
                                        "Set Default",
                                        None,
                                        false,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _event, _window, cx| {
                                            this.handle_set_default_agent(
                                                agent_for_default.clone(),
                                                cx,
                                            );
                                        },
                                    )),
                                )
                            })
                            .child(
                                self.settings_button(
                                    SharedString::from(format!(
                                        "settings-agent-refresh-{}",
                                        agent.as_str()
                                    )),
                                    if is_agent_refreshing {
                                        "..."
                                    } else {
                                        "Refresh"
                                    },
                                    Some(IconName::RefreshCw),
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _event, _window, cx| {
                                        this.handle_refresh_models_for_agent(
                                            agent_for_refresh.clone(),
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "settings-agent-toggle-{}",
                                        agent.as_str()
                                    )))
                                    .w(px(36.0))
                                    .h(px(20.0))
                                    .rounded(px(999.0))
                                    .bg(if is_enabled {
                                        p.accent_primary
                                    } else {
                                        p.border_strong
                                    })
                                    .opacity(if toggle_blocked { 0.55 } else { 1.0 })
                                    .flex()
                                    .items_center()
                                    .px(px(2.0))
                                    .when(is_enabled, |el| el.justify_end())
                                    .when(!is_enabled, |el| el.justify_start())
                                    .when(!toggle_blocked, |el| el.cursor_pointer())
                                    .on_click(cx.listener(move |this, _event, _window, cx| {
                                        if toggle_blocked {
                                            return;
                                        }
                                        this.handle_toggle_agent_enabled(
                                            agent_for_toggle.clone(),
                                            !is_enabled,
                                            cx,
                                        );
                                    }))
                                    .child(
                                        div()
                                            .w(px(16.0))
                                            .h(px(16.0))
                                            .rounded(px(999.0))
                                            .bg(p.bg_card),
                                    ),
                            ),
                    );

            block = block.child(header_row);

            if let Some(reason) = disable_guard {
                block = block.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child(reason),
                );
            }

            if let Some(err) = last_error {
                block = block.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.status_negative)
                        .child(format!("Discovery error: {err}")),
                );
            }

            if install_panel_open || has_install_feedback {
                use agent_desk_core::coding_agent_install::{
                    InstallKind, InstallPhase, install_methods_for_agent, post_install_notes,
                };
                let methods = install_methods_for_agent(
                    agent,
                    std::env::consts::OS,
                    &self.state.available_install_tools,
                );
                let mut install_box = div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .flex()
                    .flex_col()
                    .gap(px(8.0));

                if install_panel_open && !installed {
                    install_box = install_box.child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child(format!("Install {} CLI", agent.display_name())),
                    );

                    for method in methods {
                        let cmd_text = method.command.clone().unwrap_or_default();
                        let method_row_id =
                            format!("settings-agent-install-{}-{}", agent.as_str(), method.id);
                        let mut method_el = div()
                            .w_full()
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_card)
                            .flex()
                            .flex_col()
                            .gap(px(6.0));

                        let mut top_row = div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_primary)
                                            .child(method.label.clone()),
                                    )
                                    .when(method.recommended, |el| {
                                        el.child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded(px(999.0))
                                                .bg(token_alpha(p.accent_primary, 0.12))
                                                .text_size(px(10.0))
                                                .text_color(p.accent_primary)
                                                .child("Recommended"),
                                        )
                                    }),
                            );

                        let mut actions = div().flex().flex_row().items_center().gap(px(6.0));

                        if !cmd_text.is_empty() {
                            let copy_cmd = cmd_text.clone();
                            actions = actions.child(
                                self.settings_button(
                                    SharedString::from(format!("{method_row_id}-copy")),
                                    "Copy",
                                    Some(IconName::Copy),
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |_this, _event, _window, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            copy_cmd.clone(),
                                        ));
                                    },
                                )),
                            );
                        }

                        if method.kind == InstallKind::Command {
                            let can_run = method.available && !is_installing;
                            let run_agent = agent.clone();
                            let run_method_id = method.id.clone();
                            let run_btn = self
                                .settings_button(
                                    SharedString::from(format!("{method_row_id}-run")),
                                    if is_installing {
                                        "Installing..."
                                    } else {
                                        "Install"
                                    },
                                    Some(IconName::Download),
                                    can_run,
                                    p,
                                )
                                .when(!can_run, |el| el.opacity(0.5))
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    if !can_run {
                                        return;
                                    }
                                    this.handle_install_agent_cli(
                                        run_agent.clone(),
                                        run_method_id.clone(),
                                        cx,
                                    );
                                }));
                            actions = actions.child(run_btn);
                        }

                        top_row = top_row.child(actions);
                        method_el = method_el.child(top_row);

                        if !cmd_text.is_empty() {
                            method_el = method_el.child(
                                div()
                                    .w_full()
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(5.0))
                                    .bg(p.bg_raised)
                                    .font_family("Menlo")
                                    .text_size(px(11.0))
                                    .text_color(p.text_primary)
                                    .child(cmd_text),
                            );
                        }

                        if let Some(notes) = method.notes {
                            method_el = method_el.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.text_muted)
                                    .child(notes),
                            );
                        }

                        if let Some(reason) = method.unavailable_reason {
                            method_el = method_el.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.text_muted)
                                    .child(reason),
                            );
                        }

                        install_box = install_box.child(method_el);
                    }
                }

                if let Some(st) = install_state
                    .as_ref()
                    .filter(|s| s.phase != InstallPhase::Idle)
                {
                    let phase_color = match st.phase {
                        InstallPhase::Installing => p.accent_primary,
                        InstallPhase::Success => p.status_positive,
                        InstallPhase::Error => p.status_negative,
                        InstallPhase::Idle => p.text_muted,
                    };
                    if let Some(msg) = st.message.as_ref() {
                        install_box = install_box.child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(phase_color)
                                .child(msg.clone()),
                        );
                    }
                    if !st.log.trim().is_empty() {
                        install_box = install_box.child(
                            div()
                                .id(SharedString::from(format!(
                                    "settings-agent-install-log-{}",
                                    agent.as_str()
                                )))
                                .w_full()
                                .max_h(px(160.0))
                                .overflow_y_scroll()
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(p.border_hairline)
                                .bg(p.bg_card)
                                .font_family("Menlo")
                                .text_size(px(11.0))
                                .text_color(p.text_muted)
                                .child(st.log.clone()),
                        );
                    }
                }

                if let Some(notes) = post_install_notes(agent) {
                    install_box = install_box.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child(notes),
                    );
                }

                block = block.child(install_box);
            }

            let model_row = div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("Default model"),
                );
            let model_trigger = div()
                .id(SharedString::from(format!(
                    "settings-agent-model-btn-{}",
                    agent.as_str()
                )))
                .max_w(px(280.0))
                .min_w_0()
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(if picker_open {
                    p.accent_primary
                } else {
                    p.border_strong
                })
                .bg(p.bg_raised)
                .cursor_pointer()
                .text_xs()
                .text_color(p.text_primary)
                .truncate()
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    let cur = this.state.remote_access.open_agent_model_picker.as_ref();
                    this.state.remote_access.open_agent_model_picker =
                        if cur == Some(&agent_for_picker) {
                            None
                        } else {
                            Some(agent_for_picker.clone())
                        };
                    this.agent_model_list_scroll
                        .set_offset(point(px(0.0), px(0.0)));
                    cx.notify();
                }))
                .child(model_button_label);

            let mut model_anchor = div().relative().min_w_0().child(model_trigger);

            if picker_open {
                let row_count = models.len().saturating_add(1);
                let tracked_max_offset_y =
                    f32::from(self.agent_model_list_scroll.max_offset().height);
                let tracked_viewport_h =
                    f32::from(self.agent_model_list_scroll.bounds().size.height);
                let tracked_offset_y = f32::from(self.agent_model_list_scroll.offset().y);
                let should_occlude_scroll =
                    agent_model_list_should_occlude_scroll(row_count, tracked_max_offset_y);
                let row_pr = if should_occlude_scroll {
                    px(18.0)
                } else {
                    px(10.0)
                };
                let popover_bg = ui_kit::popover_menu_bg(p);
                let mut options_inner = div().w_full().min_w_0().flex().flex_col();
                let auto_agent = agent.clone();
                let auto_selected = saved_default_model.is_none();
                options_inner = options_inner.child(
                    div()
                        .id(SharedString::from(format!(
                            "settings-agent-model-auto-{}",
                            agent.as_str()
                        )))
                        .w_full()
                        .pl(px(10.0))
                        .pr(row_pr)
                        .py(px(7.0))
                        .cursor_pointer()
                        .bg(if auto_selected {
                            token_alpha(p.accent_primary, 0.12)
                        } else {
                            popover_bg
                        })
                        .hover(|s| s.bg(p.menu_hover_bg))
                        .text_xs()
                        .text_color(if auto_selected {
                            p.accent_primary
                        } else {
                            p.text_primary
                        })
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.handle_set_agent_default_model(auto_agent.clone(), None, cx);
                        }))
                        .child("Auto (Agent default)"),
                );
                for model in models {
                    let opt_agent = agent.clone();
                    let opt_id = model.id.clone();
                    let selected = saved_default_model.as_deref() == Some(model.id.as_str());
                    let label = if !model.provider.trim().is_empty() {
                        format!("{} ({})", model.name, model.provider)
                    } else {
                        model.name.clone()
                    };
                    options_inner = options_inner.child(
                        div()
                            .id(SharedString::from(format!(
                                "settings-agent-model-opt-{}-{}",
                                agent.as_str(),
                                model.id
                            )))
                            .w_full()
                            .pl(px(10.0))
                            .pr(row_pr)
                            .py(px(7.0))
                            .border_t_1()
                            .border_color(p.border_hairline)
                            .cursor_pointer()
                            .bg(if selected {
                                token_alpha(p.accent_primary, 0.12)
                            } else {
                                popover_bg
                            })
                            .hover(|s| s.bg(p.menu_hover_bg))
                            .text_xs()
                            .text_color(if selected {
                                p.accent_primary
                            } else {
                                p.text_primary
                            })
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.handle_set_agent_default_model(
                                    opt_agent.clone(),
                                    Some(opt_id.clone()),
                                    cx,
                                );
                            }))
                            .child(label),
                    );
                }
                let options = div()
                    .id(SharedString::from(format!(
                        "settings-agent-model-list-{}",
                        agent.as_str()
                    )))
                    .w_full()
                    .max_h(px(AGENT_MODEL_LIST_MAX_HEIGHT_PX))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .track_scroll(&self.agent_model_list_scroll)
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .bg(popover_bg)
                    .child(options_inner);
                let scrollbar_thumb = agent_model_list_scrollbar_thumb(
                    (tracked_viewport_h - 8.0).max(0.0),
                    tracked_max_offset_y,
                    tracked_offset_y,
                );
                let options_container = div()
                    .id(SharedString::from(format!(
                        "settings-agent-model-popover-{}",
                        agent.as_str()
                    )))
                    .occlude()
                    .absolute()
                    .top(px(30.0))
                    .right(px(0.0))
                    .w(px(300.0))
                    .shadow_md()
                    .rounded(px(8.0))
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(options)
                    .when_some(scrollbar_thumb, |el, (thumb_top, thumb_h)| {
                        el.child(
                            div()
                                .absolute()
                                .top(px(4.0))
                                .bottom(px(4.0))
                                .right(px(4.0))
                                .w(px(4.0))
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(thumb_h))
                                        .mt(px(thumb_top))
                                        .rounded(px(999.0))
                                        .bg(token_alpha(p.text_muted, 0.45)),
                                ),
                        )
                    });
                model_anchor = model_anchor.child(gpui::deferred(options_container));
            }

            let model_row = model_row.child(model_anchor);
            block = block.child(model_row);

            if agent_desk_core::coding_agent_quota::agent_supports_quota(agent) {
                use agent_desk_core::coding_agent_quota::{
                    QuotaKind, QuotaSeverity, clamp_fraction, current_time_ms, format_bucket_label,
                    format_compact_tokens, format_quota_percent, format_reset_time_relative,
                    quota_severity,
                };
                let quota = self.state.quota_for(agent);
                let is_quota_busy = self.state.quotas_refreshing
                    || self.state.refreshing_quota_agent.as_ref() == Some(agent);
                let quota_refresh_agent = agent.clone();
                let now_ms = current_time_ms();

                let mut quota_box = div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .flex()
                    .flex_col()
                    .gap(px(8.0));

                let quota_header_btn = div()
                    .id(SharedString::from(format!(
                        "settings-agent-quota-refresh-{}",
                        agent.as_str()
                    )))
                    .px(px(7.0))
                    .py(px(3.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .when(installed && !is_quota_busy, |el| {
                        el.cursor_pointer().hover(|s| s.bg(p.menu_hover_bg))
                    })
                    .when(!installed || is_quota_busy, |el| el.opacity(0.55))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if !installed || is_quota_busy {
                            return;
                        }
                        this.handle_refresh_coding_agent_quotas(
                            Some(quota_refresh_agent.clone()),
                            cx,
                        );
                    }))
                    .child(if is_quota_busy { "..." } else { "Refresh" });

                match quota {
                    Some(q) if q.kind == QuotaKind::Quota && !q.groups.is_empty() => {
                        let mut quota_btn = Some(quota_header_btn);
                        for (g_idx, group) in q.groups.iter().enumerate() {
                            let mut group_el = div().w_full().flex().flex_col().gap(px(6.0));
                            let mut group_head = div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_primary)
                                        .child(group.name.clone()),
                                );
                            if g_idx == 0
                                && let Some(btn) = quota_btn.take()
                            {
                                group_head = group_head.child(btn);
                            }
                            group_el = group_el.child(group_head);

                            for bucket in &group.buckets {
                                let frac = clamp_fraction(bucket.remaining_fraction) as f32;
                                let pct_text = format_quota_percent(bucket.remaining_fraction);
                                let bar_color = match quota_severity(bucket.remaining_fraction) {
                                    QuotaSeverity::Good => p.status_positive,
                                    QuotaSeverity::Warning => p.accent_primary,
                                    QuotaSeverity::Critical => p.status_negative,
                                };
                                let reset_label = bucket
                                    .reset_time
                                    .as_deref()
                                    .and_then(|ts| format_reset_time_relative(ts, now_ms))
                                    .map(|rel| {
                                        if rel == "refreshed" {
                                            "Refreshed".to_string()
                                        } else {
                                            format!("Resets in {rel}")
                                        }
                                    })
                                    .or_else(|| bucket.description.clone())
                                    .unwrap_or_default();

                                let bucket_el = div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .w_full()
                                            .flex()
                                            .flex_row()
                                            .flex_wrap()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(p.text_muted)
                                                    .child(format_bucket_label(bucket)),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_row()
                                                    .items_center()
                                                    .gap(px(8.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(bar_color)
                                                            .child(pct_text),
                                                    )
                                                    .when(!reset_label.is_empty(), |el| {
                                                        el.child(
                                                            div()
                                                                .text_size(px(11.0))
                                                                .text_color(p.text_muted)
                                                                .child(reset_label),
                                                        )
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .h(px(6.0))
                                            .rounded(px(999.0))
                                            .bg(p.bg_card)
                                            .overflow_hidden()
                                            .child(
                                                div()
                                                    .h_full()
                                                    .w(relative(frac))
                                                    .rounded(px(999.0))
                                                    .bg(bar_color),
                                            ),
                                    );
                                group_el = group_el.child(bucket_el);
                            }

                            quota_box = quota_box.child(group_el);
                        }
                    }
                    Some(q) if q.kind == QuotaKind::UsageStats => {
                        let summary = if let Some(stats) = q.usage_stats.as_ref() {
                            let total_tokens = stats
                                .input_tokens
                                .saturating_add(stats.output_tokens)
                                .saturating_add(stats.reasoning_tokens);
                            let mut parts = vec![format!(
                                "{} {}",
                                stats.sessions,
                                if stats.sessions == 1 {
                                    "session"
                                } else {
                                    "sessions"
                                }
                            )];
                            if *agent != agent_desk_core::models::AgentType::Cline {
                                parts.push(format!(
                                    "{} {}",
                                    stats.prompts,
                                    if stats.prompts == 1 {
                                        "prompt"
                                    } else {
                                        "prompts"
                                    }
                                ));
                            }
                            parts.push(format!("{} tokens", format_compact_tokens(total_tokens)));
                            if stats.cost_usd > 0.0 {
                                parts.push(format!("${:.2}", stats.cost_usd));
                            }
                            let days = if stats.period_days == 0 {
                                30
                            } else {
                                stats.period_days
                            };
                            format!("{days} days: {}", parts.join(" · "))
                        } else {
                            "No usage data yet".to_string()
                        };
                        quota_box = quota_box.child(
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(11.0))
                                        .text_color(p.text_primary)
                                        .child(summary),
                                )
                                .child(quota_header_btn),
                        );
                    }
                    Some(q) => {
                        let msg = q
                            .summary
                            .as_deref()
                            .or(q.error.as_deref())
                            .unwrap_or("No quota data yet")
                            .to_string();
                        quota_box = quota_box.child(
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(11.0))
                                        .text_color(p.text_muted)
                                        .child(msg),
                                )
                                .child(quota_header_btn),
                        );
                    }
                    None => {
                        let msg = if installed {
                            "No quota data yet"
                        } else {
                            "CLI not installed locally"
                        };
                        quota_box = quota_box.child(
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(11.0))
                                        .text_color(p.text_muted)
                                        .child(msg),
                                )
                                .child(quota_header_btn),
                        );
                    }
                }

                block = block.child(quota_box);
            }

            list_card = list_card.child(block);
        }

        body = body.child(self.settings_section(
            "In use",
            None,
            None,
            list_card.into_any_element(),
            p,
        ));

        body
    }

    /// Persists a Tier-1 notification preference patch through the embedded server when
    /// it is running (broadcasting `NotificationPreferencesUpdated` to the Mobile PWA),
    /// or directly via `SettingsStore` when the server is offline.
    pub(crate) fn handle_update_notification_preferences(
        &mut self,
        patch: NotificationPreferencesPatch,
        cx: &mut Context<Self>,
    ) {
        let server_online = matches!(self.server_status, ServerRuntimeStatus::Running { .. });
        let server_sink: Option<&dyn NotificationPreferencesSink> = if server_online {
            self.server_handle
                .as_deref()
                .map(|h| h as &dyn NotificationPreferencesSink)
        } else {
            None
        };
        apply_and_persist_notification_preferences(
            &mut self.state.notification_center,
            &patch,
            server_sink,
            self.settings_store.as_deref(),
        );
        cx.notify();
    }

    /// **Notifications** tab combining Tier-1 event preferences, native macOS desktop
    /// alerts, and Mobile Web Push readiness.
    fn append_notifications_tab(
        &self,
        mut body: Stateful<Div>,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let dn = &self.state.desktop_notifications;
        let s = &dn.settings;
        let permission = dn.permission;
        let prefs = &self.state.notification_center.preferences;
        let server_online = matches!(self.server_status, ServerRuntimeStatus::Running { .. });
        let tunnel_running = matches!(self.tunnel_state, TunnelState::Running { .. });

        let status_pill = |label: &'static str, border: Rgba, bg: Rgba, dot: Rgba, ink: Rgba| {
            div()
                .flex_shrink_0()
                .h(px(22.0))
                .px(px(9.0))
                .rounded(px(999.0))
                .border_1()
                .border_color(border)
                .bg(bg)
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(ui_kit::status_dot(dot, px(6.0)))
                .child(
                    div()
                        .whitespace_nowrap()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ink)
                        .child(label),
                )
        };

        let banner =
            |border: Rgba, bg: Rgba, ink: Rgba, icon_name: IconName, text: SharedString| {
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(9.0))
                    .border_1()
                    .border_color(border)
                    .bg(bg)
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(10.0))
                    .child(icon(icon_name, ink, px(15.0)).flex_shrink_0())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(ink)
                            .child(text),
                    )
            };

        let (desktop_label, desktop_border, desktop_bg, desktop_dot, desktop_ink) = match dn.badge()
        {
            DesktopNotificationBadge::Active => (
                "Active",
                p.status_positive_border,
                p.status_positive_surface,
                p.status_positive,
                p.status_positive_ink,
            ),
            DesktopNotificationBadge::PermissionNeeded => (
                "Permission needed",
                p.accent_amber_border,
                p.accent_amber_surface,
                p.accent_amber,
                p.accent_amber_ink,
            ),
            DesktopNotificationBadge::Blocked => (
                "Blocked in macOS",
                p.status_negative_border,
                p.status_negative_surface,
                p.status_negative,
                p.status_negative_ink,
            ),
            DesktopNotificationBadge::DevMode => (
                "Dev mode",
                p.accent_amber_border,
                p.accent_amber_surface,
                p.accent_amber,
                p.accent_amber_ink,
            ),
            DesktopNotificationBadge::Off => (
                "Off",
                p.border_hairline,
                p.bg_raised,
                p.border_strong,
                p.text_secondary,
            ),
        };
        let desktop_pill = status_pill(
            desktop_label,
            desktop_border,
            desktop_bg,
            desktop_dot,
            desktop_ink,
        );

        let sub_enabled = s.enabled;
        let sub_toggle_row =
            |row_id: &'static str,
             switch_id: &'static str,
             title: &'static str,
             desc: &'static str,
             checked: bool,
             on_toggle: fn(&mut Self, &mut Context<Self>)| {
                let sw = self
                    .settings_switch(switch_id, checked, false, p)
                    .when(!sub_enabled, |el| el.cursor_default());
                div()
                    .id(row_id)
                    .w_full()
                    .min_w_0()
                    .when(!sub_enabled, |el| el.opacity(0.5))
                    .when(sub_enabled, |el| {
                        el.cursor_pointer()
                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                on_toggle(this, cx);
                            }))
                    })
                    .child(self.settings_row(title, desc, sw.into_any_element(), true, p))
            };

        let mut action_controls = div()
            .min_w_0()
            .max_w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(
                self.settings_button(
                    "s-notif-test-btn",
                    "Send test",
                    Some(IconName::Bell),
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.handle_send_test_desktop_notification(cx);
                })),
            );

        if permission == DesktopNotificationPermission::NotDetermined {
            action_controls = action_controls.child(
                self.settings_button(
                    "s-notif-allow-btn",
                    "Allow notifications",
                    Some(IconName::Bell),
                    true,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.handle_request_desktop_notification_permission(cx);
                })),
            );
        } else if permission == DesktopNotificationPermission::Denied {
            action_controls = action_controls.child(
                self.settings_button(
                    "s-notif-open-settings-btn",
                    "Open System Settings",
                    Some(IconName::ExternalLink),
                    true,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.handle_open_macos_notification_settings(cx);
                })),
            );
        }

        let mut desktop_card = self
            .settings_card(p)
            .child(
                div()
                    .id("s-notif-enabled-row")
                    .w_full()
                    .min_w_0()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        let next = !this.state.desktop_notifications.settings.enabled;
                        this.handle_update_desktop_notification_settings(
                            DesktopNotificationSettingsPatch {
                                enabled: Some(next),
                                ..DesktopNotificationSettingsPatch::default()
                            },
                            cx,
                        );
                    }))
                    .child(
                        self.settings_row(
                            "Desktop notifications",
                            if s.enabled {
                                "On: Native macOS banners appear when Agent Desk is unfocused."
                            } else {
                                "Off: Desktop banners are muted on this Mac (events still appear in Notification Center)."
                            },
                            self.settings_switch("s-notif-enabled-sw", s.enabled, false, p)
                                .into_any_element(),
                            false,
                            p,
                        ),
                    ),
            )
            .child(sub_toggle_row(
                "s-notif-sound-row",
                "s-notif-sound-sw",
                "Notification sound",
                "Play the default macOS alert sound for desktop notifications.",
                s.sound,
                |this, cx| {
                    let next = !this.state.desktop_notifications.settings.sound;
                    this.handle_update_desktop_notification_settings(
                        DesktopNotificationSettingsPatch {
                            sound: Some(next),
                            ..DesktopNotificationSettingsPatch::default()
                        },
                        cx,
                    );
                },
            ))
            .child(self.settings_row(
                "Test & permissions",
                "Send a sample macOS alert or manage Notification Center access.",
                action_controls.into_any_element(),
                true,
                p,
            ));

        let mut desktop_banners: Vec<Div> = Vec::new();
        if permission == DesktopNotificationPermission::Denied {
            desktop_banners.push(banner(
                p.status_negative_border,
                p.status_negative_surface,
                p.status_negative_ink,
                IconName::AlertTriangle,
                SharedString::from(
                    "Notifications are blocked for Agent Desk in macOS System Settings. Re-enable them under System Settings → Notifications → Agent Desk.",
                ),
            ));
        }
        if permission == DesktopNotificationPermission::DevFallback {
            desktop_banners.push(banner(
                p.accent_amber_border,
                p.accent_amber_surface,
                p.accent_amber_ink,
                IconName::AlertTriangle,
                SharedString::from(
                    "Running in dev mode (unbundled binary): alerts use osascript fallback without interactive click-to-open. Use a bundled .app for full Notification Center support.",
                ),
            ));
        }
        if let Some(err) = dn.last_error.as_ref() {
            desktop_banners.push(banner(
                p.status_negative_border,
                p.status_negative_surface,
                p.status_negative_ink,
                IconName::AlertTriangle,
                SharedString::from(err.clone()),
            ));
        }
        if let Some(notice) = dn.last_notice.as_ref() {
            desktop_banners.push(banner(
                p.status_positive_border,
                p.status_positive_surface,
                p.status_positive_ink,
                IconName::CheckCircle,
                SharedString::from(notice.clone()),
            ));
        }
        if !desktop_banners.is_empty() {
            let mut footer = div()
                .w_full()
                .min_w_0()
                .px(px(18.0))
                .py(px(12.0))
                .border_t_1()
                .border_color(p.border_hairline)
                .bg(token_alpha(p.bg_deep, 0.35))
                .flex()
                .flex_col()
                .gap(px(8.0));
            for item in desktop_banners {
                footer = footer.child(item);
            }
            desktop_card = desktop_card.child(footer);
        }

        // Tier 1 — Notification Center & Events: master switch plus per-event toggles,
        // synced with the Mobile PWA when the embedded server is running.
        let tier1_master_enabled = prefs.enabled;
        let (tier1_label, tier1_border, tier1_bg, tier1_dot, tier1_ink) =
            match tier1_notification_badge(prefs, server_online) {
                Tier1NotificationBadge::Synced => (
                    "Synced",
                    p.status_positive_border,
                    p.status_positive_surface,
                    p.status_positive,
                    p.status_positive_ink,
                ),
                Tier1NotificationBadge::LocalOnly => (
                    "Local only",
                    p.accent_amber_border,
                    p.accent_amber_surface,
                    p.accent_amber,
                    p.accent_amber_ink,
                ),
                Tier1NotificationBadge::Off => (
                    "Off",
                    p.border_hairline,
                    p.bg_raised,
                    p.border_strong,
                    p.text_secondary,
                ),
            };
        let tier1_pill = status_pill(tier1_label, tier1_border, tier1_bg, tier1_dot, tier1_ink);

        let mut tier1_card = self
            .settings_card(p)
            .child(
                div()
                    .id("s-notif-pref-enabled-row")
                    .w_full()
                    .min_w_0()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        let next = !this.state.notification_center.preferences.enabled;
                        this.handle_update_notification_preferences(
                            NotificationPreferencesPatch {
                                enabled: Some(next),
                                ..NotificationPreferencesPatch::default()
                            },
                            cx,
                        );
                    }))
                    .child(self.settings_row(
                        "Notifications",
                        if tier1_master_enabled {
                            "On: Agent Desk records events and delivers them to desktop banners, the mobile PWA, and the Notification Center."
                        } else {
                            "Off: All notification events are muted on every channel."
                        },
                        self.settings_switch(
                            "s-notif-pref-enabled-sw",
                            tier1_master_enabled,
                            false,
                            p,
                        )
                        .into_any_element(),
                        false,
                        p,
                    )),
            );

        for group in TIER1_EVENT_GROUPS {
            let mut group_head = div()
                .w_full()
                .min_w_0()
                .px(px(18.0))
                .py(px(10.0))
                .border_t_1()
                .border_color(p.border_hairline)
                .bg(token_alpha(p.bg_deep, 0.35))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .when(!tier1_master_enabled, |el| el.opacity(0.5))
                        .child(icon(group.icon, p.text_secondary, px(13.0)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_secondary)
                                .child(group.label),
                        ),
                );
            if let Some((tab, link_label)) = group.link_tab {
                let link_hover_bg = p.bg_hover;
                group_head = group_head.child(
                    div()
                        .id(group.id)
                        .flex_shrink_0()
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .hover(move |s| s.bg(link_hover_bg))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.accent_primary)
                        .child(link_label)
                        .child(icon(IconName::ExternalLink, p.accent_primary, px(11.0)))
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.state.remote_access.active_tab = tab;
                            cx.notify();
                        })),
                );
            }
            tier1_card = tier1_card.child(group_head);

            for item in group.items {
                let checked = prefs.kind_enabled(item.kind);
                let sw = self
                    .settings_switch(item.switch_id, checked, false, p)
                    .when(!tier1_master_enabled, |el| el.cursor_default());
                let kind = item.kind;
                tier1_card = tier1_card.child(
                    div()
                        .id(item.row_id)
                        .w_full()
                        .min_w_0()
                        .when(!tier1_master_enabled, |el| el.opacity(0.5))
                        .when(tier1_master_enabled, |el| {
                            el.cursor_pointer()
                                .on_click(cx.listener(move |this, _e, _w, cx| {
                                    let next = !this
                                        .state
                                        .notification_center
                                        .preferences
                                        .kind_enabled(kind);
                                    this.handle_update_notification_preferences(
                                        NotificationPreferencesPatch::for_kind(kind, next),
                                        cx,
                                    );
                                }))
                        })
                        .child(self.settings_row(
                            item.title,
                            item.description,
                            sw.into_any_element(),
                            true,
                            p,
                        )),
                );
            }
        }

        if let Some(err) = self.state.notification_center.last_error.as_ref() {
            tier1_card = tier1_card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(18.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .bg(token_alpha(p.bg_deep, 0.35))
                    .child(banner(
                        p.status_negative_border,
                        p.status_negative_surface,
                        p.status_negative_ink,
                        IconName::AlertTriangle,
                        SharedString::from(err.clone()),
                    )),
            );
        }

        body = body.child(self.settings_section(
            "Notification Center & Events",
            None,
            Some(tier1_pill.into_any_element()),
            tier1_card.into_any_element(),
            p,
        ));

        body = body.child(self.settings_section(
            "Desktop (macOS)",
            None,
            Some(desktop_pill.into_any_element()),
            desktop_card.into_any_element(),
            p,
        ));

        let mobile_pill = if server_online {
            status_pill(
                "Ready",
                p.status_positive_border,
                p.status_positive_surface,
                p.status_positive,
                p.status_positive_ink,
            )
        } else {
            status_pill(
                "Offline",
                p.border_hairline,
                p.bg_raised,
                p.border_strong,
                p.text_secondary,
            )
        };

        let mobile_card = self
            .settings_card(p)
            .child(self.settings_row(
                "Push notifications (Web Push)",
                "Enable and test lock-screen push notifications directly inside the Mobile PWA opened from your phone.",
                self.settings_button(
                    "settings-open-remote-btn",
                    "Open Remote Access & QR",
                    Some(IconName::Smartphone),
                    true,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.remote_access.active_tab = SettingsTab::RemoteAccess;
                    cx.notify();
                }))
                .into_any_element(),
                false,
                p,
            ))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(18.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .bg(token_alpha(p.bg_deep, 0.35))
                    .child(banner(
                        if tunnel_running {
                            p.status_positive_border
                        } else {
                            p.accent_amber_border
                        },
                        if tunnel_running {
                            p.status_positive_surface
                        } else {
                            p.accent_amber_surface
                        },
                        if tunnel_running {
                            p.status_positive_ink
                        } else {
                            p.accent_amber_ink
                        },
                        if tunnel_running {
                            IconName::CheckCircle
                        } else {
                            IconName::Smartphone
                        },
                        SharedString::from(if tunnel_running {
                            "HTTPS tunnel is active. Scan the QR code on iPhone or Android, install the PWA to your Home Screen, and enable Web Push in mobile Settings."
                        } else {
                            "Browsers require HTTPS to deliver lock-screen Web Push notifications. Start the ngrok HTTPS tunnel (or open via Tailscale HTTPS) in Remote Access & QR."
                        }),
                    )),
            );

        body = body.child(self.settings_section(
            "Mobile (Web Push)",
            None,
            Some(mobile_pill.into_any_element()),
            mobile_card.into_any_element(),
            p,
        ));
        body
    }

    /// **Voice** tab mirroring Go `VoiceSettingsPanel`, reusing existing desktop TTS handlers.
    fn append_voice_tab(
        &self,
        mut body: Stateful<Div>,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let s = &self.state.voice.settings;

        // 1. General
        let lang_seg = div()
            .max_w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(3.0))
            .p(px(3.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .child(
                self.settings_segmented_option(
                    "s-voice-lang-en",
                    "English (en-US)",
                    s.lang == VoiceLang::EnUs,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.handle_update_voice_settings(
                        VoiceSettingsPatch {
                            lang: Some(VoiceLang::EnUs),
                            voice_uri: Some(String::new()),
                            ..VoiceSettingsPatch::default()
                        },
                        cx,
                    );
                })),
            )
            .child(
                self.settings_segmented_option(
                    "s-voice-lang-vi",
                    "Vietnamese (vi-VN)",
                    s.lang == VoiceLang::ViVn,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.handle_update_voice_settings(
                        VoiceSettingsPatch {
                            lang: Some(VoiceLang::ViVn),
                            voice_uri: Some(String::new()),
                            ..VoiceSettingsPatch::default()
                        },
                        cx,
                    );
                })),
            );

        let general_card = self
            .settings_card(p)
            .child(
                div()
                    .id("s-voice-enabled-row")
                    .w_full()
                    .min_w_0()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.handle_toggle_voice_enabled(cx);
                    }))
                    .child(self.settings_row(
                        "Voice mode",
                        if s.enabled {
                            "On: Spoken responses and Read buttons are enabled in desktop sessions."
                        } else {
                            "Off: Enable for spoken agent announcements via macOS say."
                        },
                        self.settings_switch("s-voice-enabled-sw", s.enabled, false, p)
                            .into_any_element(),
                        false,
                        p,
                    )),
            )
            .child(self.settings_row(
                "Language",
                "Primary language for speech output and voice selection.",
                lang_seg.into_any_element(),
                true,
                p,
            ));
        body = body.child(self.settings_section(
            "General",
            None,
            None,
            general_card.into_any_element(),
            p,
        ));

        // 2. TTS
        let verb_seg = div()
            .max_w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(3.0))
            .p(px(3.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .child(
                self.settings_segmented_option(
                    "s-voice-verb-short",
                    "Done only",
                    s.completion_verbosity == VoiceCompletionVerbosity::Short,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.handle_update_voice_settings(
                        VoiceSettingsPatch {
                            completion_verbosity: Some(VoiceCompletionVerbosity::Short),
                            ..VoiceSettingsPatch::default()
                        },
                        cx,
                    );
                })),
            )
            .child(
                self.settings_segmented_option(
                    "s-voice-verb-brief",
                    "Summary",
                    s.completion_verbosity == VoiceCompletionVerbosity::Brief,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.handle_update_voice_settings(
                        VoiceSettingsPatch {
                            completion_verbosity: Some(VoiceCompletionVerbosity::Brief),
                            ..VoiceSettingsPatch::default()
                        },
                        cx,
                    );
                })),
            )
            .child(
                self.settings_segmented_option(
                    "s-voice-verb-full",
                    "Full",
                    s.completion_verbosity == VoiceCompletionVerbosity::Full,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.handle_update_voice_settings(
                        VoiceSettingsPatch {
                            completion_verbosity: Some(VoiceCompletionVerbosity::Full),
                            ..VoiceSettingsPatch::default()
                        },
                        cx,
                    );
                })),
            );

        let scope_seg = div()
            .max_w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(3.0))
            .p(px(3.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .child(
                self.settings_segmented_option(
                    "s-voice-scope-active",
                    "Active session",
                    s.announce_scope == VoiceAnnounceScope::ActiveChat,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.handle_update_voice_settings(
                        VoiceSettingsPatch {
                            announce_scope: Some(VoiceAnnounceScope::ActiveChat),
                            ..VoiceSettingsPatch::default()
                        },
                        cx,
                    );
                })),
            )
            .child(
                self.settings_segmented_option(
                    "s-voice-scope-all",
                    "All sessions",
                    s.announce_scope == VoiceAnnounceScope::AllSessions,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.handle_update_voice_settings(
                        VoiceSettingsPatch {
                            announce_scope: Some(VoiceAnnounceScope::AllSessions),
                            ..VoiceSettingsPatch::default()
                        },
                        cx,
                    );
                })),
            );

        let target_prefix = match s.lang {
            VoiceLang::ViVn => "vi",
            VoiceLang::EnUs => "en",
        };
        let mut voices: Vec<_> = self
            .state
            .voice
            .available_voices
            .iter()
            .filter(|v| v.locale.to_lowercase().starts_with(target_prefix))
            .cloned()
            .collect();
        if voices.is_empty() {
            voices = self.state.voice.available_voices.clone();
        }
        voices.truncate(14);

        let mut voice_chips = div().flex().flex_wrap().gap(px(6.0)).child(
            self.settings_segmented_option(
                "s-voice-uri-default",
                "Language default",
                s.voice_uri.is_empty(),
                p,
            )
            .border_1()
            .border_color(if s.voice_uri.is_empty() {
                p.accent_primary
            } else {
                p.border_hairline
            })
            .on_click(cx.listener(|this, _e, _w, cx| {
                this.handle_update_voice_settings(
                    VoiceSettingsPatch {
                        voice_uri: Some(String::new()),
                        ..VoiceSettingsPatch::default()
                    },
                    cx,
                );
            })),
        );
        for (idx, v) in voices.into_iter().enumerate() {
            let vid = v.id.clone();
            let active = s.voice_uri == vid;
            let label = format!("{} ({})", v.name, v.locale);
            voice_chips = voice_chips.child(
                self.settings_segmented_option(("s-voice-uri", idx), label, active, p)
                    .border_1()
                    .border_color(if active {
                        p.accent_primary
                    } else {
                        p.border_hairline
                    })
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.handle_update_voice_settings(
                            VoiceSettingsPatch {
                                voice_uri: Some(vid.clone()),
                                ..VoiceSettingsPatch::default()
                            },
                            cx,
                        );
                    })),
            );
        }

        let rate_str = {
            let raw = format!("{:.2}", s.rate);
            format!("{}x", raw.strip_suffix('0').unwrap_or(&raw))
        };
        let rate_controls = div()
            .max_w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(
                self.settings_button("s-voice-rate-down", "-", None, false, p)
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        let next = (this.state.voice.settings.rate - 0.05).max(0.8);
                        this.handle_update_voice_settings(
                            VoiceSettingsPatch {
                                rate: Some(next),
                                ..VoiceSettingsPatch::default()
                            },
                            cx,
                        );
                    })),
            )
            .child(
                div()
                    .min_w(px(40.0))
                    .flex()
                    .justify_center()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_primary)
                    .child(rate_str),
            )
            .child(
                self.settings_button("s-voice-rate-up", "+", None, false, p)
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        let next = (this.state.voice.settings.rate + 0.05).min(1.5);
                        this.handle_update_voice_settings(
                            VoiceSettingsPatch {
                                rate: Some(next),
                                ..VoiceSettingsPatch::default()
                            },
                            cx,
                        );
                    })),
            )
            .child(
                self.settings_button(
                    "s-voice-test-btn",
                    "Test voice",
                    Some(IconName::Volume2),
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.handle_test_voice(cx);
                })),
            )
            .child(
                self.settings_button("s-voice-stop-btn", "Stop", None, false, p)
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.handle_stop_voice_speaking(cx);
                    })),
            );

        let tts_card = self
            .settings_card(p)
            .child(
                div()
                    .id("s-voice-auto-speak-row")
                    .w_full()
                    .min_w_0()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        let next = !this.state.voice.settings.auto_speak;
                        this.handle_update_voice_settings(
                            VoiceSettingsPatch {
                                auto_speak: Some(next),
                                ..VoiceSettingsPatch::default()
                            },
                            cx,
                        );
                    }))
                    .child(self.settings_row(
                        "Auto-speak notifications & replies",
                        "Automatically speak when the agent finishes replying, requests approval, or hits an error.",
                        self.settings_switch("s-voice-auto-speak-sw", s.auto_speak, false, p)
                            .into_any_element(),
                        false,
                        p,
                    )),
            )
            .child(self.settings_row(
                "Completion verbosity",
                "Choose \"Done\" only, a brief summary, or the full code-filtered response.",
                verb_seg.into_any_element(),
                true,
                p,
            ))
            .child(self.settings_row(
                "Announcement scope",
                "Respect the focused pane when Split Panes are active.",
                scope_seg.into_any_element(),
                true,
                p,
            ))
            .child(
                div()
                    .w_full()
                    .px(px(18.0))
                    .py(px(14.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(160.0))
                                    .max_w_full()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(14.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_primary)
                                            .child("Voice"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(p.text_muted)
                                            .child("Choose a macOS system voice or use the language default."),
                                    ),
                            )
                            .child(
                                self.settings_button(
                                    "s-voice-refresh-btn",
                                    if self.state.voice.voices_loading {
                                        "Loading..."
                                    } else {
                                        "Refresh"
                                    },
                                    Some(IconName::RefreshCw),
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(|this, _e, _w, cx| {
                                    this.handle_refresh_voice_list(cx);
                                })),
                            ),
                    )
                    .child(voice_chips),
            )
            .child(self.settings_row(
                "Speech rate",
                "Adjust speech speed from 0.8x to 1.5x and preview with Test voice.",
                rate_controls.into_any_element(),
                true,
                p,
            ));

        body = body.child(self.settings_section(
            "Text-to-Speech (TTS)",
            None,
            None,
            tts_card.into_any_element(),
            p,
        ));

        // 3. STT (native macOS Speech.framework)
        body = body.child(self.render_voice_tcc_status_box(true, p, cx));

        let trigger_seg = div()
            .max_w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(3.0))
            .p(px(3.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .child(
                self.settings_segmented_option(
                    "s-voice-input-tap",
                    "Tap to talk",
                    s.input_mode == VoiceInputMode::TapToTalk,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.handle_update_voice_settings(
                        VoiceSettingsPatch {
                            input_mode: Some(VoiceInputMode::TapToTalk),
                            ..VoiceSettingsPatch::default()
                        },
                        cx,
                    );
                })),
            )
            .child(
                self.settings_segmented_option(
                    "s-voice-input-auto",
                    "Auto-listen",
                    s.input_mode == VoiceInputMode::AutoListen,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.handle_update_voice_settings(
                        VoiceSettingsPatch {
                            input_mode: Some(VoiceInputMode::AutoListen),
                            ..VoiceSettingsPatch::default()
                        },
                        cx,
                    );
                })),
            );

        let stt_card = self
            .settings_card(p)
            .child(self.settings_row(
                "Microphone trigger",
                "Tap to talk opens the mic manually; Auto-listen re-opens after confirmation replies.",
                trigger_seg.into_any_element(),
                false,
                p,
            ))
            .child(
                div()
                    .id("s-voice-auto-send-row")
                    .w_full()
                    .min_w_0()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        let next = !this.state.voice.settings.auto_send;
                        this.handle_update_voice_settings(
                            VoiceSettingsPatch {
                                auto_send: Some(next),
                                ..VoiceSettingsPatch::default()
                            },
                            cx,
                        );
                    }))
                    .child(self.settings_row(
                        "Auto-send after speaking",
                        "Turn off to review and edit the prompt before sending.",
                        self.settings_switch("s-voice-auto-send-sw", s.auto_send, false, p)
                            .into_any_element(),
                        true,
                        p,
                    )),
            )
            .child(
                div()
                    .id("s-voice-commands-row")
                    .w_full()
                    .min_w_0()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        let next = !this.state.voice.settings.voice_commands;
                        this.handle_update_voice_settings(
                            VoiceSettingsPatch {
                                voice_commands: Some(next),
                                ..VoiceSettingsPatch::default()
                            },
                            cx,
                        );
                    }))
                    .child(self.settings_row(
                        "Voice commands for approvals & answers",
                        "Recognize quick commands such as approve, skip, choose 1, repeat, and stop speaking.",
                        self.settings_switch("s-voice-commands-sw", s.voice_commands, false, p)
                            .into_any_element(),
                        true,
                        p,
                    )),
            );

        body = body.child(self.settings_section(
            "Speech Input (STT)",
            None,
            None,
            stt_card.into_any_element(),
            p,
        ));
        body
    }

    /// **Git Integration** tab mirroring Go `GitIntegrationPanel`.
    fn append_git_tab(
        &self,
        mut body: Stateful<Div>,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let gf = &self.state.gitforge;
        let show_add = self.state.remote_access.show_add_git_account;

        if let Some(err) = gf.modal_error.as_ref() {
            body = body.child(
                div()
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(9.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .text_xs()
                    .text_color(p.status_negative_ink)
                    .child(err.clone()),
            );
        }
        if let Some(notice) = gf.modal_notice.as_ref() {
            body = body.child(
                div()
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(9.0))
                    .border_1()
                    .border_color(p.status_positive_border)
                    .bg(p.status_positive_surface)
                    .text_xs()
                    .text_color(p.status_positive_ink)
                    .child(notice.clone()),
            );
        }

        // Connected accounts section
        let mut accounts_stack = div().flex().flex_col().gap(px(12.0));
        if show_add {
            let provider_seg = div()
                .max_w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(3.0))
                .p(px(3.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_raised)
                .child(
                    self.settings_segmented_option(
                        "s-gf-prov-gh",
                        "GitHub",
                        gf.new_account_provider == GitProvider::Github,
                        p,
                    )
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.state.gitforge.new_account_provider = GitProvider::Github;
                        cx.notify();
                    })),
                )
                .child(
                    self.settings_segmented_option(
                        "s-gf-prov-gl",
                        "GitLab",
                        gf.new_account_provider == GitProvider::Gitlab,
                        p,
                    )
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.state.gitforge.new_account_provider = GitProvider::Gitlab;
                        cx.notify();
                    })),
                );

            let input_box = |el: AnyElement| div().w_full().min_w_0().child(el);

            let mut form = self
                .settings_card(p)
                .p(px(18.0))
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_secondary)
                                .child("Platform"),
                        )
                        .child(provider_seg),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_secondary)
                                .child("Label (optional)"),
                        )
                        .child(input_box(
                            self.gf_account_label_input.clone().into_any_element(),
                        )),
                );

            if gf.new_account_provider == GitProvider::Gitlab {
                form = form.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_secondary)
                                .child("GitLab URL (self-hosted or gitlab.com)"),
                        )
                        .child(input_box(
                            self.gf_account_base_url_input.clone().into_any_element(),
                        )),
                );
            }

            form = form
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_secondary)
                                .child("Personal Access Token (PAT)"),
                        )
                        .child(input_box(
                            self.gf_account_token_input.clone().into_any_element(),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_end()
                        .gap(px(8.0))
                        .child(
                            self.settings_button("s-gf-add-cancel", "Cancel", None, false, p)
                                .on_click(cx.listener(|this, _e, _w, cx| {
                                    this.clear_gitforge_sensitive_inputs(cx);
                                    this.state.remote_access.show_add_git_account = false;
                                    cx.notify();
                                })),
                        )
                        .child(
                            self.settings_button(
                                "s-gf-add-submit",
                                if gf.modal_busy {
                                    "Verifying..."
                                } else {
                                    "Connect account"
                                },
                                Some(IconName::Check),
                                true,
                                p,
                            )
                            .on_click(cx.listener(
                                |this, _e, _w, cx| {
                                    this.submit_add_gitforge_account(cx);
                                },
                            )),
                        ),
                );
            accounts_stack = accounts_stack.child(form);
        }

        let mut accounts_card = self.settings_card(p);
        if gf.accounts.is_empty() {
            accounts_card = accounts_card.child(
                div()
                    .p(px(18.0))
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("No GitHub or GitLab accounts connected yet."),
            );
        } else {
            for (idx, acc) in gf.accounts.iter().enumerate() {
                let aid = acc.id.clone();
                let mut item = div()
                    .w_full()
                    .px(px(18.0))
                    .py(px(14.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0));
                if idx > 0 {
                    item = item.border_t_1().border_color(p.border_hairline);
                }
                let title = if acc.label.trim().is_empty() {
                    acc.username.clone()
                } else {
                    acc.label.clone()
                };
                item = item.child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(160.0))
                                .max_w_full()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .px(px(7.0))
                                                .py(px(1.0))
                                                .rounded(px(999.0))
                                                .border_1()
                                                .border_color(p.border_hairline)
                                                .bg(p.bg_raised)
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.text_secondary)
                                                .child(acc.provider.display_name()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(13.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.text_primary)
                                                .child(title),
                                        )
                                        .when(!acc.username.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(p.text_muted)
                                                    .child(format!("@{}", acc.username)),
                                            )
                                        }),
                                )
                                .when(!acc.base_url.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_xs()
                                            .text_color(p.text_muted)
                                            .child(acc.base_url.clone()),
                                    )
                                }),
                        )
                        .child(
                            self.settings_button(
                                ("s-gf-del-acc", idx),
                                "Delete",
                                Some(IconName::Trash),
                                false,
                                p,
                            )
                            .text_color(p.status_negative_ink)
                            .on_click(cx.listener(
                                move |this, _e, _w, cx| {
                                    this.delete_gitforge_account(aid.clone(), cx);
                                },
                            )),
                        ),
                );
                if !acc.last_error.trim().is_empty() {
                    item = item.child(
                        div()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(p.status_negative_border)
                            .bg(p.status_negative_surface)
                            .text_xs()
                            .text_color(p.status_negative_ink)
                            .child(acc.last_error.clone()),
                    );
                }
                accounts_card = accounts_card.child(item);
            }
        }
        accounts_stack = accounts_stack.child(accounts_card);

        body = body.child(
            self.settings_section(
                format!("Connected accounts ({})", gf.accounts.len()),
                None,
                Some(
                    self.settings_button(
                        "s-gf-toggle-add-btn",
                        if show_add { "Close" } else { "Add account" },
                        Some(if show_add {
                            IconName::X
                        } else {
                            IconName::Plus
                        }),
                        false,
                        p,
                    )
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        let next = !this.state.remote_access.show_add_git_account;
                        if !next {
                            this.clear_gitforge_sensitive_inputs(cx);
                        }
                        this.state.remote_access.show_add_git_account = next;
                        cx.notify();
                    }))
                    .into_any_element(),
                ),
                accounts_stack.into_any_element(),
                p,
            ),
        );

        // Watched repositories section
        let mut repos_card = self.settings_card(p);
        if !gf.accounts.is_empty() {
            repos_card = repos_card.child(
                div()
                    .w_full()
                    .px(px(18.0))
                    .py(px(12.0))
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .bg(token_alpha(p.bg_deep, 0.35))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(160.0))
                            .child(self.gf_remote_query_input.clone()),
                    )
                    .child(
                        self.settings_button(
                            "s-gf-search-repos-btn",
                            if gf.remote_repos_loading {
                                "Searching..."
                            } else {
                                "Search repos"
                            },
                            Some(IconName::Search),
                            true,
                            p,
                        )
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            this.load_gitforge_remote_repos(cx);
                        })),
                    ),
            );
        }

        for (idx, cand) in gf.remote_repos.iter().take(15).enumerate() {
            let full_name = cand.full_name.clone();
            let sub = if cand.local_project_name.is_empty() {
                None
            } else {
                Some(format!("Local project: {}", cand.local_project_name))
            };
            repos_card = repos_card.child(
                div()
                    .w_full()
                    .px(px(18.0))
                    .py(px(10.0))
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .bg(token_alpha(p.accent_primary, 0.04))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(160.0))
                            .max_w_full()
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child(cand.full_name.clone()),
                            )
                            .when_some(sub, |el, s| {
                                el.child(
                                    div().text_size(px(11.0)).text_color(p.text_muted).child(s),
                                )
                            }),
                    )
                    .child(if cand.already_watched {
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("Watching")
                            .into_any_element()
                    } else {
                        self.settings_button(
                            ("s-gf-watch-cand", idx),
                            "Watch",
                            Some(IconName::Plus),
                            true,
                            p,
                        )
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.watch_gitforge_repo(full_name.clone(), cx);
                        }))
                        .into_any_element()
                    }),
            );
        }

        if gf.watched_repos.is_empty() {
            repos_card = repos_card.child(
                div()
                    .p(px(18.0))
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("No repositories watched yet. Connect an account and search to start tracking Pull / Merge Requests."),
            );
        } else {
            for (idx, repo) in gf.watched_repos.iter().enumerate() {
                let rid_toggle = repo.id.clone();
                let rid_del = repo.id.clone();
                let next_notify = !repo.notify_new_pr;
                let mut row = div()
                    .w_full()
                    .px(px(18.0))
                    .py(px(12.0))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0));
                if idx > 0 {
                    row = row.border_t_1().border_color(p.border_hairline);
                }
                row = row
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(160.0))
                            .max_w_full()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .px(px(7.0))
                                            .py(px(1.0))
                                            .rounded(px(999.0))
                                            .border_1()
                                            .border_color(p.border_hairline)
                                            .bg(p.bg_raised)
                                            .text_size(px(11.0))
                                            .text_color(p.text_secondary)
                                            .child(repo.provider.display_name()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_primary)
                                            .child(repo.full_name.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child(format!("{} open PR/MR", repo.open_pr_count)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .id(("s-gf-push-toggle", idx))
                                    .cursor_pointer()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .on_click(cx.listener(move |this, _e, _w, cx| {
                                        this.toggle_gitforge_repo_notify(
                                            rid_toggle.clone(),
                                            next_notify,
                                            cx,
                                        );
                                    }))
                                    .child(div().text_xs().text_color(p.text_muted).child("Push"))
                                    .child(ui_kit::toggle_switch(
                                        ("s-gf-push-sw", idx),
                                        repo.notify_new_pr,
                                        p,
                                    )),
                            )
                            .child(
                                ui_kit::with_tooltip(
                                    ui_kit::icon_button(
                                        ("s-gf-del-repo", idx),
                                        IconName::Trash,
                                        px(28.0),
                                        px(14.0),
                                        false,
                                        p,
                                    ),
                                    "Remove watched repository",
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _e, _w, cx| {
                                        this.remove_gitforge_watched_repo(rid_del.clone(), cx);
                                    },
                                )),
                            ),
                    );
                repos_card = repos_card.child(row);
            }
        }

        body = body.child(self.settings_section(
            format!("Watched repositories ({})", gf.watched_repos.len()),
            None,
            None,
            repos_card.into_any_element(),
            p,
        ));
        body
    }

    /// **Keyboard Shortcuts** tab mirroring Go `ShortcutsSettingsPanel`.
    fn append_shortcuts_tab(
        &self,
        mut body: Stateful<Div>,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let modal_state = &self.state.shortcuts_modal;
        let effective = resolve_effective_bindings(&self.state.shortcut_overrides);
        let override_count = self.state.shortcut_overrides.len();

        let toolbar = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(160.0))
                    .max_w_full()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("Click any key chip to rebind. Press Backspace while recording to unassign, or Esc to cancel."),
            )
            .child(
                self.settings_button(
                    "s-shortcuts-reset-all",
                    if override_count > 0 {
                        format!("Reset all defaults ({override_count})")
                    } else {
                        "Reset all defaults".to_string()
                    },
                    Some(IconName::RotateCcw),
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    if this.state.shortcut_overrides.is_empty() {
                        return;
                    }
                    this.state
                        .shortcuts_modal
                        .reset_all(&mut this.state.shortcut_overrides);
                    this.persist_shortcuts();
                    cx.notify();
                })),
            );
        body = body.child(toolbar);

        if let Some(conflict) = modal_state.pending_conflict.clone() {
            let target_label = definition_for(conflict.action).label;
            let conflict_label = definition_for(conflict.conflicting_action).label;
            let key_text =
                format_binding_mac(Some(&conflict.binding)).unwrap_or(conflict.binding.clone());
            body = body.child(
                div()
                    .w_full()
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(9.0))
                    .border_1()
                    .border_color(p.accent_amber_border)
                    .bg(p.accent_amber_surface)
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(160.0))
                            .max_w_full()
                            .text_xs()
                            .text_color(p.accent_amber_ink)
                            .child(format!(
                                "{key_text} is already assigned to \"{conflict_label}\". Reassign to \"{target_label}\"?"
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(
                                self.settings_button("s-sc-conflict-reassign", "Reassign", None, true, p)
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        if this
                                            .state
                                            .shortcuts_modal
                                            .confirm_reassign(&mut this.state.shortcut_overrides)
                                        {
                                            this.persist_shortcuts();
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                self.settings_button("s-sc-conflict-cancel", "Cancel", None, false, p)
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.state.shortcuts_modal.cancel_conflict();
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }

        for category in SHORTCUT_CATEGORY_ORDER {
            let mut card = self.settings_card(p);
            for (idx, def) in SHORTCUT_DEFINITIONS
                .iter()
                .filter(|d| d.category == *category)
                .enumerate()
            {
                let action_id = def.id;
                let is_recording = modal_state.recording_action == Some(action_id);
                let is_modified = self.state.shortcut_overrides.contains_key(&action_id);
                let eff_opt = effective.get(&action_id).and_then(Option::as_deref);
                let display = format_binding_mac(eff_opt);
                let sys_warn = eff_opt.is_some_and(is_system_reserved_binding);

                let record_btn = div()
                    .id(SharedString::from(format!("s-sc-rec-{action_id:?}")))
                    .min_w(px(96.0))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if is_recording {
                        p.accent_primary
                    } else {
                        p.border_strong
                    })
                    .bg(if is_recording {
                        token_alpha(p.accent_primary, 0.16)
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
                        p.accent_primary
                    } else if display.is_some() {
                        p.text_primary
                    } else {
                        p.text_muted
                    })
                    .on_click(cx.listener(move |this, _e, window, cx| {
                        this.state.shortcuts_modal.start_recording(action_id);
                        window.focus(&this.focus_handle);
                        cx.notify();
                    }))
                    .child(if is_recording {
                        "Press a key...".to_string()
                    } else {
                        display.unwrap_or_else(|| "Unassigned".to_string())
                    });

                let mut controls = div()
                    .max_w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(record_btn);
                if is_modified {
                    controls = controls.child(
                        ui_kit::with_tooltip(
                            ui_kit::icon_button(
                                SharedString::from(format!("s-sc-rst-{action_id:?}")),
                                IconName::RotateCcw,
                                px(28.0),
                                px(13.0),
                                false,
                                p,
                            ),
                            "Reset shortcut to default",
                            p,
                        )
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.state
                                .shortcuts_modal
                                .reset_one(&mut this.state.shortcut_overrides, action_id);
                            this.persist_shortcuts();
                            cx.notify();
                        })),
                    );
                }

                let desc = if sys_warn {
                    format!("{} (May be intercepted by macOS)", def.description)
                } else {
                    def.description.to_string()
                };
                card = card.child(self.settings_row(
                    def.label,
                    desc,
                    controls.into_any_element(),
                    idx > 0,
                    p,
                ));
            }
            body = body.child(self.settings_section(
                category.label(),
                None,
                None,
                card.into_any_element(),
                p,
            ));
        }
        body
    }

    fn append_remote_access_tab(
        &self,
        mut body: Stateful<Div>,
        active_token: Option<&str>,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ra = &self.state.remote_access;
        let mut sorted: Vec<&AccessEndpoint> = self.access_urls.iter().collect();
        sorted.sort_by_key(|ep| access_url_priority(ep.kind));
        let selected_ep = ra.selected_endpoint(&self.access_urls);

        let mut ep_pills = div().flex().flex_row().flex_wrap().gap(px(6.0));
        for (idx, ep) in sorted.iter().enumerate() {
            let is_selected =
                selected_ep.is_some_and(|sel| sel.kind == ep.kind && sel.url == ep.url);
            let kind = ep.kind;
            ep_pills = ep_pills.child(
                div()
                    .id(("ra-ep-pill", idx))
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(if is_selected {
                        p.accent_primary
                    } else {
                        p.border_strong
                    })
                    .bg(if is_selected {
                        token_alpha(p.accent_primary, 0.16)
                    } else {
                        p.bg_raised
                    })
                    .text_xs()
                    .text_color(if is_selected {
                        p.accent_primary
                    } else {
                        p.text_secondary
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state.remote_access.selected_kind = Some(kind);
                        cx.notify();
                    }))
                    .child(ep.label.clone()),
            );
        }
        body = body.child(ep_pills);

        let qr_url_opt = ra.effective_qr_url(&self.access_urls, active_token);
        let qr_box = div()
            .w_full()
            .p(px(14.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(16.0))
            .items_center()
            .child(match ra.qr_matrix(&self.access_urls, active_token) {
                Some(Ok(matrix)) => div()
                    .flex_shrink_0()
                    .rounded(px(10.0))
                    .overflow_hidden()
                    .child(QrCodeElement {
                        matrix,
                        target_size_px: 220.0,
                    })
                    .into_any_element(),
                Some(Err(err)) => div()
                    .w(px(220.0))
                    .h(px(220.0))
                    .rounded(px(10.0))
                    .bg(p.bg_deep)
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(12.0))
                    .text_xs()
                    .text_color(p.status_negative_ink)
                    .child(err)
                    .into_any_element(),
                None => div()
                    .w(px(220.0))
                    .h(px(220.0))
                    .rounded(px(10.0))
                    .bg(p.bg_deep)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("No access URL yet")
                    .into_any_element(),
            })
            .child({
                let mut info_col = div()
                    .flex_1()
                    .min_w(px(180.0))
                    .max_w_full()
                    .flex()
                    .flex_col()
                    .gap(px(8.0));
                if let Some(ep) = selected_ep {
                    info_col = info_col.child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.accent_primary)
                            .child(ep.label.clone()),
                    );
                }
                if let Some(ref url) = qr_url_opt {
                    let is_copied = self.copied_url.as_deref() == Some(url.as_str());
                    let copy_url = url.clone();
                    info_col = info_col
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .p(px(8.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(p.border_hairline)
                                .bg(p.bg_deep)
                                .text_xs()
                                .text_color(p.text_primary)
                                .child(url.clone()),
                        )
                        .child(
                            div()
                                .id("ra-copy-qr-url-btn")
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(if is_copied {
                                    p.status_positive_border
                                } else {
                                    p.border_strong
                                })
                                .bg(if is_copied {
                                    p.status_positive_surface
                                } else {
                                    p.bg_raised
                                })
                                .hover(|s| s.bg(p.bg_hover))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if is_copied {
                                    p.status_positive
                                } else {
                                    p.text_primary
                                })
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.copy_access_url(copy_url.clone(), cx);
                                }))
                                .child(if is_copied {
                                    "Link copied"
                                } else {
                                    "Copy link"
                                }),
                        );
                }
                if active_token.is_some() {
                    let embedded = ra.embed_token_in_qr;
                    info_col = info_col.child(
                        div()
                            .id("ra-toggle-embed-token")
                            .cursor_pointer()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .text_xs()
                            .text_color(p.text_secondary)
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.state.remote_access.embed_token_in_qr =
                                    !this.state.remote_access.embed_token_in_qr;
                                cx.notify();
                            }))
                            .child(if embedded { "☑" } else { "☐" })
                            .child("Embed PIN in QR code & copied link"),
                    );
                }
                info_col = info_col.child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("Open the camera on iPhone or Android and scan the QR code to jump straight into the Mobile PWA."),
                );
                info_col
            });
        body = body.child(qr_box);

        if ra.should_warn_unprotected_tunnel(&self.tunnel_state, active_token) {
            body = body.child(
                div()
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.accent_amber_border)
                    .bg(p.accent_amber_surface)
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(160.0))
                            .max_w_full()
                            .text_xs()
                            .text_color(p.accent_amber_ink)
                            .child("A public tunnel is on but no PIN is set. Anyone with the link can connect."),
                    )
                    .child(
                        div()
                            .id("ra-quick-pin-btn")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(p.accent_amber)
                            .hover(|s| s.bg(p.accent_amber_hover))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.btn_primary_ink)
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.quick_generate_and_apply_pin(cx);
                            }))
                            .child("Quick-generate PIN"),
                    ),
            );
        }

        let (tunnel_badge, badge_rgb, is_active) = match &self.tunnel_state {
            TunnelState::Stopped => ("Off", p.text_muted, false),
            TunnelState::Starting => ("Starting...", p.accent_amber, true),
            TunnelState::Running { .. } => ("Running", p.status_positive, true),
            TunnelState::Error { .. } => ("Error", p.status_negative, false),
        };
        let mut tunnel_card = div()
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.0))
                            .max_w_full()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text_primary)
                                            .child("ngrok HTTPS Tunnel"),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(999.0))
                                            .border_1()
                                            .border_color(token_alpha(badge_rgb, 0.4))
                                            .bg(token_alpha(badge_rgb, 0.12))
                                            .text_xs()
                                            .text_color(badge_rgb)
                                            .child(tunnel_badge),
                                    ),
                            )
                            .child(div().text_xs().text_color(p.text_muted).child(
                                "Reach this Mac from your phone over 4G/5G or Wi-Fi outside your LAN.",
                            )),
                    )
                    .child(
                        div()
                            .id("ra-toggle-tunnel-btn")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(if is_active {
                                p.status_negative
                            } else {
                                p.btn_primary_bg
                            })
                            .hover(|s| {
                                s.bg(if is_active {
                                    p.status_negative_border
                                } else {
                                    p.btn_primary_hover
                                })
                            })
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.btn_primary_ink)
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.toggle_ngrok_tunnel(cx);
                            }))
                            .child(if ra.tunnel_busy {
                                "Working..."
                            } else if is_active {
                                "Stop Tunnel"
                            } else {
                                "Start Tunnel"
                            }),
                    ),
            );

        if let TunnelState::Error { message } = &self.tunnel_state {
            tunnel_card = tunnel_card.child(
                div()
                    .p(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .text_xs()
                    .text_color(p.status_negative_ink)
                    .child(message.clone()),
            );
        }

        tunnel_card = tunnel_card.child(
            div()
                .id("ra-toggle-autostart-tunnel")
                .cursor_pointer()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .text_xs()
                .text_color(p.text_secondary)
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.toggle_auto_start_tunnel(cx);
                }))
                .child(if ra.auto_start_tunnel_draft {
                    "☑"
                } else {
                    "☐"
                })
                .child("Auto-start tunnel when the app opens"),
        );

        body.child(tunnel_card)
    }

    fn append_server_tab(
        &self,
        mut body: Stateful<Div>,
        running_port: u16,
        live_configured_port: u16,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ra = &self.state.remote_access;
        let has_pin_draft = !ra.pin_draft.trim().is_empty();

        let pin_card = div()
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(160.0))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("PIN / Access Token (applies instantly)"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("ra-pin-reveal-btn")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .border_1()
                                    .border_color(p.border_strong)
                                    .bg(p.bg_hover)
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.state.remote_access.show_pin =
                                            !this.state.remote_access.show_pin;
                                        cx.notify();
                                    }))
                                    .child(if ra.show_pin { "Hide" } else { "Reveal / Edit" }),
                            )
                            .child(
                                div()
                                    .id("ra-pin-gen-btn")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .border_1()
                                    .border_color(p.border_strong)
                                    .bg(p.bg_hover)
                                    .text_xs()
                                    .text_color(p.accent_primary)
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        let pin = generate_access_pin();
                                        this.state.remote_access.pin_draft = pin.clone();
                                        this.state.remote_access.show_pin = true;
                                        this.ra_pin_input.update(cx, |input, cx| {
                                            input.restore_text(pin, cx);
                                        });
                                        cx.notify();
                                    }))
                                    .child("Generate"),
                            )
                            .child(
                                div()
                                    .id("ra-pin-clear-btn")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .border_1()
                                    .border_color(p.border_strong)
                                    .bg(p.bg_hover)
                                    .text_xs()
                                    .text_color(p.status_negative_ink)
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.state.remote_access.pin_draft.clear();
                                        this.ra_pin_input.update(cx, |input, cx| {
                                            input.restore_text(String::new(), cx);
                                        });
                                        cx.notify();
                                    }))
                                    .child("Disable PIN"),
                            ),
                    ),
            )
            .child(if ra.show_pin {
                self.ra_pin_input.clone().into_any_element()
            } else {
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_deep)
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(if has_pin_draft {
                        "•••••••• (PIN set)"
                    } else {
                        "No PIN set — Open access"
                    })
                    .into_any_element()
            });

        let derived_node_id = slugify_node_id(&ra.name_draft);
        let port_changed = ra
            .port_draft
            .trim()
            .parse::<u16>()
            .ok()
            .is_some_and(|p| running_port > 0 && p != running_port);

        let form_card =
            div()
                .p(px(12.0))
                .rounded(px(10.0))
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
                        .gap(px(4.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .justify_between()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child("Machine Name"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(format!("nodeId: {derived_node_id}")),
                                ),
                        )
                        .child(self.ra_name_input.clone()),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child("Listen Port"),
                        )
                        .child(self.ra_port_input.clone())
                        .child(if port_changed || ra.port_restart_pending {
                            div().text_xs().text_color(p.accent_amber_ink).child(format!(
                                "Currently running on port {running_port} — the new port applies when you reopen the app."
                            ))
                        } else {
                            div()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(format!("Current port: {running_port}"))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child("Allowed workspace roots"),
                        )
                        .child(self.ra_roots_input.clone())
                        .child(div().text_xs().text_color(p.text_muted).child(
                            "One per line or comma-separated (empty = no restriction).",
                        )),
                )
                .child(
                    div().flex().flex_row().justify_end().child(
                        div()
                            .id("ra-save-settings-btn")
                            .cursor_pointer()
                            .px(px(14.0))
                            .py(px(7.0))
                            .rounded(px(7.0))
                            .bg(if ra.saving {
                                p.bg_hover
                            } else {
                                p.btn_primary_bg
                            })
                            .hover(|s| {
                                if ra.saving {
                                    s
                                } else {
                                    s.bg(p.btn_primary_hover)
                                }
                            })
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if ra.saving {
                                p.text_muted
                            } else {
                                p.btn_primary_ink
                            })
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.save_remote_access_settings(cx);
                            }))
                            .child(if ra.saving {
                                "Saving..."
                            } else {
                                "Save & Apply"
                            }),
                    ),
                );

        let (hooks_badge, hooks_rgb, is_installed) = match ra.hooks_status.as_ref() {
            Some(st) if st.installed => {
                let port_txt = st
                    .configured_port
                    .map(|p| format!("Installed · port {p}"))
                    .unwrap_or_else(|| "Installed".to_string());
                let color = if ra.hooks_port_mismatch(live_configured_port) {
                    p.accent_amber
                } else {
                    p.status_positive
                };
                (port_txt, color, true)
            }
            Some(_) => ("Not installed".to_string(), p.text_muted, false),
            None => ("Checking...".to_string(), p.text_muted, false),
        };
        let port_mismatch = ra.hooks_port_mismatch(live_configured_port);

        let mut hooks_actions = div().flex().flex_row().flex_wrap().gap(px(8.0)).child(
            div()
                .id("ra-install-hooks-btn")
                .cursor_pointer()
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .bg(p.btn_primary_bg)
                .hover(|s| s.bg(p.btn_primary_hover))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.btn_primary_ink)
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.install_or_update_hooks_from_modal(cx);
                }))
                .child(if ra.hooks_busy {
                    "Working..."
                } else if port_mismatch {
                    "Update to new port"
                } else if is_installed {
                    "Update Hooks"
                } else {
                    "Install Hooks"
                }),
        );
        if is_installed {
            hooks_actions = hooks_actions.child(
                div()
                    .id("ra-uninstall-hooks-btn")
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .hover(|s| s.bg(token_alpha(p.status_negative, 0.28)))
                    .text_xs()
                    .text_color(p.status_negative_ink)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.uninstall_hooks_from_modal(cx);
                    }))
                    .child("Remove Hooks"),
            );
        }

        let hooks_card = div()
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.0))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Antigravity Hooks (~/.gemini/config/hooks.json)"),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(999.0))
                            .border_1()
                            .border_color(token_alpha(hooks_rgb, 0.4))
                            .bg(token_alpha(hooks_rgb, 0.12))
                            .text_xs()
                            .text_color(hooks_rgb)
                            .child(hooks_badge),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("Only manages the \"agent-desk\" key. The \"agent-manager\" key and all other config are always preserved."),
            )
            .child(hooks_actions);

        body = body.child(pin_card).child(form_card).child(hooks_card);
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDbPath(PathBuf);

    impl TempDbPath {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(1);
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-remote-access-view-{label}-{}-{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir.join("state.db"))
        }

        fn path(&self) -> &PathBuf {
            &self.0
        }
    }

    impl Drop for TempDbPath {
        fn drop(&mut self) {
            if let Some(parent) = self.0.parent() {
                let _ = std::fs::remove_dir_all(parent);
            }
        }
    }

    struct MockNotificationSink {
        prefs: RefCell<NotificationPreferences>,
        patches: RefCell<Vec<NotificationPreferencesPatch>>,
        fail_with: Option<String>,
    }

    impl MockNotificationSink {
        fn new(initial: NotificationPreferences) -> Self {
            Self {
                prefs: RefCell::new(initial),
                patches: RefCell::new(Vec::new()),
                fail_with: None,
            }
        }

        fn failing(initial: NotificationPreferences, msg: impl Into<String>) -> Self {
            Self {
                prefs: RefCell::new(initial),
                patches: RefCell::new(Vec::new()),
                fail_with: Some(msg.into()),
            }
        }
    }

    impl NotificationPreferencesSink for MockNotificationSink {
        fn notification_preferences(&self) -> NotificationPreferences {
            self.prefs.borrow().clone()
        }

        fn update_notification_preferences(
            &self,
            patch: &NotificationPreferencesPatch,
        ) -> Result<NotificationPreferences, CoreError> {
            self.patches.borrow_mut().push(patch.clone());
            if let Some(err) = &self.fail_with {
                return Err(CoreError::Io(std::io::Error::other(err.clone())));
            }
            let next = self.prefs.borrow().apply_patch(patch);
            *self.prefs.borrow_mut() = next.clone();
            Ok(next)
        }
    }

    #[test]
    fn tier1_notification_badge_covers_enabled_and_server_states() {
        let on = NotificationPreferences::default();
        let off = NotificationPreferences {
            enabled: false,
            ..NotificationPreferences::default()
        };

        assert_eq!(
            tier1_notification_badge(&on, true),
            Tier1NotificationBadge::Synced
        );
        assert_eq!(
            tier1_notification_badge(&on, false),
            Tier1NotificationBadge::LocalOnly
        );
        assert_eq!(
            tier1_notification_badge(&off, true),
            Tier1NotificationBadge::Off
        );
        assert_eq!(
            tier1_notification_badge(&off, false),
            Tier1NotificationBadge::Off
        );
    }

    #[test]
    fn tier1_event_groups_cover_all_eight_kinds_in_design_order_with_unique_ids() {
        let labels: Vec<&str> = TIER1_EVENT_GROUPS.iter().map(|g| g.label).collect();
        assert_eq!(
            labels,
            vec!["Session", "Git", "Workflow & Automation", "App Updates"]
        );

        let mut seen_kinds = Vec::new();
        let mut seen_ids = HashSet::new();
        for group in TIER1_EVENT_GROUPS {
            assert!(!group.id.is_empty());
            assert!(
                seen_ids.insert(group.id),
                "duplicate group id: {}",
                group.id
            );
            assert!(!group.items.is_empty());
            for item in group.items {
                assert!(!item.row_id.is_empty());
                assert!(!item.switch_id.is_empty());
                assert!(!item.title.is_empty());
                assert!(!item.description.is_empty());
                assert!(
                    seen_ids.insert(item.row_id),
                    "duplicate row id: {}",
                    item.row_id
                );
                assert!(
                    seen_ids.insert(item.switch_id),
                    "duplicate switch id: {}",
                    item.switch_id
                );
                seen_kinds.push(item.kind);
            }
        }

        assert_eq!(seen_kinds, NotificationKind::ALL.to_vec());

        let git_group = &TIER1_EVENT_GROUPS[1];
        assert_eq!(
            git_group.link_tab,
            Some((SettingsTab::Git, "Git Integration"))
        );
        let git_pr = &git_group.items[0];
        assert_eq!(git_pr.kind, NotificationKind::GitNewPr);
        assert!(git_pr.description.contains("Git Integration"));
        assert!(git_pr.description.contains("notify_new_pr"));
    }

    #[test]
    fn apply_and_persist_uses_server_handle_when_online_and_surfaces_errors() {
        let tmp = TempDbPath::new("online");
        let store = SettingsStore::open(tmp.path().clone()).expect("open store");
        let sentinel = NotificationPreferences {
            app_update: false,
            ..NotificationPreferences::default()
        };
        store
            .save_notification_preferences(&sentinel)
            .expect("save sentinel");

        let sink = MockNotificationSink::new(NotificationPreferences::default());
        let mut nc = NotificationCenterState::default();
        nc.set_error("stale error");

        // Empty patch is a no-op.
        apply_and_persist_notification_preferences(
            &mut nc,
            &NotificationPreferencesPatch::default(),
            Some(&sink),
            Some(&store),
        );
        assert!(sink.patches.borrow().is_empty());
        assert_eq!(nc.last_error.as_deref(), Some("stale error"));

        // Per-kind patch goes through sink, clears error, and does not write directly to store.
        let kind_patch = NotificationPreferencesPatch::for_kind(NotificationKind::GitNewPr, false);
        apply_and_persist_notification_preferences(&mut nc, &kind_patch, Some(&sink), Some(&store));
        assert!(!nc.preferences.git_new_pr);
        assert_eq!(nc.last_error, None);
        assert_eq!(sink.patches.borrow().len(), 1);
        assert_eq!(
            store.load_notification_preferences().expect("reload"),
            sentinel
        );

        // Master switch patch propagates through sink.
        let master_patch = NotificationPreferencesPatch {
            enabled: Some(false),
            ..NotificationPreferencesPatch::default()
        };
        apply_and_persist_notification_preferences(
            &mut nc,
            &master_patch,
            Some(&sink),
            Some(&store),
        );
        assert!(!nc.preferences.enabled);
        assert!(!nc.preferences.git_new_pr);
        assert_eq!(sink.patches.borrow().len(), 2);

        // Sink error leaves preferences intact and records last_error.
        let failing_sink = MockNotificationSink::failing(nc.preferences.clone(), "disk full");
        apply_and_persist_notification_preferences(
            &mut nc,
            &NotificationPreferencesPatch {
                enabled: Some(true),
                ..NotificationPreferencesPatch::default()
            },
            Some(&failing_sink),
            Some(&store),
        );
        assert!(!nc.preferences.enabled);
        assert!(
            nc.last_error
                .as_deref()
                .is_some_and(|e| e.contains("disk full"))
        );
    }

    #[test]
    fn apply_and_persist_falls_back_to_settings_store_when_offline() {
        let tmp = TempDbPath::new("offline");
        let store = SettingsStore::open(tmp.path().clone()).expect("open store");
        let mut nc = NotificationCenterState::default();
        nc.set_error("previous error");

        // Per-kind toggle persists directly to SQLite when offline.
        apply_and_persist_notification_preferences(
            &mut nc,
            &NotificationPreferencesPatch::for_kind(NotificationKind::WorkflowCheckpoint, false),
            None,
            Some(&store),
        );
        assert!(!nc.preferences.workflow_checkpoint);
        assert_eq!(nc.last_error, None);
        assert_eq!(
            store.load_notification_preferences().expect("reload"),
            nc.preferences
        );

        // Master switch off preserves per-kind flags and persists directly.
        apply_and_persist_notification_preferences(
            &mut nc,
            &NotificationPreferencesPatch {
                enabled: Some(false),
                ..NotificationPreferencesPatch::default()
            },
            None,
            Some(&store),
        );
        assert!(!nc.preferences.enabled);
        assert!(!nc.preferences.workflow_checkpoint);
        assert!(nc.preferences.session_done);
        assert_eq!(
            store.load_notification_preferences().expect("reload"),
            nc.preferences
        );

        // Store-less fallback updates in memory only.
        let mut mem = NotificationCenterState::default();
        mem.set_error("err");
        apply_and_persist_notification_preferences(
            &mut mem,
            &NotificationPreferencesPatch::for_kind(NotificationKind::AppUpdate, false),
            None,
            None,
        );
        assert!(!mem.preferences.app_update);
        assert_eq!(mem.last_error, None);
    }

    #[test]
    fn hydrate_notification_preferences_syncs_online_offline_and_storeless() {
        let tmp = TempDbPath::new("hydrate");
        let store = SettingsStore::open(tmp.path().clone()).expect("open store");
        let stored = NotificationPreferences {
            git_new_pr: false,
            ..NotificationPreferences::default()
        };
        store
            .save_notification_preferences(&stored)
            .expect("save stored");

        let server_prefs = NotificationPreferences {
            enabled: false,
            app_update: false,
            ..NotificationPreferences::default()
        };
        let sink = MockNotificationSink::new(server_prefs.clone());

        // Online prefers server handle over store.
        let mut nc = NotificationCenterState::default();
        nc.set_error("old");
        hydrate_notification_preferences(&mut nc, Some(&sink), Some(&store));
        assert_eq!(nc.preferences, server_prefs);
        assert_eq!(nc.last_error, None);

        // Offline reloads from store.
        nc.set_error("old");
        hydrate_notification_preferences(&mut nc, None, Some(&store));
        assert_eq!(nc.preferences, stored);
        assert_eq!(nc.last_error, None);

        // Store-less and offline preserves existing in-memory preferences.
        let before = nc.preferences.clone();
        hydrate_notification_preferences(&mut nc, None, None);
        assert_eq!(nc.preferences, before);
    }
}
