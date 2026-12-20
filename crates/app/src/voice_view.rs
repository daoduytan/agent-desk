use agent_desk_core::voice::engine::{SpeechPriority, SpeechRequest, VoiceRuntimeEvent};
use agent_desk_core::voice::sanitizer::test_voice_sample;
use agent_desk_core::voice::settings::{
    VoiceAnnounceScope, VoiceCompletionVerbosity, VoiceInputMode, VoiceLang, VoiceSettingsPatch,
};
use gpui::{Context, Div, FontWeight, SharedString, Stateful, Window, div, prelude::*, px};

use crate::state::ActiveModal;
use crate::view::AgentDeskView;
use crate::voice_state::{PlannedSpeech, resolve_active_voice_target};

fn format_voice_rate(rate: f32) -> String {
    let raw = format!("{rate:.2}");
    let trimmed = raw.strip_suffix('0').unwrap_or(&raw);
    format!("{trimmed}x")
}

fn voice_pill_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    active: bool,
    p: &'static crate::theme::ThemeTokens,
) -> Stateful<Div> {
    let idle_bg = if active {
        gpui::Rgba {
            a: 0.16,
            ..p.accent_primary
        }
    } else {
        p.bg_raised
    };
    let hover_bg = if active {
        gpui::Rgba {
            a: 0.24,
            ..p.accent_primary
        }
    } else {
        p.bg_hover
    };
    div()
        .id(id.into())
        .flex_shrink_0()
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(if active {
            p.accent_primary
        } else {
            p.border_hairline
        })
        .bg(idle_bg)
        .hover(move |style| style.bg(hover_bg))
        .cursor_pointer()
        .text_xs()
        .font_weight(if active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(if active {
            p.text_primary
        } else {
            p.text_secondary
        })
        .child(label.into())
}

fn voice_section_label(text: &'static str, p: &'static crate::theme::ThemeTokens) -> Div {
    div()
        .text_size(px(10.0))
        .font_weight(FontWeight::BOLD)
        .text_color(p.text_muted)
        .child(text)
}

fn voice_setting_row(
    title: &'static str,
    desc: &'static str,
    control: Div,
    p: &'static crate::theme::ThemeTokens,
) -> Div {
    div()
        .w_full()
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(p.border_hairline)
        .bg(p.bg_card)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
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
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child(desc),
                ),
        )
        .child(control)
}

impl AgentDeskView {
    pub(crate) fn open_voice_settings_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.open_modal(ActiveModal::VoiceSettings);
        if self.state.voice.available_voices.is_empty() {
            self.handle_refresh_voice_list(cx);
        }
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn handle_toggle_voice_enabled(&mut self, cx: &mut Context<Self>) {
        let next_enabled = !self.state.voice.settings.enabled;
        self.handle_update_voice_settings(
            VoiceSettingsPatch {
                enabled: Some(next_enabled),
                ..VoiceSettingsPatch::default()
            },
            cx,
        );
        if !next_enabled {
            self.handle_stop_voice_speaking(cx);
        }
    }

    pub(crate) fn handle_update_voice_settings(
        &mut self,
        patch: VoiceSettingsPatch,
        cx: &mut Context<Self>,
    ) {
        let was_enabled = self.state.voice.settings.enabled;
        self.state.voice.apply_settings_patch(&patch);
        if was_enabled && !self.state.voice.settings.enabled {
            self.voice_runtime.stop_speaking();
            self.state.voice.set_speaking(false, None);
        }
        if let Some(store) = &self.settings_store
            && let Err(err) = store.save_voice_settings(&self.state.voice.settings)
        {
            self.state
                .voice
                .set_status_hint(Some(format!("Không thể lưu cài đặt Voice: {err}")));
        }
        cx.notify();
    }

    pub(crate) fn handle_refresh_voice_list(&mut self, cx: &mut Context<Self>) {
        self.state.voice.set_voices_loading(true);
        self.voice_runtime.refresh_voices();
        cx.notify();
    }

    pub(crate) fn dispatch_planned_voice_speech(&mut self, planned: Vec<PlannedSpeech>) {
        for item in planned {
            if item.record_as_last {
                self.state.voice.remember_announcement(item.text.clone());
            }
            self.enqueue_voice_text(item.text, item.priority, item.message_key);
        }
    }

