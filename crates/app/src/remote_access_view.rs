use std::path::PathBuf;

use agent_desk_core::auto_approve::AutoApproveScope;
use agent_desk_core::hooks::{
    default_antigravity_hooks_path, inspect_antigravity_hooks, install_antigravity_hooks,
    uninstall_antigravity_hooks,
};
use agent_desk_core::network::{AccessEndpoint, access_url_priority, slugify_node_id};
use agent_desk_core::qr::QrMatrix;
use agent_desk_core::settings_store::generate_access_pin;
use agent_desk_core::tunnel::TunnelState;
use agent_desk_server::ServerRuntimeStatus;
use gpui::{
    App, Bounds, Context, Div, Element, ElementId, FontWeight, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, Pixels, Rgba, Stateful, Style, Window, div, fill, point, prelude::*, px,
    relative, rgb, size,
};

use crate::icons::{IconName, icon};
use crate::remote_access_state::SettingsTab;
use crate::state::ActiveModal;
use crate::theme::{self, COLOR_SCHEME_META, ColorSchemeId, ThemeMode, ThemeTokens};
use crate::ui_kit;
use crate::view::AgentDeskView;

const QR_QUIET_ZONE_MODULES: usize = 4;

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
        if let Some(handle) = &self.server_handle {
            let live = handle.live_settings();
            let running_port = handle.local_addr().port();
            self.tunnel_state = handle.tunnel_state();
            self.state
                .remote_access
                .populate_from_live(&live, running_port);
        } else {
            self.state.remote_access.error = Some(
                "Embedded server is not running — check whether the port is already in use, then reopen the app."
                    .to_string(),
            );
        }
        self.sync_remote_access_inputs(cx);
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
    /// Consumed by the sidebar footer theme button (Task 9).
    #[allow(dead_code)]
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

    /// Unified Settings modal: title **Settings**, `x` close button, three
    /// pill tabs (`Appearance & General`, `Remote Access & QR`,
    /// `Server & Hooks`) over a ~70vh scrolling body. All colors come from
    /// `ThemeTokens` so a theme change restyles the open modal immediately.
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

        let header = div()
            .px(px(16.0))
            .py(px(12.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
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
                            .child("Settings"),
                    )
                    .child(div().text_xs().text_color(p.text_muted).child(
                        match &self.server_status {
                            ServerRuntimeStatus::Running {
                                bind_addr,
                                auth_enabled,
                                ..
                            } => format!(
                                "Running {bind_addr} · {}",
                                if *auth_enabled {
                                    "PIN protected"
                                } else {
                                    "Open access"
                                }
                            ),
                            ServerRuntimeStatus::Failed(err) => {
                                format!("Server error: {err}")
                            }
                        },
                    )),
            )
            .child(
                ui_kit::icon_button(
                    "settings-close-btn",
                    IconName::X,
                    px(28.0),
                    px(15.0),
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.close_active_modal(window, cx);
                })),
            );

        let tabs = div()
            .px(px(16.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(8.0))
            .children(SettingsTab::ALL.into_iter().enumerate().map(|(idx, tab)| {
                let active = ra.active_tab == tab;
                div()
                    .id(("settings-tab", idx))
                    .cursor_pointer()
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(if active {
                        p.accent_primary
                    } else {
                        p.border_strong
                    })
                    .bg(if active {
                        token_alpha(p.accent_primary, 0.15)
                    } else {
                        p.bg_raised
                    })
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if active {
                        p.accent_primary
                    } else {
                        p.text_secondary
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state.remote_access.active_tab = tab;
                        this.state.remote_access.error = None;
                        this.state.remote_access.notice = None;
                        cx.notify();
                    }))
                    .child(tab.label())
            }));

        let mut body = div()
            .id("settings-scroll-body")
            .track_scroll(&self.remote_access_scroll)
            .flex_1()
            .min_h_0()
            .max_h(relative(0.7))
            .overflow_y_scroll()
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(12.0));

        if let Some(err) = ra.error.as_ref() {
            body = body.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .text_xs()
                    .text_color(p.status_negative_ink)
                    .child(err.clone()),
            );
        }
        if let Some(notice) = ra.notice.as_ref() {
            body = body.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(p.status_positive_border)
                    .bg(p.status_positive_surface)
                    .text_xs()
                    .text_color(p.status_positive_ink)
                    .child(notice.clone()),
            );
        }

        body = match ra.active_tab {
            SettingsTab::Appearance => self.append_appearance_tab(body, p, cx),
            SettingsTab::RemoteAccess => {
                self.append_remote_access_tab(body, active_token.as_deref(), p, cx)
            }
            SettingsTab::Server => {
                self.append_server_tab(body, running_port, live_configured_port, p, cx)
            }
        };

        div()
            .id("settings-modal")
            .w(px(720.0))
            .max_w(relative(0.92))
            .max_h(relative(0.9))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(tabs)
            .child(body)
    }

    /// Appearance & General tab (spec §4.7): a **Theme** section with a
    /// Dark/Light segmented control and a 4×2 grid of scheme cards built
    /// from [`COLOR_SCHEME_META`], plus a **General** section with the Keep
    /// Awake and Global Auto-Approve switches.
    fn append_appearance_tab(
        &self,
        mut body: Stateful<Div>,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let mode = self.state.theme.mode;
        let transparent = token_alpha(p.text_primary, 0.0);
        let seg_active_bg = token_alpha(p.accent_primary, 0.15);
        let seg_hover = p.bg_hover;

        body = body.child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_secondary)
                .child("Theme"),
        );

        // Dark / Light segmented control bound to `state.theme.mode`.
        let mode_dark = mode == ThemeMode::Dark;
        let mode_light = mode == ThemeMode::Light;
        let segmented = div()
            .flex()
            .flex_row()
            .gap(px(4.0))
            .p(px(3.0))
            .rounded(px(9.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .child(
                div()
                    .id("theme-mode-dark")
                    .cursor_pointer()
                    .px(px(18.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if mode_dark {
                        p.accent_primary
                    } else {
                        p.text_secondary
                    })
                    .bg(if mode_dark {
                        seg_active_bg
                    } else {
                        transparent
                    })
                    .hover(move |s| s.bg(if mode_dark { seg_active_bg } else { seg_hover }))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.set_theme_mode(ThemeMode::Dark, cx);
                    }))
                    .child("Dark"),
            )
            .child(
                div()
                    .id("theme-mode-light")
                    .cursor_pointer()
                    .px(px(18.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if mode_light {
                        p.accent_primary
                    } else {
                        p.text_secondary
                    })
                    .bg(if mode_light {
                        seg_active_bg
                    } else {
                        transparent
                    })
                    .hover(move |s| s.bg(if mode_light { seg_active_bg } else { seg_hover }))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.set_theme_mode(ThemeMode::Light, cx);
                    }))
                    .child("Light"),
            );
        body = body.child(segmented);

        // 4×2 grid of color-scheme cards (4 swatches for the active mode,
        // label + flavor label; selected card gets an accent border + check).
        let mut grid = div().flex().flex_row().flex_wrap().gap(px(8.0));
        for (idx, meta) in COLOR_SCHEME_META.iter().enumerate() {
            let selected = self.state.theme.scheme == meta.id;
            let variant = match mode {
                ThemeMode::Dark => meta.dark,
                ThemeMode::Light => meta.light,
            };
            let mut swatches = div().h(px(36.0)).flex().flex_row().flex_shrink_0();
            for swatch in variant.swatches {
                swatches = swatches.child(div().flex_1().h_full().bg(rgb(swatch)));
            }
            let scheme = meta.id;
            grid = grid.child(
                div()
                    .id(("theme-scheme-card", idx))
                    .w(px(160.0))
                    .cursor_pointer()
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(if selected {
                        p.accent_primary
                    } else {
                        p.border_hairline
                    })
                    .bg(if selected {
                        token_alpha(p.accent_primary, 0.08)
                    } else {
                        p.bg_raised
                    })
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(swatches)
                    .child(
                        div()
                            .p(px(8.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_primary)
                                            .child(meta.label),
                                    )
                                    .when(selected, |el| {
                                        el.child(icon(IconName::Check, p.accent_primary, px(12.0)))
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .child(variant.flavor_label),
                            ),
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.set_color_scheme(scheme, cx);
                    })),
            );
        }
        body = body.child(grid);

        // --- General section ---
        body = body.child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_secondary)
                .child("General"),
        );

        let keep_awake_row = self
            .appearance_toggle_row(
                "appearance-keep-awake-row",
                "appearance-keep-awake-switch",
                "Keep Awake",
                "Keep this Mac awake while Agent Desk is running",
                self.keep_awake_enabled,
                p,
            )
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.toggle_keep_awake(cx);
            }));
        body = body.child(keep_awake_row);

        let auto_approve_enabled = self.state.auto_approve.global;
        let auto_approve_row = self
            .appearance_toggle_row(
                "appearance-global-auto-approve-row",
                "appearance-global-auto-approve-switch",
                "Global Auto-Approve",
                "Auto-approve permission prompts for all projects",
                auto_approve_enabled,
                p,
            )
            .on_click(cx.listener(|this, _event, _window, cx| {
                let next = !this.state.auto_approve.global;
                this.toggle_auto_approve(AutoApproveScope::Global, None, next, cx);
            }));
        body = body.child(auto_approve_row);

        body
    }

    /// Labeled settings row for the Appearance tab: title + subtitle on the
    /// left, a [`ui_kit::toggle_switch`] on the right. The caller attaches
    /// `.on_click(...)` to flip the underlying state.
    fn appearance_toggle_row(
        &self,
        row_id: &'static str,
        switch_id: &'static str,
        title: &'static str,
        subtitle: &'static str,
        checked: bool,
        p: &ThemeTokens,
    ) -> Stateful<Div> {
        let row_hover = p.bg_hover;
        div()
            .id(row_id)
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .px(px(10.0))
            .py(px(9.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .hover(move |s| s.bg(row_hover))
            .cursor_pointer()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child(title),
                    )
                    .child(div().text_xs().text_color(p.text_muted).child(subtitle)),
            )
            .child(ui_kit::toggle_switch(switch_id, checked, p))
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
            .p(px(14.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .flex()
            .flex_row()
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
                let mut info_col = div().flex_1().min_w_0().flex().flex_col().gap(px(8.0));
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
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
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
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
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
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("PIN / Access Token (applies instantly)"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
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
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .bg(p.bg_deep)
                    .text_xs()
                    .text_color(p.text_primary)
                    .child(self.ra_pin_input.clone())
                    .into_any_element()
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
                                .justify_between()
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
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(p.border_strong)
                                .bg(p.bg_deep)
                                .text_xs()
                                .text_color(p.text_primary)
                                .child(self.ra_name_input.clone()),
                        ),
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
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(p.border_strong)
                                .bg(p.bg_deep)
                                .text_xs()
                                .text_color(p.text_primary)
                                .child(self.ra_port_input.clone()),
                        )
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
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(6.0))
                                .min_h(px(58.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(p.border_strong)
                                .bg(p.bg_deep)
                                .text_xs()
                                .text_color(p.text_primary)
                                .child(self.ra_roots_input.clone()),
                        )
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

        let mut hooks_actions = div().flex().flex_row().gap(px(8.0)).child(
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
                    .items_center()
                    .justify_between()
                    .child(
                        div()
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
