use std::time::Duration;

use agent_desk_core::acp::PendingPermissionInfo;
use agent_desk_core::questions::parse_ask_question_items_from_json;
use agent_desk_core::voice::engine::{
    SpeechPriority, SpeechRequest, SttPermissionStatus, VoiceRuntimeEvent,
};
use agent_desk_core::voice::sanitizer::test_voice_sample;
use agent_desk_core::voice::settings::{
    VoiceAnnounceScope, VoiceCompletionVerbosity, VoiceInputMode, VoiceLang, VoiceSettingsPatch,
};
use gpui::{Context, Div, FontWeight, SharedString, Stateful, Window, div, prelude::*, px};

use crate::icons::{IconName, icon};
use crate::state::ActiveModal;
use crate::view::AgentDeskView;
use crate::voice_dispatch::{
    DesktopVoiceAction, VoiceDispatchContext, append_transcript_to_prompt,
    plan_voice_transcript_dispatch,
};
use crate::voice_state::{
    PlannedSpeech, VoiceSttOrigin, VoiceTarget, resolve_active_voice_target,
    stt_permission_help_text, stt_status_label, truncate_interim_transcript,
};

fn format_voice_rate(rate: f32) -> String {
    let raw = format!("{rate:.2}");
    let trimmed = raw.strip_suffix('0').unwrap_or(&raw);
    format!("{trimmed}x")
}

