use std::path::PathBuf;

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
    IntoElement, LayoutId, Pixels, Stateful, Style, Window, div, fill, point, prelude::*, px, rgb,
    size,
};

use crate::remote_access_state::RemoteAccessTab;
use crate::state::ActiveModal;
use crate::view::{AgentDeskView, rgb_alpha};

const QR_QUIET_ZONE_MODULES: usize = 4;

fn resolve_home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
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
    pub(crate) fn open_remote_access_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.capture_previous_focus(window, cx);
        if let Some(handle) = &self.server_handle {
            let live = handle.live_settings();
            let running_port = handle.local_addr().port();
            self.tunnel_state = handle.tunnel_state();
            self.state
                .remote_access
                .populate_from_live(&live, running_port);
        } else {
            self.state.remote_access.error = Some(
                "Server nhúng hiện không chạy — kiểm tra cổng đang bị chiếm dụng rồi mở lại app."
                    .to_string(),
            );
        }
        self.sync_remote_access_inputs(cx);
        self.state.open_modal(ActiveModal::RemoteAccess);
        self.refresh_hooks_status(cx);
        cx.notify();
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
                            Some(format!("Không thể đọc hooks.json: {err}"));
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
            self.state.remote_access.error = Some("Server nhúng hiện không chạy.".to_string());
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
                                "Đã lưu và áp dụng nóng! Cổng mới {} sẽ áp dụng khi mở lại app.",
                                applied.settings.configured_port
                            )
                        } else {
                            "Đã lưu và áp dụng nóng cấu hình server.".to_string()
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
                        .map_err(|err| format!("Không xác định được đường dẫn app: {err}"))?;
                    install_antigravity_hooks(&hooks_path, &exe_path, target_port)
                        .map_err(|err| format!("Cài Hooks thất bại: {err}"))?;
                    inspect_antigravity_hooks(&hooks_path)
                        .map_err(|err| format!("Không đọc lại được Hooks: {err}"))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.remote_access.hooks_busy = false;
                match res {
                    Ok(status) => {
                        view.state.remote_access.hooks_status = Some(status);
                        view.state.remote_access.notice = Some(
                            "Đã cài / cập nhật khóa \"agent-desk\" trong hooks.json.".to_string(),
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
                        .map_err(|err| format!("Gỡ Hooks thất bại: {err}"))?;
                    let status = inspect_antigravity_hooks(&hooks_path)
                        .map_err(|err| format!("Không đọc lại được Hooks: {err}"))?;
                    Ok::<_, String>((removed, status))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.remote_access.hooks_busy = false;
                match res {
                    Ok((removed, status)) => {
                        view.state.remote_access.hooks_status = Some(status);
                        view.state.remote_access.notice = Some(if removed {
                            "Đã gỡ khóa \"agent-desk\" khỏi hooks.json.".to_string()
                        } else {
                            "Không tìm thấy khóa \"agent-desk\" trong hooks.json.".to_string()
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

    pub(crate) fn render_remote_access_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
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
            .border_color(rgb(0x27272a))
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
                            .text_color(rgb(0xf4f4f5))
                            .child("Truy cập từ xa & Server"),
                    )
                    .child(div().text_xs().text_color(rgb(0x71717a)).child(
                        match &self.server_status {
                            ServerRuntimeStatus::Running {
                                bind_addr,
                                auth_enabled,
                                ..
                            } => format!(
                                "Đang chạy {bind_addr} · {}",
                                if *auth_enabled {
                                    "Bảo vệ PIN"
                                } else {
                                    "Chế độ Mở"
                                }
                            ),
                            ServerRuntimeStatus::Failed(err) => {
                                format!("Server lỗi: {err}")
                            }
                        },
                    )),
            )
            .child(
                div()
                    .id("remote-access-close-btn")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .hover(|style| style.bg(rgb(0x27272a)))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.close_active_modal(window, cx);
                    }))
                    .child("✕"),
            );

        let tab_pill = |id: &'static str, label: &'static str, tab: RemoteAccessTab| {
            let active = ra.active_tab == tab;
            div()
                .id(id)
                .cursor_pointer()
                .px(px(12.0))
                .py(px(6.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(if active { rgb(0x3b82f6) } else { rgb(0x27272a) })
                .bg(if active {
                    rgb_alpha(0x2563eb, 0x26)
                } else {
                    rgb(0x18181b)
                })
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if active { rgb(0x93c5fd) } else { rgb(0xa1a1aa) })
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.state.remote_access.active_tab = tab;
                    this.state.remote_access.error = None;
                    this.state.remote_access.notice = None;
                    cx.notify();
                }))
                .child(label)
        };

        let tabs = div()
            .px(px(16.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .flex()
            .flex_row()
            .gap(px(8.0))
            .child(tab_pill(
                "ra-tab-connect",
                "Kết nối điện thoại",
                RemoteAccessTab::Connect,
            ))
            .child(tab_pill(
                "ra-tab-settings",
                "Cấu hình Server & Hooks",
                RemoteAccessTab::Settings,
            ));

        let mut body = div()
            .id("remote-access-scroll-body")
            .track_scroll(&self.remote_access_scroll)
            .flex_1()
            .min_h_0()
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
                    .border_color(rgb_alpha(0xef4444, 0x66))
                    .bg(rgb_alpha(0xef4444, 0x18))
                    .text_xs()
                    .text_color(rgb(0xfca5a5))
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
                    .border_color(rgb_alpha(0x22c55e, 0x66))
                    .bg(rgb_alpha(0x22c55e, 0x18))
                    .text_xs()
                    .text_color(rgb(0x86efac))
                    .child(notice.clone()),
            );
        }

        body = match ra.active_tab {
            RemoteAccessTab::Connect => self.append_connect_tab(body, active_token.as_deref(), cx),
            RemoteAccessTab::Settings => {
                self.append_settings_tab(body, running_port, live_configured_port, cx)
            }
        };

        div()
            .id("remote-access-modal")
            .w(px(620.0))
            .max_h(px(720.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(rgb(0x3f3f46))
            .bg(rgb(0x111113))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header)
            .child(tabs)
            .child(body)
    }

    fn append_connect_tab(
        &self,
        mut body: Stateful<Div>,
        active_token: Option<&str>,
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
                        rgb(0x3b82f6)
                    } else {
                        rgb(0x3f3f46)
                    })
                    .bg(if is_selected {
                        rgb_alpha(0x2563eb, 0x28)
                    } else {
                        rgb(0x18181b)
                    })
                    .text_xs()
                    .text_color(if is_selected {
                        rgb(0xbfdbfe)
                    } else {
                        rgb(0xd4d4d8)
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
            .border_color(rgb(0x27272a))
            .bg(rgb(0x18181b))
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
                    .bg(rgb(0x27272a))
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(12.0))
                    .text_xs()
                    .text_color(rgb(0xfca5a5))
                    .child(err)
                    .into_any_element(),
                None => div()
                    .w(px(220.0))
                    .h(px(220.0))
                    .rounded(px(10.0))
                    .bg(rgb(0x27272a))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(rgb(0x71717a))
                    .child("Chưa có URL truy cập")
                    .into_any_element(),
            })
            .child({
                let mut info_col = div().flex_1().min_w_0().flex().flex_col().gap(px(8.0));
                if let Some(ep) = selected_ep {
                    info_col = info_col.child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0x93c5fd))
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
                                .border_color(rgb(0x27272a))
                                .bg(rgb(0x111113))
                                .text_xs()
                                .text_color(rgb(0xe4e4e7))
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
                                    rgb_alpha(0x22c55e, 0x66)
                                } else {
                                    rgb(0x3f3f46)
                                })
                                .bg(if is_copied {
                                    rgb_alpha(0x22c55e, 0x22)
                                } else {
                                    rgb(0x27272a)
                                })
                                .hover(|s| s.bg(rgb(0x3f3f46)))
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if is_copied {
                                    rgb(0x4ade80)
                                } else {
                                    rgb(0xf4f4f5)
                                })
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.copy_access_url(copy_url.clone(), cx);
                                }))
                                .child(if is_copied {
                                    "Đã chép liên kết"
                                } else {
                                    "Copy liên kết"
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
                            .text_color(rgb(0xd4d4d8))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.state.remote_access.embed_token_in_qr =
                                    !this.state.remote_access.embed_token_in_qr;
                                cx.notify();
                            }))
                            .child(if embedded { "☑" } else { "☐" })
                            .child("Nhúng mã PIN vào mã QR & link copy"),
                    );
                }
                info_col = info_col.child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x71717a))
                        .child("Mở camera trên iPhone hoặc Android quét mã QR để vào thẳng giao diện Mobile PWA."),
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
                    .border_color(rgb_alpha(0xf59e0b, 0x66))
                    .bg(rgb_alpha(0xf59e0b, 0x1a))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgb(0xfcd34d))
                            .child("Tunnel công khai đang bật nhưng chưa đặt mã PIN. Ai có đường link đều truy cập được."),
                    )
                    .child(
                        div()
                            .id("ra-quick-pin-btn")
                            .flex_shrink_0()
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(rgb(0xd97706))
                            .hover(|s| s.bg(rgb(0xb45309)))
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xffffff))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.quick_generate_and_apply_pin(cx);
                            }))
                            .child("Tạo PIN nhanh"),
                    ),
            );
        }

        let (tunnel_badge, badge_rgb, is_active) = match &self.tunnel_state {
            TunnelState::Stopped => ("Tắt", 0x71717a, false),
            TunnelState::Starting => ("Đang mở...", 0xf59e0b, true),
            TunnelState::Running { .. } => ("Đang chạy", 0x22c55e, true),
            TunnelState::Error { .. } => ("Lỗi", 0xef4444, false),
        };
        let mut tunnel_card = div()
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x18181b))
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
                                            .text_color(rgb(0xf4f4f5))
                                            .child("ngrok HTTPS Tunnel"),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(999.0))
                                            .border_1()
                                            .border_color(rgb_alpha(badge_rgb, 0x66))
                                            .bg(rgb_alpha(badge_rgb, 0x20))
                                            .text_xs()
                                            .text_color(rgb(badge_rgb))
                                            .child(tunnel_badge),
                                    ),
                            )
                            .child(div().text_xs().text_color(rgb(0x71717a)).child(
                                "Truy cập từ điện thoại qua 4G/5G hoặc Wi-Fi ngoài mạng LAN.",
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
                                rgb(0xdc2626)
                            } else {
                                rgb(0x2563eb)
                            })
                            .hover(|s| {
                                s.bg(if is_active {
                                    rgb(0xb91c1c)
                                } else {
                                    rgb(0x1d4ed8)
                                })
                            })
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xffffff))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.toggle_ngrok_tunnel(cx);
                            }))
                            .child(if ra.tunnel_busy {
                                "Đang xử lý..."
                            } else if is_active {
                                "Tắt Tunnel"
                            } else {
                                "Bật Tunnel"
                            }),
                    ),
            );

        if let TunnelState::Error { message } = &self.tunnel_state {
            tunnel_card = tunnel_card.child(
                div()
                    .p(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb_alpha(0xef4444, 0x55))
                    .bg(rgb_alpha(0xef4444, 0x14))
                    .text_xs()
                    .text_color(rgb(0xfca5a5))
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
                .text_color(rgb(0xd4d4d8))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.toggle_auto_start_tunnel(cx);
                }))
                .child(if ra.auto_start_tunnel_draft {
                    "☑"
                } else {
                    "☐"
                })
                .child("Tự bật Tunnel khi mở app"),
        );

        body.child(tunnel_card)
    }

    fn append_settings_tab(
        &self,
        mut body: Stateful<Div>,
        running_port: u16,
        live_configured_port: u16,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ra = &self.state.remote_access;
        let has_pin_draft = !ra.pin_draft.trim().is_empty();

        let pin_card = div()
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x18181b))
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
                            .text_color(rgb(0xf4f4f5))
                            .child("Mã PIN / Access Token (áp dụng nóng)"),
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
                                    .border_color(rgb(0x3f3f46))
                                    .bg(rgb(0x27272a))
                                    .text_xs()
                                    .text_color(rgb(0xd4d4d8))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.state.remote_access.show_pin =
                                            !this.state.remote_access.show_pin;
                                        cx.notify();
                                    }))
                                    .child(if ra.show_pin {
                                        "Ẩn"
                                    } else {
                                        "Hiện / Sửa"
                                    }),
                            )
                            .child(
                                div()
                                    .id("ra-pin-gen-btn")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .border_1()
                                    .border_color(rgb(0x3f3f46))
                                    .bg(rgb(0x27272a))
                                    .text_xs()
                                    .text_color(rgb(0x93c5fd))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        let pin = generate_access_pin();
                                        this.state.remote_access.pin_draft = pin.clone();
                                        this.state.remote_access.show_pin = true;
                                        this.ra_pin_input.update(cx, |input, cx| {
                                            input.restore_text(pin, cx);
                                        });
                                        cx.notify();
                                    }))
                                    .child("Tạo ngẫu nhiên"),
                            )
                            .child(
                                div()
                                    .id("ra-pin-clear-btn")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .border_1()
                                    .border_color(rgb(0x3f3f46))
                                    .bg(rgb(0x27272a))
                                    .text_xs()
                                    .text_color(rgb(0xfca5a5))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.state.remote_access.pin_draft.clear();
                                        this.ra_pin_input.update(cx, |input, cx| {
                                            input.restore_text(String::new(), cx);
                                        });
                                        cx.notify();
                                    }))
                                    .child("Tắt PIN"),
                            ),
                    ),
            )
            .child(if ra.show_pin {
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x111113))
                    .text_xs()
                    .text_color(rgb(0xf4f4f5))
                    .child(self.ra_pin_input.clone())
                    .into_any_element()
            } else {
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(0x27272a))
                    .bg(rgb(0x111113))
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .child(if has_pin_draft {
                        "•••••••• (đang đặt PIN)"
                    } else {
                        "Chưa đặt PIN — Chế độ Mở"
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
                .border_color(rgb(0x27272a))
                .bg(rgb(0x18181b))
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
                                        .text_color(rgb(0xf4f4f5))
                                        .child("Tên máy (Machine Name)"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0x71717a))
                                        .child(format!("nodeId: {derived_node_id}")),
                                ),
                        )
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(rgb(0x3f3f46))
                                .bg(rgb(0x111113))
                                .text_xs()
                                .text_color(rgb(0xf4f4f5))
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
                                .text_color(rgb(0xf4f4f5))
                                .child("Cổng lắng nghe (Port)"),
                        )
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(rgb(0x3f3f46))
                                .bg(rgb(0x111113))
                                .text_xs()
                                .text_color(rgb(0xf4f4f5))
                                .child(self.ra_port_input.clone()),
                        )
                        .child(if port_changed || ra.port_restart_pending {
                            div().text_xs().text_color(rgb(0xfcd34d)).child(format!(
                                "Đang chạy ở cổng {running_port} — cổng mới áp dụng khi mở lại app."
                            ))
                        } else {
                            div()
                                .text_xs()
                                .text_color(rgb(0x71717a))
                                .child(format!("Cổng hiện tại: {running_port}"))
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
                                .text_color(rgb(0xf4f4f5))
                                .child("Thư mục Workspace cho phép (roots)"),
                        )
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(6.0))
                                .min_h(px(58.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(rgb(0x3f3f46))
                                .bg(rgb(0x111113))
                                .text_xs()
                                .text_color(rgb(0xf4f4f5))
                                .child(self.ra_roots_input.clone()),
                        )
                        .child(div().text_xs().text_color(rgb(0x71717a)).child(
                            "Mỗi dòng hoặc phân cách dấu phẩy (để trống = không giới hạn).",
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
                                rgb(0x27272a)
                            } else {
                                rgb(0x2563eb)
                            })
                            .hover(|s| if ra.saving { s } else { s.bg(rgb(0x1d4ed8)) })
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if ra.saving {
                                rgb(0x71717a)
                            } else {
                                rgb(0xffffff)
                            })
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.save_remote_access_settings(cx);
                            }))
                            .child(if ra.saving {
                                "Đang lưu..."
                            } else {
                                "Lưu & Áp dụng"
                            }),
                    ),
                );

        let (hooks_badge, hooks_rgb, is_installed) = match ra.hooks_status.as_ref() {
            Some(st) if st.installed => {
                let port_txt = st
                    .configured_port
                    .map(|p| format!("Đã cài · cổng {p}"))
                    .unwrap_or_else(|| "Đã cài".to_string());
                let color = if ra.hooks_port_mismatch(live_configured_port) {
                    0xf59e0b
                } else {
                    0x22c55e
                };
                (port_txt, color, true)
            }
            Some(_) => ("Chưa cài".to_string(), 0x71717a, false),
            None => ("Đang kiểm tra...".to_string(), 0x71717a, false),
        };
        let port_mismatch = ra.hooks_port_mismatch(live_configured_port);

        let mut hooks_actions = div().flex().flex_row().gap(px(8.0)).child(
            div()
                .id("ra-install-hooks-btn")
                .cursor_pointer()
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .bg(rgb(0x2563eb))
                .hover(|s| s.bg(rgb(0x1d4ed8)))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(0xffffff))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.install_or_update_hooks_from_modal(cx);
                }))
                .child(if ra.hooks_busy {
                    "Đang xử lý..."
                } else if port_mismatch {
                    "Cập nhật sang cổng mới"
                } else if is_installed {
                    "Cập nhật Hooks"
                } else {
                    "Cài Hooks"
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
                    .border_color(rgb_alpha(0xef4444, 0x55))
                    .bg(rgb_alpha(0xef4444, 0x18))
                    .hover(|s| s.bg(rgb_alpha(0xef4444, 0x28)))
                    .text_xs()
                    .text_color(rgb(0xfca5a5))
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.uninstall_hooks_from_modal(cx);
                    }))
                    .child("Gỡ Hooks"),
            );
        }

        let hooks_card = div()
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x18181b))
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
                            .text_color(rgb(0xf4f4f5))
                            .child("Antigravity Hooks (~/.gemini/config/hooks.json)"),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(999.0))
                            .border_1()
                            .border_color(rgb_alpha(hooks_rgb, 0x66))
                            .bg(rgb_alpha(hooks_rgb, 0x20))
                            .text_xs()
                            .text_color(rgb(hooks_rgb))
                            .child(hooks_badge),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x71717a))
                    .child("Chỉ quản lý khóa \"agent-desk\". Khóa \"agent-manager\" và các cấu hình khác luôn được giữ nguyên."),
            )
            .child(hooks_actions);

        body = body.child(pin_card).child(form_card).child(hooks_card);
        body
    }
}