    fn enqueue_voice_text(
        &mut self,
        text: String,
        priority: SpeechPriority,
        message_key: Option<String>,
    ) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        self.voice_req_seq = self.voice_req_seq.saturating_add(1);
        let id = format!("desktop-voice-{}", self.voice_req_seq);
        self.voice_runtime.enqueue(SpeechRequest {
            id,
            text: trimmed.to_string(),
            priority,
            message_key,
            lang: self.state.voice.settings.lang,
            voice_id: self.state.voice.settings.voice_uri.clone(),
            rate: self.state.voice.settings.rate,
        });
    }

    pub(crate) fn handle_speak_message(
        &mut self,
        msg_key: String,
        content: String,
        cx: &mut Context<Self>,
    ) {
        if self.state.voice.speaking
            && self.state.voice.speaking_message_key.as_deref() == Some(msg_key.as_str())
        {
            self.handle_stop_voice_speaking(cx);
            return;
        }
        let sanitized = agent_desk_core::voice::sanitizer::sanitize_for_speech(
            &content,
            None,
            self.state.voice.settings.lang,
            false,
        );
        if sanitized.is_empty() {
            return;
        }
        self.state.voice.remember_announcement(sanitized.clone());
        self.enqueue_voice_text(sanitized, SpeechPriority::High, Some(msg_key));
        cx.notify();
    }

    pub(crate) fn handle_stop_voice_speaking(&mut self, cx: &mut Context<Self>) {
        self.voice_runtime.stop_speaking();
        self.state.voice.set_speaking(false, None);
        cx.notify();
    }

    pub(crate) fn handle_replay_voice_announcement(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self.state.voice.last_announcement.clone() else {
            self.state
                .voice
                .set_status_hint(Some("Chưa có thông báo Voice nào để đọc lại.".to_string()));
            cx.notify();
            return;
        };
        self.enqueue_voice_text(text, SpeechPriority::High, None);
        cx.notify();
    }

    pub(crate) fn handle_test_voice(&mut self, cx: &mut Context<Self>) {
        let sample = test_voice_sample(self.state.voice.settings.lang).to_string();
        self.state.voice.set_status_hint(None);
        self.enqueue_voice_text(sample, SpeechPriority::High, None);
        cx.notify();
    }

    pub(crate) fn handle_voice_runtime_event(
        &mut self,
        event: VoiceRuntimeEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            VoiceRuntimeEvent::VoicesLoaded(voices) => {
                self.state.voice.set_available_voices(voices);
            }
            VoiceRuntimeEvent::SpeechStarted { message_key, .. } => {
                self.state.voice.set_speaking(true, message_key);
            }
            VoiceRuntimeEvent::SpeechFinished { .. } => {
                self.state.voice.set_speaking(false, None);
            }
            VoiceRuntimeEvent::SpeechError { message, .. } => {
                self.state.voice.set_speaking(false, None);
                self.state
                    .voice
                    .set_status_hint(Some(format!("Lỗi đọc Voice: {message}")));
            }
        }
        cx.notify();
    }

    pub(crate) fn handle_voice_target_changed(&mut self, _cx: &mut Context<Self>) {
        let next = resolve_active_voice_target(&self.state);
        if self
            .state
            .voice
            .should_cancel_on_target_change(&self.last_voice_target, &next)
        {
            self.voice_runtime.stop_speaking();
            self.state.voice.set_speaking(false, None);
        }
        self.last_voice_target = next;
    }

    pub(crate) fn render_voice_header_controls(
        &self,
        id_prefix: &'static str,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let enabled = self.state.voice.settings.enabled;
        div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .flex_shrink_0()
            .child(
                voice_pill_button(
                    format!("{id_prefix}-voice-toggle"),
                    if enabled { "Voice: Bật" } else { "Voice" },
                    enabled,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_toggle_voice_enabled(cx);
                })),
            )
            .child(
                voice_pill_button(
                    format!("{id_prefix}-voice-settings"),
                    "⚙",
                    self.state.active_modal == ActiveModal::VoiceSettings,
                    p,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.open_voice_settings_modal(window, cx);
                })),
            )
    }

    pub(crate) fn render_voice_status_strip(
        &self,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let speaking = self.state.voice.speaking;
        let hint = self.state.voice.status_hint.clone();
        if !speaking && hint.is_none() {
            return None;
        }

        let mut bar = div()
            .w_full()
            .flex_shrink_0()
            .px(px(if compact { 12.0 } else { 16.0 }))
            .py(px(6.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0));

        if speaking {
            bar = bar.child(
                div()
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0x3b82f6, 0.400, p))
                    .bg(crate::theme::status_tint_for_hex(0x2563eb, 0.133, p))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(crate::theme::status_ink_for_hex(0xbfdbfe, p))
                            .child("Đang đọc..."),
                    )
                    .child(
                        voice_pill_button("voice-strip-stop", "Dừng đọc", false, p).on_click(
                            cx.listener(|this, _event, _window, cx| {
                                this.handle_stop_voice_speaking(cx);
                            }),
                        ),
                    ),
            );
        }

        if let Some(hint_text) = hint {
            bar = bar.child(
                div()
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0xf59e0b, 0.333, p))
                    .bg(crate::theme::status_tint_for_hex(0xf59e0b, 0.094, p))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_xs()
                            .text_color(crate::theme::status_ink_for_hex(0xfde68a, p))
                            .child(hint_text),
                    )
                    .child(
                        div()
                            .id("voice-strip-dismiss-hint")
                            .cursor_pointer()
                            .text_xs()
                            .text_color(crate::theme::status_ink_for_hex(0xfcd34d, p))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.state.voice.set_status_hint(None);
                                cx.notify();
                            }))
                            .child("×"),
                    ),
            );
        }

        if !speaking && self.state.voice.last_announcement.is_some() {
            bar = bar.child(
                voice_pill_button("voice-strip-replay", "Đọc lại", false, p).on_click(cx.listener(
                    |this, _event, _window, cx| {
                        this.handle_replay_voice_announcement(cx);
                    },
                )),
            );
        }

        Some(bar)
    }

    pub(crate) fn render_message_speak_button(
        &self,
        row_ix: usize,
        msg_key: String,
        content: String,
        view_entity: gpui::Entity<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let is_this_speaking = self.state.voice.speaking
            && self.state.voice.speaking_message_key.as_deref() == Some(msg_key.as_str());
        div()
            .id(SharedString::from(format!("msg-speak-btn-{row_ix}")))
            .px(px(6.0))
            .py(px(1.0))
            .rounded(px(4.0))
            .border_1()
            .border_color(if is_this_speaking {
                crate::theme::status_tint_for_hex(0x3b82f6, 0.400, p)
            } else {
                p.border_strong
            })
            .bg(if is_this_speaking {
                crate::theme::status_tint_for_hex(0x2563eb, 0.133, p)
            } else {
                p.bg_raised
            })
            .hover(|style| style.bg(p.bg_hover))
            .cursor_pointer()
            .text_xs()
            .text_color(if is_this_speaking {
                crate::theme::status_ink_for_hex(0xbfdbfe, p)
            } else {
                p.text_secondary
            })
            .on_click(move |_event, _window, cx| {
                let key = msg_key.clone();
                let text = content.clone();
                view_entity.update(cx, |this, cx| {
                    this.handle_speak_message(key, text, cx);
                });
            })
            .child(if is_this_speaking { "Dừng" } else { "Đọc" })
    }

    pub(crate) fn render_voice_settings_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let s = &self.state.voice.settings;
        let target_prefix = match s.lang {
            VoiceLang::ViVn => "vi",
            VoiceLang::EnUs => "en",
        };
        let mut filtered_voices: Vec<_> = self
            .state
            .voice
            .available_voices
            .iter()
            .filter(|v| v.locale.to_lowercase().starts_with(target_prefix))
            .cloned()
            .collect();
        if filtered_voices.is_empty() {
            filtered_voices = self.state.voice.available_voices.clone();
        }
        filtered_voices.truncate(14);

        let mut voice_chips = div().flex().flex_wrap().gap(px(4.0)).child(
            voice_pill_button("voice-uri-default", "Mặc định", s.voice_uri.is_empty(), p).on_click(
                cx.listener(|this, _event, _window, cx| {
                    this.handle_update_voice_settings(
                        VoiceSettingsPatch {
                            voice_uri: Some(String::new()),
                            ..VoiceSettingsPatch::default()
                        },
                        cx,
                    );
                }),
            ),
        );
        for (idx, v) in filtered_voices.into_iter().enumerate() {
            let vid = v.id.clone();
            let active = s.voice_uri == vid;
            let label = format!("{} ({})", v.name, v.locale);
            voice_chips = voice_chips.child(
                voice_pill_button(format!("voice-uri-{idx}"), label, active, p).on_click(
                    cx.listener(move |this, _event, _window, cx| {
                        this.handle_update_voice_settings(
                            VoiceSettingsPatch {
                                voice_uri: Some(vid.clone()),
                                ..VoiceSettingsPatch::default()
                            },
                            cx,
                        );
                    }),
                ),
            );
        }

        let content = div()
            .id("voice-settings-scroll")
            .w_full()
            .max_h(px(520.0))
            .overflow_y_scroll()
            .track_scroll(&self.voice_settings_modal_scroll)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(voice_section_label("CHUNG", p))
            .child(voice_setting_row(
                "Chế độ Voice",
                "Bật để đọc thông báo agent và hiện nút Đọc trên tin nhắn assistant.",
                div().child(
                    voice_pill_button("voice-modal-enabled", if s.enabled { "Đang bật" } else { "Đang tắt" }, s.enabled, p)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_toggle_voice_enabled(cx);
                    })),
                ), p))
            .child(voice_setting_row(
                "Ngôn ngữ lời đọc",
                "Chọn tiếng Việt (vi-VN) hoặc tiếng Anh (en-US) cho macOS say.",
                div()
                    .flex()
                    .gap(px(4.0))
                    .child(
                        voice_pill_button("voice-lang-vi", "vi-VN", s.lang == VoiceLang::ViVn, p)
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.handle_update_voice_settings(
                                VoiceSettingsPatch {
                                    lang: Some(VoiceLang::ViVn),
                                    voice_uri: Some(String::new()),
                                    ..VoiceSettingsPatch::default()
                                },
                                cx,
                            );
                        })),
                    )
                    .child(
                        voice_pill_button("voice-lang-en", "en-US", s.lang == VoiceLang::EnUs, p)
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.handle_update_voice_settings(
                                VoiceSettingsPatch {
                                    lang: Some(VoiceLang::EnUs),
                                    voice_uri: Some(String::new()),
                                    ..VoiceSettingsPatch::default()
                                },
                                cx,
                            );
                        })),
                    ), p))
            .child(voice_section_label("ĐỌC VĂN BẢN (TTS — macOS say)", p))
            .child(voice_setting_row(
                "Tự động đọc thông báo",
                "Đọc khi phiên xong, lỗi, cần duyệt lệnh hoặc có câu hỏi mới.",
                div().child(
                    voice_pill_button("voice-auto-speak", if s.auto_speak { "Bật" } else { "Tắt" }, s.auto_speak, p)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        let next = !this.state.voice.settings.auto_speak;
                        this.handle_update_voice_settings(
                            VoiceSettingsPatch {
                                auto_speak: Some(next),
                                ..VoiceSettingsPatch::default()
                            },
                            cx,
                        );
                    })),
                ), p))
            .child(voice_setting_row(
                "Mức độ đọc khi hoàn tất",
                "Chỉ báo xong, tóm tắt (~160 ký tự), hoặc đầy đủ (~450 ký tự).",
                div()
                    .flex()
                    .gap(px(4.0))
                    .child(
                        voice_pill_button("voice-verb-short", "Chỉ xong", s.completion_verbosity == VoiceCompletionVerbosity::Short, p)
                        .on_click(cx.listener(|this, _event, _window, cx| {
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
                        voice_pill_button("voice-verb-brief", "Tóm tắt", s.completion_verbosity == VoiceCompletionVerbosity::Brief, p)
                        .on_click(cx.listener(|this, _event, _window, cx| {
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
                        voice_pill_button("voice-verb-full", "Đầy đủ", s.completion_verbosity == VoiceCompletionVerbosity::Full, p)
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.handle_update_voice_settings(
                                VoiceSettingsPatch {
                                    completion_verbosity: Some(VoiceCompletionVerbosity::Full),
                                    ..VoiceSettingsPatch::default()
                                },
                                cx,
                            );
                        })),
                    ), p))
            .child(voice_setting_row(
                "Phạm vi thông báo",
                "Tôn trọng pane đang focus khi chia Split Panes.",
                div()
                    .flex()
                    .gap(px(4.0))
                    .child(
                        voice_pill_button("voice-scope-active", "Phiên mở", s.announce_scope == VoiceAnnounceScope::ActiveChat, p)
                        .on_click(cx.listener(|this, _event, _window, cx| {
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
                        voice_pill_button("voice-scope-all", "Tất cả", s.announce_scope == VoiceAnnounceScope::AllSessions, p)
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.handle_update_voice_settings(
                                VoiceSettingsPatch {
                                    announce_scope: Some(VoiceAnnounceScope::AllSessions),
                                    ..VoiceSettingsPatch::default()
                                },
                                cx,
                            );
                        })),
                    ), p))
            .child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("Giọng đọc hệ thống (macOS say)"),
                            )
                            .child(
                                voice_pill_button("voice-refresh-list", if self.state.voice.voices_loading {
                                        "Đang tải..."
                                    } else {
                                        "Làm mới"
                                    }, false, p)
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.handle_refresh_voice_list(cx);
                                })),
                            ),
                    )
                    .child(voice_chips),
            )
            .child(voice_setting_row(
                "Tốc độ đọc",
                "Khoảng 0.8x đến 1.5x (tương ứng 140–263 WPM của macOS say).",
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        voice_pill_button("voice-rate-down", "-", false, p).on_click(cx.listener(
                            |this, _event, _window, cx| {
                                let next = (this.state.voice.settings.rate - 0.05).max(0.8);
                                this.handle_update_voice_settings(
                                    VoiceSettingsPatch {
                                        rate: Some(next),
                                        ..VoiceSettingsPatch::default()
                                    },
                                    cx,
                                );
                            },
                        )),
                    )
                    .child(
                        div()
                            .min_w(px(42.0))
                            .text_xs()
                            .text_color(p.text_primary)
                            .child(format_voice_rate(s.rate)),
                    )
                    .child(
                        voice_pill_button("voice-rate-up", "+", false, p).on_click(cx.listener(
                            |this, _event, _window, cx| {
                                let next = (this.state.voice.settings.rate + 0.05).min(1.5);
                                this.handle_update_voice_settings(
                                    VoiceSettingsPatch {
                                        rate: Some(next),
                                        ..VoiceSettingsPatch::default()
                                    },
                                    cx,
                                );
                            },
                        )),
                    )
                    .child(
                        voice_pill_button("voice-test-btn", "Nghe thử", false, p).on_click(
                            cx.listener(|this, _event, _window, cx| {
                                this.handle_test_voice(cx);
                            }),
                        ),
                    )
                    .child(
                        voice_pill_button("voice-stop-btn", "Dừng", false, p).on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.handle_stop_voice_speaking(cx);
                            },
                        )),
                    ), p))
            .child(voice_section_label("NHẬP GIỌNG NÓI (STT — Nhịp 5D-2)", p))
            .child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0xf59e0b, 0.267, p))
                    .bg(crate::theme::status_tint_for_hex(0xf59e0b, 0.078, p))
                    .text_size(px(11.0))
                    .text_color(crate::theme::status_ink_for_hex(0xfde68a, p))
                    .child("Micro native (macOS Speech.framework) sẽ được kích hoạt ở nhịp 5D-2. Hiện tại bạn có thể dùng macOS Dictation (nhấn Fn × 2) để đọc trực tiếp vào khung nhập prompt, hoặc dùng đầy đủ 2 chiều trên Mobile PWA."),
            )
            .child(voice_setting_row(
                "Cách bật micro (lưu sẵn)",
                "Cấu hình sẵn cho nhịp 5D-2.",
                div()
                    .flex()
                    .gap(px(4.0))
                    .child(
                        voice_pill_button("voice-input-tap", "Chạm nói", s.input_mode == VoiceInputMode::TapToTalk, p)
                        .on_click(cx.listener(|this, _event, _window, cx| {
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
                        voice_pill_button("voice-input-auto", "Tự nghe", s.input_mode == VoiceInputMode::AutoListen, p)
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.handle_update_voice_settings(
                                VoiceSettingsPatch {
                                    input_mode: Some(VoiceInputMode::AutoListen),
                                    ..VoiceSettingsPatch::default()
                                },
                                cx,
                            );
                        })),
                    ), p))
            .child(voice_setting_row(
                "Tự gửi sau khi nói (lưu sẵn)",
                "Tự gửi prompt khi bật STT native ở nhịp 5D-2.",
                div().child(
                    voice_pill_button("voice-auto-send", if s.auto_send { "Bật" } else { "Tắt" }, s.auto_send, p)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        let next = !this.state.voice.settings.auto_send;
                        this.handle_update_voice_settings(
                            VoiceSettingsPatch {
                                auto_send: Some(next),
                                ..VoiceSettingsPatch::default()
                            },
                            cx,
                        );
                    })),
                ), p))
            .child(voice_setting_row(
                "Lệnh thoại duyệt & trả lời (lưu sẵn)",
                "Hỗ trợ duyệt/bỏ qua/chọn phương án khi bật STT native ở nhịp 5D-2.",
                div().child(
                    voice_pill_button("voice-commands-toggle", if s.voice_commands { "Bật" } else { "Tắt" }, s.voice_commands, p)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        let next = !this.state.voice.settings.voice_commands;
                        this.handle_update_voice_settings(
                            VoiceSettingsPatch {
                                voice_commands: Some(next),
                                ..VoiceSettingsPatch::default()
                            },
                            cx,
                        );
                    })),
                ), p));

        div()
            .id("voice-settings-modal")
            .w(px(620.0))
            .max_w_full()
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_card)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Cài đặt Voice (Desktop macOS)"),
                    )
                    .child(
                        voice_pill_button("voice-modal-close", "Đóng", false, p).on_click(
                            cx.listener(|this, _event, window, cx| {
                                this.close_active_modal(window, cx);
                            }),
                        ),
                    ),
            )
            .child(content)
    }
}