fn voice_pill_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    active: bool,
    p: &crate::theme::ThemeTokens,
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
    }

    pub(crate) fn handle_update_voice_settings(
        &mut self,
        patch: VoiceSettingsPatch,
        cx: &mut Context<Self>,
    ) {
        let was_enabled = self.state.voice.settings.enabled;
        let prev_lang = self.state.voice.settings.lang;
        let prev_input_mode = self.state.voice.settings.input_mode;
        self.state.voice.apply_settings_patch(&patch);
        if was_enabled && !self.state.voice.settings.enabled {
            self.voice_runtime.stop_speaking();
            self.state.voice.set_speaking(false, None);
            self.cancel_voice_listening_and_auto_listen(cx);
        } else {
            if prev_input_mode == VoiceInputMode::AutoListen
                && self.state.voice.settings.input_mode != VoiceInputMode::AutoListen
            {
                self.state.voice.cancel_pending_auto_listen();
            }
            if prev_lang != self.state.voice.settings.lang
                && (self.state.voice.listening || self.voice_stt_starting)
            {
                self.cancel_voice_listening_and_auto_listen(cx);
                self.state.voice.set_status_hint(Some(
                    "Voice language changed — press Mic to start listening again.".to_string(),
                ));
            }
        }
        if let Some(store) = &self.settings_store
            && let Err(err) = store.save_voice_settings(&self.state.voice.settings)
        {
            self.state
                .voice
                .set_status_hint(Some(format!("Failed to save Voice settings: {err}")));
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
        // Echo prevention: synchronously cancel active/starting STT and pending auto-listen
        // timers before enqueueing TTS playback.
        let _ = self.cancel_voice_listening_and_auto_listen_inner();
        self.enqueue_voice_text_raw(trimmed.to_string(), priority, message_key);
    }

    fn enqueue_voice_text_raw(
        &mut self,
        trimmed: String,
        priority: SpeechPriority,
        message_key: Option<String>,
    ) -> Option<String> {
        if trimmed.is_empty() {
            return None;
        }
        self.voice_req_seq = self.voice_req_seq.saturating_add(1);
        let id = format!("desktop-voice-{}", self.voice_req_seq);
        self.voice_runtime.enqueue(SpeechRequest {
            id: id.clone(),
            text: trimmed,
            priority,
            message_key,
            lang: self.state.voice.settings.lang,
            voice_id: self.state.voice.settings.voice_uri.clone(),
            rate: self.state.voice.settings.rate,
        });
        Some(id)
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
                .set_status_hint(Some("No Voice notification to replay yet.".to_string()));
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

    pub(crate) fn handle_toggle_voice_listening(
        &mut self,
        origin: VoiceSttOrigin,
        cx: &mut Context<Self>,
    ) {
        if self.state.voice.listening {
            self.handle_stop_voice_listening(false, cx);
            return;
        }
        if self.voice_stt_starting {
            self.cancel_voice_listening_and_auto_listen(cx);
            cx.notify();
            return;
        }
        self.start_voice_listening(origin, cx);
    }

    pub(crate) fn handle_stop_voice_listening(
        &mut self,
        discard_result: bool,
        cx: &mut Context<Self>,
    ) {
        self.state.voice.pending_start_origin = None;
        self.state.voice.cancel_pending_auto_listen();
        if self.voice_stt_starting && discard_result {
            self.voice_stt_cancel_pending = true;
        }
        if discard_result {
            if self.state.voice.listening_generation > 0 {
                self.voice_stt_ended_gen = self
                    .voice_stt_ended_gen
                    .max(self.state.voice.listening_generation);
            }
            self.state.voice.listening = false;
            self.state.voice.interim_transcript.clear();
        }
        self.voice_runtime.stop_listening(discard_result);
        cx.notify();
    }

    /// Synchronously cancels active/starting STT and invalidates any pending `auto_listen` timer.
    /// Returns `true` when listening state changed so UI callers can notify.
    fn cancel_voice_listening_and_auto_listen_inner(&mut self) -> bool {
        self.state.voice.pending_start_origin = None;
        self.state.voice.cancel_pending_auto_listen();
        if self.voice_stt_starting {
            self.voice_stt_cancel_pending = true;
        }
        let was_listening = self.state.voice.listening;
        if was_listening || self.voice_stt_starting {
            if self.state.voice.listening_generation > 0 {
                self.voice_stt_ended_gen = self
                    .voice_stt_ended_gen
                    .max(self.state.voice.listening_generation);
            }
            self.state.voice.listening = false;
            self.state.voice.interim_transcript.clear();
            self.voice_runtime.stop_listening(true);
            return true;
        }
        false
    }

    pub(crate) fn cancel_voice_listening_and_auto_listen(&mut self, cx: &mut Context<Self>) {
        if self.cancel_voice_listening_and_auto_listen_inner() {
            cx.notify();
        }
    }

    pub(crate) fn handle_request_or_recheck_stt_permission(&mut self, cx: &mut Context<Self>) {
        self.state.voice.stt_supported = self.voice_runtime.stt_supported();
        if !self.state.voice.stt_supported {
            self.state.voice.set_status_hint(Some(
                "Native speech recognition is not supported on this device.".to_string(),
            ));
            cx.notify();
            return;
        }
        let status = self.voice_runtime.stt_permission_status();
        self.state.voice.stt_permission = status;
        match status {
            SttPermissionStatus::NotDetermined => {
                self.state.voice.pending_start_origin = None;
                self.state.voice.set_status_hint(Some(
                    "Requesting Microphone and Speech Recognition permissions...".to_string(),
                ));
                self.voice_runtime.request_stt_permissions();
            }
            SttPermissionStatus::Authorized => {
                self.state.voice.set_status_hint(None);
            }
            other => {
                let hint = stt_permission_help_text(other)
                    .unwrap_or_else(|| stt_status_label(true, other));
                self.state.voice.set_status_hint(Some(hint.to_string()));
            }
        }
        cx.notify();
    }

    pub(crate) fn start_voice_listening(&mut self, origin: VoiceSttOrigin, cx: &mut Context<Self>) {
        if !self.state.voice.settings.enabled {
            return;
        }
        let supported = self.voice_runtime.stt_supported();
        self.state.voice.stt_supported = supported;
        if !supported {
            self.state.voice.pending_start_origin = None;
            self.state.voice.set_status_hint(Some(
                "Native speech recognition is not supported on this device.".to_string(),
            ));
            cx.notify();
            return;
        }
        // Guard TCC permission BEFORE calling `start_listening` so failed/unauthorized
        // starts never interrupt active TTS playback.
        let status = self.voice_runtime.stt_permission_status();
        self.state.voice.stt_permission = status;
        match status {
            SttPermissionStatus::Authorized => {}
            SttPermissionStatus::NotDetermined => {
                self.state.voice.pending_start_origin = Some(origin);
                self.state.voice.set_status_hint(Some(
                    "Requesting Microphone and Speech Recognition permissions...".to_string(),
                ));
                self.voice_runtime.request_stt_permissions();
                cx.notify();
                return;
            }
            other => {
                self.state.voice.pending_start_origin = None;
                let hint = stt_permission_help_text(other)
                    .unwrap_or_else(|| stt_status_label(true, other));
                self.state.voice.set_status_hint(Some(hint.to_string()));
                cx.notify();
                return;
            }
        }

        if self.voice_stt_starting || self.state.voice.listening {
            return;
        }

        self.state.voice.pending_start_origin = None;
        self.state.voice.cancel_pending_auto_listen();
        self.state.voice.set_status_hint(None);
        self.state.voice.interim_transcript.clear();
        self.state.voice.stt_origin = origin;
        self.state.voice.set_speaking(false, None);
        self.voice_stt_starting = true;
        self.voice_stt_cancel_pending = false;

        let lang = self.state.voice.settings.lang;
        let runtime = std::sync::Arc::clone(&self.voice_runtime);
        let expected_epoch = runtime.stt_cancel_epoch();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { runtime.start_listening_if_epoch(lang, expected_epoch) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.voice_stt_starting = false;
                let cancelled = view.voice_stt_cancel_pending;
                view.voice_stt_cancel_pending = false;
                match result {
                    Ok(Some(generation)) => {
                        if cancelled || !view.state.voice.settings.enabled {
                            view.voice_stt_ended_gen = view.voice_stt_ended_gen.max(generation);
                            view.state.voice.listening = false;
                            view.state.voice.interim_transcript.clear();
                            view.voice_runtime.stop_listening(true);
                        } else if generation > view.voice_stt_ended_gen {
                            let _ = view.state.voice.begin_listening(generation, origin);
                        }
                    }
                    Ok(None) => {
                        view.state.voice.listening = false;
                        view.state.voice.interim_transcript.clear();
                    }
                    Err(message) => {
                        view.state.voice.listening = false;
                        view.state.voice.interim_transcript.clear();
                        view.state.voice.stt_permission =
                            view.voice_runtime.stt_permission_status();
                        if !cancelled {
                            view.state
                                .voice
                                .set_status_hint(Some(format!("Voice input error: {message}")));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn schedule_auto_listen_timer(&mut self, timer_seq: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let _ = this.update(cx, |view, cx| {
                let origin = if view.state.new_session_draft.is_some() {
                    None
                } else {
                    match resolve_active_voice_target(&view.state) {
                        Some(VoiceTarget::Subagent { .. }) => Some(VoiceSttOrigin::Subagent),
                        Some(VoiceTarget::Session { .. }) => Some(VoiceSttOrigin::Chat),
                        None => None,
                    }
                };
                if !view.voice_stt_starting
                    && let Some(origin) = origin
                    && view.state.voice.should_auto_listen_after_completion(
                        timer_seq,
                        view.state.voice.settings.enabled,
                        view.state.voice.stt_supported,
                        view.state.voice.stt_permission,
                        view.state.voice.settings.input_mode == VoiceInputMode::AutoListen,
                    )
                {
                    view.start_voice_listening(origin, cx);
                }
            });
        })
        .detach();
    }

    fn active_voice_inline_permissions(&self) -> Vec<PendingPermissionInfo> {
        let Some(target) = resolve_active_voice_target(&self.state) else {
            return Vec::new();
        };
        let mut perms: Vec<PendingPermissionInfo> = match target {
            VoiceTarget::Session { session_id } => self
                .state
                .pending_permissions
                .values()
                .filter(|perm| perm.belongs_to_session(&session_id))
                .cloned()
                .collect(),
            VoiceTarget::Subagent { subagent_id, .. } => self
                .state
                .pending_permissions
                .values()
                .filter(|perm| perm.session_id == subagent_id)
                .cloned()
                .collect(),
        };
        perms.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        perms
    }

    fn resolve_question_step_meta(
        &self,
        inline_permissions: &[PendingPermissionInfo],
        perm_id: &str,
    ) -> (usize, usize, bool) {
        let Some(perm) = inline_permissions.iter().find(|p| p.id == perm_id) else {
            return (0, 1, false);
        };
        let questions = if !perm.questions.is_empty() {
            perm.questions.clone()
        } else {
            parse_ask_question_items_from_json(&perm.args_json)
        };
        let total = questions.len().max(1);
        let step_index = self
            .state
            .question_drafts
            .get(perm_id)
            .map_or(0, |d| d.step_index)
            .min(total.saturating_sub(1));
        let is_multi_select = questions.get(step_index).is_some_and(|q| q.is_multi_select);
        (step_index, total, is_multi_select)
    }

    fn enqueue_voice_confirmation(&mut self, confirmation: String, auto_listen_after: bool) {
        let trimmed = confirmation.trim();
        if trimmed.is_empty() {
            return;
        }
        // Cancel active/starting STT and stale auto-listen timers BEFORE arming the
        // confirmation utterance so `auto_listen_armed` is preserved cleanly.
        let _ = self.cancel_voice_listening_and_auto_listen_inner();
        if let Some(speech_id) =
            self.enqueue_voice_text_raw(trimmed.to_string(), SpeechPriority::High, None)
            && auto_listen_after
            && self.state.voice.settings.input_mode == VoiceInputMode::AutoListen
        {
            self.state.voice.arm_auto_listen_for_speech(speech_id);
        }
    }

    fn handle_voice_final_transcript(
        &mut self,
        origin: VoiceSttOrigin,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let is_new_session =
            origin == VoiceSttOrigin::NewSession || self.state.new_session_draft.is_some();
        let allow_dictation = origin != VoiceSttOrigin::Subagent;
        let inline_permissions = if is_new_session {
            Vec::new()
        } else {
            self.active_voice_inline_permissions()
        };
        let actions = {
            let ctx = VoiceDispatchContext {
                settings: &self.state.voice.settings,
                inline_permissions: &inline_permissions,
                question_drafts: &self.state.question_drafts,
                allow_dictation,
                is_new_session,
            };
            plan_voice_transcript_dispatch(&text, &ctx)
        };

        for action in actions {
            match action {
                DesktopVoiceAction::StopSpeaking => {
                    self.handle_stop_voice_speaking(cx);
                }
                DesktopVoiceAction::Replay => {
                    self.handle_replay_voice_announcement(cx);
                }
                DesktopVoiceAction::SetStatusHint(hint) => {
                    self.state.voice.set_status_hint(Some(hint));
                }
                DesktopVoiceAction::DecidePermission {
                    permission_id,
                    allow,
                    confirmation,
                } => {
                    self.handle_permission_decision(&permission_id, allow, cx);
                    self.enqueue_voice_confirmation(confirmation, false);
                }
                DesktopVoiceAction::ToggleQuestionOption {
                    permission_id,
                    option,
                    confirmation,
                    auto_listen_after,
                } => {
                    let (step_index, _total, is_multi_select) =
                        self.resolve_question_step_meta(&inline_permissions, &permission_id);
                    self.handle_toggle_question_option(
                        &permission_id,
                        step_index,
                        &option,
                        is_multi_select,
                        cx,
                    );
                    self.enqueue_voice_confirmation(confirmation, auto_listen_after);
                }
                DesktopVoiceAction::AdvanceQuestionWithOption {
                    permission_id,
                    option,
                    already_selected,
                    confirmation,
                } => {
                    let (step_index, total, is_multi_select) =
                        self.resolve_question_step_meta(&inline_permissions, &permission_id);
                    if !already_selected {
                        self.handle_toggle_question_option(
                            &permission_id,
                            step_index,
                            &option,
                            is_multi_select,
                            cx,
                        );
                    }
                    self.enqueue_voice_confirmation(confirmation, false);
                    self.handle_step_question(&permission_id, 1, total, cx);
                }
                DesktopVoiceAction::SubmitQuestionWithOption {
                    permission_id,
                    option,
                    already_selected,
                    confirmation,
                } => {
                    let (step_index, _total, is_multi_select) =
                        self.resolve_question_step_meta(&inline_permissions, &permission_id);
                    if !already_selected {
                        self.handle_toggle_question_option(
                            &permission_id,
                            step_index,
                            &option,
                            is_multi_select,
                            cx,
                        );
                    }
                    self.enqueue_voice_confirmation(confirmation, false);
                    self.handle_submit_question_answers(&permission_id, cx);
                }
                DesktopVoiceAction::SetQuestionCustomText {
                    permission_id,
                    text: custom_text,
                    confirmation,
                    auto_listen_after,
                } => {
                    let (step_index, _total, _is_multi_select) =
                        self.resolve_question_step_meta(&inline_permissions, &permission_id);
                    self.state
                        .set_question_custom_text(&permission_id, step_index, custom_text);
                    self.active_wizard_perm_id = Some(permission_id);
                    self.synced_wizard_target = None;
                    self.sync_wizard_input_to_active_step(cx);
                    self.enqueue_voice_confirmation(confirmation, auto_listen_after);
                }
                DesktopVoiceAction::AdvanceQuestionWithCustomText {
                    permission_id,
                    text: custom_text,
                    confirmation,
                } => {
                    let (step_index, total, _is_multi_select) =
                        self.resolve_question_step_meta(&inline_permissions, &permission_id);
                    self.state
                        .set_question_custom_text(&permission_id, step_index, custom_text);
                    self.active_wizard_perm_id = Some(permission_id.clone());
                    self.synced_wizard_target = None;
                    self.sync_wizard_input_to_active_step(cx);
                    self.enqueue_voice_confirmation(confirmation, false);
                    self.handle_step_question(&permission_id, 1, total, cx);
                }
                DesktopVoiceAction::SubmitQuestionWithCustomText {
                    permission_id,
                    text: custom_text,
                    confirmation,
                } => {
                    let (step_index, _total, _is_multi_select) =
                        self.resolve_question_step_meta(&inline_permissions, &permission_id);
                    self.state
                        .set_question_custom_text(&permission_id, step_index, custom_text);
                    self.active_wizard_perm_id = Some(permission_id.clone());
                    self.synced_wizard_target = None;
                    self.sync_wizard_input_to_active_step(cx);
                    self.enqueue_voice_confirmation(confirmation, false);
                    self.handle_submit_question_answers(&permission_id, cx);
                }
                DesktopVoiceAction::SubmitQuestion {
                    permission_id,
                    confirmation,
                } => {
                    self.enqueue_voice_confirmation(confirmation, false);
                    self.handle_submit_question_answers(&permission_id, cx);
                }
                DesktopVoiceAction::AdvanceQuestion { permission_id } => {
                    let (_step_index, total, _is_multi_select) =
                        self.resolve_question_step_meta(&inline_permissions, &permission_id);
                    self.handle_step_question(&permission_id, 1, total, cx);
                }
                DesktopVoiceAction::DictatePrompt {
                    text: dictated,
                    auto_send,
                } => {
                    let existing = self.composer.read(cx).content().to_string();
                    let merged = append_transcript_to_prompt(&existing, &dictated);
                    let can_auto_send = auto_send
                        && origin != VoiceSttOrigin::NewSession
                        && self.state.new_session_draft.is_none();
                    if can_auto_send {
                        if !self.state.composer_eligibility().is_editable() {
                            self.composer.update(cx, |composer, cx| {
                                composer.restore_text(merged, cx);
                            });
                            self.sync_composer_state(cx);
                            self.state.voice.set_status_hint(Some(
                                "Cannot send right now in the current session state.".to_string(),
                            ));
                        } else if self.state.workflows.attach.is_some() {
                            self.composer.update(cx, |composer, cx| {
                                composer.restore_text(merged, cx);
                            });
                            self.sync_composer_state(cx);
                            self.state.voice.set_status_hint(Some(
                                "Voice text added to workflow prompt — press Enter to send."
                                    .to_string(),
                            ));
                        } else {
                            self.composer.update(cx, |composer, cx| {
                                composer.restore_text(String::new(), cx);
                            });
                            self.submit_prompt_with_optional_window(merged, None, cx);
                        }
                    } else {
                        self.composer.update(cx, |composer, cx| {
                            composer.restore_text(merged, cx);
                        });
                        self.sync_composer_state(cx);
                    }
                }
            }
        }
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
                self.state.voice.invalidate_auto_listen_timer();
                self.state.voice.set_speaking(true, message_key);
            }
            VoiceRuntimeEvent::SpeechFinished { id, completed } => {
                self.state.voice.set_speaking(false, None);
                if self.state.voice.settings.input_mode == VoiceInputMode::AutoListen {
                    if let Some(timer_seq) = self.state.voice.consume_auto_listen_on_tts_finished(
                        &id,
                        completed,
                        self.state.voice.settings.enabled,
                        self.state.voice.stt_supported,
                        self.state.voice.stt_permission,
                    ) {
                        self.schedule_auto_listen_timer(timer_seq, cx);
                    }
                } else {
                    self.state.voice.cancel_pending_auto_listen();
                }
            }
            VoiceRuntimeEvent::SpeechError { message, .. } => {
                self.state.voice.set_speaking(false, None);
                self.state.voice.cancel_pending_auto_listen();
                self.state
                    .voice
                    .set_status_hint(Some(format!("Voice playback error: {message}")));
            }
            VoiceRuntimeEvent::SttPermission(status) => {
                self.state.voice.stt_permission = status;
                if status == SttPermissionStatus::Authorized {
                    if let Some(origin) = self.state.voice.pending_start_origin.take() {
                        self.state.voice.set_status_hint(None);
                        self.start_voice_listening(origin, cx);
                    } else {
                        self.state.voice.set_status_hint(None);
                    }
                } else if status != SttPermissionStatus::NotDetermined {
                    let had_pending = self.state.voice.pending_start_origin.take().is_some();
                    if had_pending {
                        let hint = stt_permission_help_text(status).unwrap_or_else(|| {
                            stt_status_label(self.state.voice.stt_supported, status)
                        });
                        self.state.voice.set_status_hint(Some(hint.to_string()));
                    }
                }
            }
            VoiceRuntimeEvent::SttStarted { generation } => {
                if generation > self.voice_stt_ended_gen
                    && generation >= self.state.voice.listening_generation
                {
                    let origin = self.state.voice.stt_origin;
                    let _ = self.state.voice.begin_listening(generation, origin);
                }
            }
            VoiceRuntimeEvent::SttInterim { generation, text } => {
                let _ = self.state.voice.update_interim(generation, text);
            }
            VoiceRuntimeEvent::SttFinal { generation, text } => {
                if generation == 0
                    || generation <= self.voice_stt_last_final_gen
                    || generation <= self.voice_stt_ended_gen
                    || generation < self.state.voice.listening_generation
                    || self.voice_stt_cancel_pending
                    || !self.state.voice.settings.enabled
                {
                    return;
                }
                self.voice_stt_last_final_gen = generation;
                self.voice_stt_ended_gen = self.voice_stt_ended_gen.max(generation);
                let origin = self.state.voice.stt_origin;
                if !self.state.voice.finish_listening(generation) && self.voice_stt_starting {
                    self.state.voice.listening = false;
                    self.state.voice.interim_transcript.clear();
                }
                self.handle_voice_final_transcript(origin, text, cx);
            }
            VoiceRuntimeEvent::SttStopped { generation } => {
                if generation >= self.state.voice.listening_generation {
                    self.voice_stt_ended_gen = self.voice_stt_ended_gen.max(generation);
                }
                let _ = self.state.voice.finish_listening(generation);
            }
            VoiceRuntimeEvent::SttError {
                generation,
                message,
            } => {
                let matches_current = generation == 0
                    || generation == self.state.voice.listening_generation
                    || (self.voice_stt_starting && generation > self.voice_stt_ended_gen);
                if matches_current {
                    if generation == 0 {
                        self.state.voice.listening = false;
                        self.state.voice.interim_transcript.clear();
                    } else {
                        self.voice_stt_ended_gen = self.voice_stt_ended_gen.max(generation);
                        if !self.state.voice.finish_listening(generation) && self.voice_stt_starting
                        {
                            self.state.voice.listening = false;
                            self.state.voice.interim_transcript.clear();
                        }
                    }
                    self.state
                        .voice
                        .set_status_hint(Some(format!("Voice input error: {message}")));
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn handle_voice_target_changed(&mut self, cx: &mut Context<Self>) {
        let next = resolve_active_voice_target(&self.state);
        if self.last_voice_target != next {
            self.cancel_voice_listening_and_auto_listen(cx);
        }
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

    pub(crate) fn render_voice_mic_button(
        &self,
        id: impl Into<SharedString>,
        origin: VoiceSttOrigin,
        label: Option<&'static str>,
        size_px: f32,
        p: &'static crate::theme::ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let is_listening_here = self.state.voice.listening && self.state.voice.stt_origin == origin;
        let is_starting_here = self.voice_stt_starting && self.state.voice.stt_origin == origin;
        let mic_state = crate::voice_state::resolve_voice_mic_button_state(
            is_listening_here,
            is_starting_here,
            self.state.voice.speaking,
        );
        let (bg, hover_bg, border, ink, icon_name) = match mic_state {
            crate::voice_state::VoiceMicButtonState::Listening => (
                p.status_negative_surface,
                crate::theme::status_tint_for_hex(0xef4444, 0.24, p),
                p.status_negative_border,
                p.status_negative_ink,
                IconName::Mic,
            ),
            crate::voice_state::VoiceMicButtonState::Starting => (
                p.accent_amber_surface,
                p.accent_amber_hover,
                p.accent_amber_border,
                p.accent_amber_ink,
                IconName::Mic,
            ),
            crate::voice_state::VoiceMicButtonState::Speaking => (
                crate::theme::status_tint_for_hex(0x2563eb, 0.16, p),
                crate::theme::status_tint_for_hex(0x2563eb, 0.26, p),
                crate::theme::status_tint_for_hex(0x3b82f6, 0.45, p),
                crate::theme::status_ink_for_hex(0xbfdbfe, p),
                IconName::Volume2,
            ),
            crate::voice_state::VoiceMicButtonState::Idle => (
                p.bg_raised,
                p.bg_hover,
                p.border_hairline,
                p.text_secondary,
                IconName::Mic,
            ),
        };

        let mut btn = div()
            .id(id.into())
            .h(px(size_px))
            .rounded_full()
            .border_1()
            .border_color(border)
            .bg(bg)
            .hover(move |style| style.bg(hover_bg))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(5.0))
            .flex_shrink_0()
            .on_click(cx.listener(move |this, _event, _window, cx| {
                if this.state.voice.listening {
                    this.handle_stop_voice_listening(false, cx);
                } else if this.voice_stt_starting {
                    this.handle_toggle_voice_listening(origin, cx);
                } else if this.state.voice.speaking {
                    this.handle_stop_voice_speaking(cx);
                } else {
                    this.handle_toggle_voice_listening(origin, cx);
                }
            }))
            .child(icon(icon_name, ink, px(13.0)));

        if let Some(text) = label {
            btn = btn
                .px(px(10.0))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ink)
                .child(match mic_state {
                    crate::voice_state::VoiceMicButtonState::Listening => "Stop",
                    crate::voice_state::VoiceMicButtonState::Starting => "Starting...",
                    crate::voice_state::VoiceMicButtonState::Speaking => "Stop",
                    crate::voice_state::VoiceMicButtonState::Idle => text,
                });
        } else {
            let tip = match mic_state {
                crate::voice_state::VoiceMicButtonState::Listening => "Stop voice listening",
                crate::voice_state::VoiceMicButtonState::Starting => "Starting voice...",
                crate::voice_state::VoiceMicButtonState::Speaking => "Speaking… Click to stop",
                crate::voice_state::VoiceMicButtonState::Idle => "Start voice input",
            };
            btn = crate::ui_kit::with_tooltip(btn.w(px(size_px)), tip, p);
        }

        btn
    }

    pub(crate) fn render_voice_status_strip(
        &self,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let listening = self.state.voice.listening;
        let starting = self.voice_stt_starting;
        let hint = self.state.voice.status_hint.clone();
        if !crate::voice_state::should_show_voice_status_strip(listening, starting, hint.is_some())
        {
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

        if listening || starting {
            let interim = truncate_interim_transcript(&self.state.voice.interim_transcript, 72);
            let mut pill = div()
                .max_w_full()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(999.0))
                .border_1()
                .border_color(if listening {
                    p.status_negative_border
                } else {
                    p.accent_amber_border
                })
                .bg(if listening {
                    p.status_negative_surface
                } else {
                    p.accent_amber_surface
                })
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(icon(
                    IconName::Mic,
                    if listening {
                        p.status_negative_ink
                    } else {
                        p.accent_amber_ink
                    },
                    px(12.0),
                ))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if listening {
                            p.status_negative_ink
                        } else {
                            p.accent_amber_ink
                        })
                        .child(if listening {
                            "Listening..."
                        } else {
                            "Starting mic..."
                        }),
                );

            if !interim.is_empty() {
                pill = pill.child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_xs()
                        .text_color(p.text_primary)
                        .child(interim),
                );
            }

            pill = pill.child(
                voice_pill_button("voice-strip-stop-listen", "Stop", false, p).on_click(
                    cx.listener(|this, _event, _window, cx| {
                        if this.state.voice.listening {
                            this.handle_stop_voice_listening(false, cx);
                        } else {
                            this.cancel_voice_listening_and_auto_listen(cx);
                        }
                    }),
                ),
            );
            bar = bar.child(pill);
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

        if !listening
            && !starting
            && !self.state.voice.speaking
            && self.state.voice.last_announcement.is_some()
        {
            bar = bar.child(
                voice_pill_button("voice-strip-replay", "Replay", false, p).on_click(cx.listener(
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
            .child(if is_this_speaking { "Stop" } else { "Speak" })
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
            voice_pill_button("voice-uri-default", "Default", s.voice_uri.is_empty(), p).on_click(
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

        let content_inner = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(voice_section_label("CHUNG", p))
            .child(voice_setting_row(
                "Voice Mode",
                "Enable to speak agent notifications and show a Read button on assistant messages.",
                div().child(
                    voice_pill_button("voice-modal-enabled", if s.enabled { "On" } else { "Off" }, s.enabled, p)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_toggle_voice_enabled(cx);
                    })),
                ), p))
            .child(voice_setting_row(
                "Speech Language",
                "Choose Vietnamese (vi-VN) or English (en-US) for macOS say.",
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
            .child(voice_section_label("TEXT-TO-SPEECH (TTS — macOS say)", p))
            .child(voice_setting_row(
                "Auto-speak Notifications",
                "Speak when a session finishes, errors, needs approval, or asks a question.",
                div().child(
                    voice_pill_button("voice-auto-speak", if s.auto_speak { "On" } else { "Off" }, s.auto_speak, p)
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
                "Completion Verbosity",
                "Short announcement, brief summary (~160 chars), or full text (~450 chars).",
                div()
                    .flex()
                    .gap(px(4.0))
                    .child(
                        voice_pill_button("voice-verb-short", "Short", s.completion_verbosity == VoiceCompletionVerbosity::Short, p)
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
                        voice_pill_button("voice-verb-brief", "Brief", s.completion_verbosity == VoiceCompletionVerbosity::Brief, p)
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
                        voice_pill_button("voice-verb-full", "Full", s.completion_verbosity == VoiceCompletionVerbosity::Full, p)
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
                "Announcement Scope",
                "Respects the focused pane when using Split Panes.",
                div()
                    .flex()
                    .gap(px(4.0))
                    .child(
                        voice_pill_button("voice-scope-active", "Active Chat", s.announce_scope == VoiceAnnounceScope::ActiveChat, p)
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
                        voice_pill_button("voice-scope-all", "All", s.announce_scope == VoiceAnnounceScope::AllSessions, p)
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
                                    .child("System Voice (macOS say)"),
                            )
                            .child(
                                voice_pill_button("voice-refresh-list", if self.state.voice.voices_loading {
                                        "Loading..."
                                    } else {
                                        "Refresh"
                                    }, false, p)
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.handle_refresh_voice_list(cx);
                                })),
                            ),
                    )
                    .child(voice_chips),
            )
            .child(voice_setting_row(
                "Speech Rate",
                "Range 0.8x to 1.5x (maps to 140–263 WPM in macOS say).",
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
                        voice_pill_button("voice-test-btn", "Preview", false, p).on_click(
                            cx.listener(|this, _event, _window, cx| {
                                this.handle_test_voice(cx);
                            }),
                        ),
                    )
                    .child(
                        voice_pill_button("voice-stop-btn", "Stop", false, p).on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.handle_stop_voice_speaking(cx);
                            },
                        )),
                    ), p))
            .child(voice_section_label("SPEECH INPUT (STT — macOS Speech.framework)", p))
            .child(self.render_voice_tcc_status_box(false, p, cx))
            .child(voice_setting_row(
                "Microphone trigger",
                "Tap to talk opens the mic manually; Auto-listen re-opens after confirmation replies.",
                div()
                    .flex()
                    .gap(px(4.0))
                    .child(
                        voice_pill_button("voice-input-tap", "Tap to talk", s.input_mode == VoiceInputMode::TapToTalk, p)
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
                        voice_pill_button("voice-input-auto", "Auto-listen", s.input_mode == VoiceInputMode::AutoListen, p)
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
                "Auto-send after speaking",
                "Turn off to review and edit the prompt before sending.",
                div().child(
                    voice_pill_button("voice-auto-send", if s.auto_send { "On" } else { "Off" }, s.auto_send, p)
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
                "Voice commands for approvals & answers",
                "Recognize approve, skip, choose 1, recommended, repeat, and stop speaking.",
                div().child(
                    voice_pill_button("voice-commands-toggle", if s.voice_commands { "On" } else { "Off" }, s.voice_commands, p)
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

        let content = div()
            .id("voice-settings-scroll")
            .w_full()
            .flex_1()
            .min_h(px(0.0))
            .max_h(px(520.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.voice_settings_modal_scroll)
            .child(content_inner);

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
                            .child("Voice Settings (Desktop macOS)"),
                    )
                    .child(
                        voice_pill_button("voice-modal-close", "Close", false, p).on_click(
                            cx.listener(|this, _event, window, cx| {
                                this.close_active_modal(window, cx);
                            }),
                        ),
                    ),
            )
            .child(content)
    }

    pub(crate) fn render_voice_tcc_status_box(
        &self,
        settings_tab: bool,
        p: &crate::theme::ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let supported = self.state.voice.stt_supported;
        let permission = self.state.voice.stt_permission;
        let status_label = stt_status_label(supported, permission);
        let help_text = supported
            .then(|| stt_permission_help_text(permission))
            .flatten();

        let (border_color, bg_color, ink_color, badge_icon) = if !supported {
            (
                p.border_hairline,
                p.bg_raised,
                p.text_muted,
                IconName::AlertTriangle,
            )
        } else {
            match permission {
                SttPermissionStatus::Authorized => (
                    p.status_positive_border,
                    p.status_positive_surface,
                    p.status_positive_ink,
                    IconName::CheckCircle,
                ),
                SttPermissionStatus::NotDetermined => (
                    p.accent_amber_border,
                    p.accent_amber_surface,
                    p.accent_amber_ink,
                    IconName::Mic,
                ),
                SttPermissionStatus::MicDenied
                | SttPermissionStatus::SpeechDenied
                | SttPermissionStatus::Restricted
                | SttPermissionStatus::Unavailable => (
                    p.status_negative_border,
                    p.status_negative_surface,
                    p.status_negative_ink,
                    IconName::AlertTriangle,
                ),
            }
        };

        let mut row = div()
            .w_full()
            .px(px(12.0))
            .py(px(10.0))
            .rounded(px(9.0))
            .border_1()
            .border_color(border_color)
            .bg(bg_color)
            .flex()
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
                    .items_start()
                    .gap(px(9.0))
                    .child(icon(badge_icon, ink_color, px(15.0)).flex_shrink_0())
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
                                    .text_color(ink_color)
                                    .child(format!(
                                        "Microphone & Speech Recognition: {status_label}"
                                    )),
                            )
                            .when_some(help_text, |el, help| {
                                el.child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(p.text_secondary)
                                        .child(help),
                                )
                            }),
                    ),
            );

        if supported {
            let btn_id = if settings_tab {
                "s-voice-stt-perm-btn"
            } else {
                "voice-modal-stt-perm-btn"
            };
            let btn_label = if permission == SttPermissionStatus::NotDetermined {
                "Request Permission"
            } else {
                "Recheck"
            };
            row = row.child(
                voice_pill_button(btn_id, btn_label, false, p).on_click(cx.listener(
                    |this, _event, _window, cx| {
                        this.handle_request_or_recheck_stt_permission(cx);
                    },
                )),
            );
        }

        row
    }
}
