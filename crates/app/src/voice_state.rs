use std::collections::{HashMap, HashSet, VecDeque};

use agent_desk_core::acp::PendingPermissionInfo;
use agent_desk_core::models::{ChatMessage, Session, SessionStatus};
use agent_desk_core::voice::engine::{SpeechPriority, SttPermissionStatus, SystemVoiceInfo};
use agent_desk_core::voice::sanitizer::{
    build_completion_announcement, build_completion_count_announcement, build_error_announcement,
    build_permission_announcement, sanitize_for_speech,
};
use agent_desk_core::voice::settings::{VoiceAnnounceScope, VoiceSettings, VoiceSettingsPatch};

use crate::split_layout::{SplitLeafTarget, SplitWorkspaceLayout};
use crate::state::{ChatViewMode, WorkspaceState};

const MAX_SEEN_VOICE_KEYS: usize = 250;

/// Active conversation or subagent pane that receives foreground Voice announcements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceTarget {
    Session {
        session_id: String,
    },
    Subagent {
        parent_session_id: String,
        subagent_id: String,
    },
}

impl VoiceTarget {
    pub fn matches_event(&self, session_id: &str, subagent_id: Option<&str>) -> bool {
        match (self, subagent_id) {
            (Self::Session { session_id: active }, None) => active == session_id,
            (
                Self::Subagent {
                    parent_session_id,
                    subagent_id: active_sub,
                },
                Some(sub),
            ) => parent_session_id == session_id && active_sub == sub,
            _ => false,
        }
    }
}

/// Planned TTS utterance produced by pure [`DesktopVoiceState`] transitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSpeech {
    pub text: String,
    pub priority: SpeechPriority,
    pub message_key: Option<String>,
    pub record_as_last: bool,
}

/// Resolves the focused Voice target, honoring split-pane `Subagent` leaves directly.
pub fn resolve_active_voice_target(state: &WorkspaceState) -> Option<VoiceTarget> {
    if matches!(
        state.chat_view_mode,
        ChatViewMode::Diff
            | ChatViewMode::Workflows
            | ChatViewMode::PullRequests
            | ChatViewMode::Extensions
            | ChatViewMode::Features
    ) {
        return None;
    }

    if state.new_session_draft.is_some() {
        return None;
    }

    let scope = state.active_split_scope();
    if let Some(layout) = state.split_workspace.layout_for_scope(&scope)
        && layout.is_split()
        && let Some(focused) = layout.focused_leaf()
    {
        return match &focused.target {
            SplitLeafTarget::Session { session_id } => Some(VoiceTarget::Session {
                session_id: session_id.clone(),
            }),
            SplitLeafTarget::Subagent {
                parent_session_id,
                subagent_id,
            } => Some(VoiceTarget::Subagent {
                parent_session_id: parent_session_id.clone(),
                subagent_id: subagent_id.clone(),
            }),
        };
    }

    match &state.chat_view_mode {
        ChatViewMode::Chat => state
            .selected_session_id
            .as_ref()
            .map(|sid| VoiceTarget::Session {
                session_id: sid.clone(),
            }),
        ChatViewMode::Subagent {
            parent_session_id,
            subagent_id,
        } => Some(VoiceTarget::Subagent {
            parent_session_id: parent_session_id.clone(),
            subagent_id: subagent_id.clone(),
        }),
        ChatViewMode::Diff
        | ChatViewMode::Workflows
        | ChatViewMode::PullRequests
        | ChatViewMode::Extensions
        | ChatViewMode::Features => None,
    }
}

/// Surface that initiated the active desktop STT listening session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VoiceSttOrigin {
    #[default]
    Chat,
    Subagent,
    NewSession,
}

/// Returns whether Column 3 owns rendering the single `VoiceStatusStrip`.
pub fn col3_renders_voice_strip(state: &WorkspaceState) -> bool {
    let is_tool_screen = matches!(
        state.chat_view_mode,
        ChatViewMode::Workflows
            | ChatViewMode::PullRequests
            | ChatViewMode::Extensions
            | ChatViewMode::Features
    );
    let is_split_active = !is_tool_screen
        && state.new_session_draft.is_none()
        && state
            .split_workspace
            .layout_for_scope(&state.active_split_scope())
            .is_some_and(SplitWorkspaceLayout::is_split);
    is_tool_screen || is_split_active || state.new_session_draft.is_some()
}

/// Action plan for Spotlight's `ToggleVoiceListening` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpotlightVoiceTogglePlan {
    StopOrCancel,
    Hint(&'static str),
    Start(VoiceSttOrigin),
}

/// Routes Spotlight voice toggling, stopping cleanly on any screen and guarding non-Chat states.
pub fn plan_spotlight_voice_toggle(
    state: &WorkspaceState,
    is_stt_starting: bool,
) -> SpotlightVoiceTogglePlan {
    if state.voice.listening || is_stt_starting {
        return SpotlightVoiceTogglePlan::StopOrCancel;
    }
    if !state.voice.settings.enabled {
        return SpotlightVoiceTogglePlan::Hint("Enable Voice in Settings to use voice input.");
    }
    if state.new_session_draft.is_some() {
        return SpotlightVoiceTogglePlan::Start(VoiceSttOrigin::NewSession);
    }
    match resolve_active_voice_target(state) {
        Some(VoiceTarget::Subagent { .. }) => {
            SpotlightVoiceTogglePlan::Start(VoiceSttOrigin::Subagent)
        }
        Some(VoiceTarget::Session { .. }) => SpotlightVoiceTogglePlan::Start(VoiceSttOrigin::Chat),
        None => SpotlightVoiceTogglePlan::Hint("Open a chat or subagent to use voice input."),
    }
}

/// Concise English status label for desktop STT capability and TCC permission state.
pub fn stt_status_label(stt_supported: bool, permission: SttPermissionStatus) -> &'static str {
    if !stt_supported {
        return "Not supported";
    }
    match permission {
        SttPermissionStatus::Authorized => "Ready",
        SttPermissionStatus::NotDetermined => "Permission needed",
        SttPermissionStatus::MicDenied => "Microphone denied",
        SttPermissionStatus::SpeechDenied => "Speech recognition denied",
        SttPermissionStatus::Restricted => "Restricted",
        SttPermissionStatus::Unavailable => "Unavailable",
    }
}

/// Actionable English System Settings guidance when STT permission is blocked or unavailable.
pub fn stt_permission_help_text(permission: SttPermissionStatus) -> Option<&'static str> {
    match permission {
        SttPermissionStatus::Authorized | SttPermissionStatus::NotDetermined => None,
        SttPermissionStatus::MicDenied => {
            Some("Open System Settings → Privacy & Security → Microphone and enable Agent Desk.")
        }
        SttPermissionStatus::SpeechDenied => Some(
            "Open System Settings → Privacy & Security → Speech Recognition and enable Agent Desk.",
        ),
        SttPermissionStatus::Restricted => {
            Some("Microphone or Speech Recognition is restricted by macOS policies on this device.")
        }
        SttPermissionStatus::Unavailable => {
            Some("Speech recognition is currently unavailable on this device.")
        }
    }
}

/// Truncates a live interim transcript on UTF-8 character boundaries, keeping the trailing words.
pub fn truncate_interim_transcript(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() || max_chars == 0 {
        return String::new();
    }
    let count = trimmed.chars().count();
    if count <= max_chars {
        return trimmed.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let skip = count.saturating_sub(keep);
    let tail: String = trimmed.chars().skip(skip).collect();
    format!("…{}", tail.trim_start())
}

/// Returns whether the compact Mic control should appear in the Subagent read-only footer.
pub fn should_show_subagent_mic(
    voice_enabled: bool,
    stt_supported: bool,
    subagent_perm_count: usize,
    speaking: bool,
    listening: bool,
) -> bool {
    voice_enabled && stt_supported && (subagent_perm_count == 1 || speaking || listening)
}

/// Visual and click behavior of the compact Mic button inside the composer / subagent footer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceMicButtonState {
    Idle,
    Starting,
    Listening,
    Speaking,
}

/// Resolves the compact Mic button state, giving active capture precedence over TTS playback.
pub fn resolve_voice_mic_button_state(
    is_listening_here: bool,
    is_starting_here: bool,
    is_speaking: bool,
) -> VoiceMicButtonState {
    if is_listening_here {
        VoiceMicButtonState::Listening
    } else if is_starting_here {
        VoiceMicButtonState::Starting
    } else if is_speaking {
        VoiceMicButtonState::Speaking
    } else {
        VoiceMicButtonState::Idle
    }
}

/// Returns `true` when the top voice status strip should be displayed.
/// Speaking (TTS) is merged directly into the composer Mic button so it never shifts layout.
pub fn should_show_voice_status_strip(listening: bool, starting: bool, has_hint: bool) -> bool {
    listening || starting || has_hint
}

/// GPU-free desktop Voice state, deduplication ledger, and speech planner.
#[derive(Debug, Clone)]
pub struct DesktopVoiceState {
    pub settings: VoiceSettings,
    pub available_voices: Vec<SystemVoiceInfo>,
    pub voices_loading: bool,
    pub speaking: bool,
    pub speaking_message_key: Option<String>,
    pub status_hint: Option<String>,
    pub last_announcement: Option<String>,
    pub stt_supported: bool,
    pub stt_permission: SttPermissionStatus,
    pub listening: bool,
    pub listening_generation: u64,
    pub interim_transcript: String,
    pub auto_listen_armed: bool,
    pub auto_listen_speech_id: Option<String>,
    pub auto_listen_timer_seq: u64,
    pub stt_origin: VoiceSttOrigin,
    pub pending_start_origin: Option<VoiceSttOrigin>,
    seen_order: VecDeque<String>,
    seen_set: HashSet<String>,
    prev_session_statuses: HashMap<String, SessionStatus>,
    prev_subagent_statuses: HashMap<String, SessionStatus>,
    prev_permission_ids: HashSet<String>,
    realtime_handled_targets: HashSet<String>,
    realtime_turn_seq: u64,
    initialized: bool,
}

impl Default for DesktopVoiceState {
    fn default() -> Self {
        Self::new(VoiceSettings::default())
    }
}

fn is_active_status(status: SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Running | SessionStatus::WaitingPermission
    )
}

impl DesktopVoiceState {
    pub fn new(settings: VoiceSettings) -> Self {
        Self {
            settings: settings.normalize(),
            available_voices: Vec::new(),
            voices_loading: false,
            speaking: false,
            speaking_message_key: None,
            status_hint: None,
            last_announcement: None,
            stt_supported: false,
            stt_permission: SttPermissionStatus::Unavailable,
            listening: false,
            listening_generation: 0,
            interim_transcript: String::new(),
            auto_listen_armed: false,
            auto_listen_speech_id: None,
            auto_listen_timer_seq: 0,
            stt_origin: VoiceSttOrigin::default(),
            pending_start_origin: None,
            seen_order: VecDeque::new(),
            seen_set: HashSet::new(),
            prev_session_statuses: HashMap::new(),
            prev_subagent_statuses: HashMap::new(),
            prev_permission_ids: HashSet::new(),
            realtime_handled_targets: HashSet::new(),
            realtime_turn_seq: 0,
            initialized: false,
        }
    }

    pub fn apply_settings_patch(&mut self, patch: &VoiceSettingsPatch) {
        self.settings = self.settings.apply_patch(patch);
    }

    pub fn set_available_voices(&mut self, voices: Vec<SystemVoiceInfo>) {
        self.available_voices = voices;
        self.voices_loading = false;
    }

    pub fn set_voices_loading(&mut self, loading: bool) {
        self.voices_loading = loading;
    }

    pub fn set_speaking(&mut self, speaking: bool, message_key: Option<String>) {
        self.speaking = speaking;
        self.speaking_message_key = if speaking { message_key } else { None };
    }

    pub fn set_status_hint(&mut self, hint: Option<String>) {
        self.status_hint = hint.filter(|h| !h.trim().is_empty());
    }

    pub fn remember_announcement(&mut self, text: String) {
        if !text.trim().is_empty() {
            self.last_announcement = Some(text);
        }
    }

    /// Transitions into active listening for `generation`, cancelling any pending auto-listen timer.
    ///
    /// Returns `false` and leaves state untouched if `generation` would regress below
    /// `listening_generation`.
    pub fn begin_listening(&mut self, generation: u64, origin: VoiceSttOrigin) -> bool {
        if generation < self.listening_generation {
            return false;
        }
        self.cancel_pending_auto_listen();
        self.interim_transcript.clear();
        self.pending_start_origin = None;
        self.listening = true;
        self.listening_generation = generation;
        self.stt_origin = origin;
        self.set_speaking(false, None);
        true
    }

    /// Updates `interim_transcript` only when actively listening on the matching `generation`.
    pub fn update_interim(&mut self, generation: u64, text: String) -> bool {
        if self.listening && generation == self.listening_generation {
            self.interim_transcript = text;
            true
        } else {
            false
        }
    }

    /// Ends active listening only when `generation` matches the current listening session.
    pub fn finish_listening(&mut self, generation: u64) -> bool {
        if self.listening && generation == self.listening_generation {
            self.listening = false;
            self.interim_transcript.clear();
            true
        } else {
            false
        }
    }

    /// Arms auto-listen to open the microphone after `speech_id` finishes playing.
    pub fn arm_auto_listen_for_speech(&mut self, speech_id: String) {
        self.auto_listen_armed = true;
        self.auto_listen_speech_id = Some(speech_id);
    }

    /// Consumes the armed auto-listen flag when `speech_id` matches the armed utterance,
    /// returning a new timer token if eligible. Stale/mismatched utterance IDs leave armed state intact.
    pub fn consume_auto_listen_on_tts_finished(
        &mut self,
        speech_id: &str,
        completed: bool,
        voice_enabled: bool,
        stt_supported: bool,
        permission: SttPermissionStatus,
    ) -> Option<u64> {
        if self.auto_listen_speech_id.as_deref() != Some(speech_id) {
            return None;
        }
        let was_armed = self.auto_listen_armed;
        self.auto_listen_armed = false;
        self.auto_listen_speech_id = None;
        self.auto_listen_timer_seq = self.auto_listen_timer_seq.saturating_add(1);
        if was_armed
            && completed
            && voice_enabled
            && stt_supported
            && permission == SttPermissionStatus::Authorized
        {
            Some(self.auto_listen_timer_seq)
        } else {
            None
        }
    }

    /// Advances `auto_listen_timer_seq` to invalidate in-flight timers without clearing
    /// `auto_listen_armed` (which may belong to the TTS utterance that just started).
    pub fn invalidate_auto_listen_timer(&mut self) {
        self.auto_listen_timer_seq = self.auto_listen_timer_seq.saturating_add(1);
    }

    /// Clears `auto_listen_armed` / `auto_listen_speech_id` and advances `auto_listen_timer_seq`.
    pub fn cancel_pending_auto_listen(&mut self) {
        self.auto_listen_armed = false;
        self.auto_listen_speech_id = None;
        self.invalidate_auto_listen_timer();
    }

    /// Validates that a delayed auto-listen timer callback is still current and safe to open the mic.
    pub fn should_auto_listen_after_completion(
        &self,
        seq: u64,
        voice_enabled: bool,
        stt_supported: bool,
        permission: SttPermissionStatus,
        auto_listen_setting: bool,
    ) -> bool {
        seq != 0
            && seq == self.auto_listen_timer_seq
            && voice_enabled
            && stt_supported
            && permission == SttPermissionStatus::Authorized
            && auto_listen_setting
            && !self.listening
            && !self.speaking
    }

    pub fn mark_seen_key(&mut self, key: String) -> bool {
        if self.seen_set.contains(&key) {
            return false;
        }
        self.seen_set.insert(key.clone());
        self.seen_order.push_back(key);
        while self.seen_order.len() > MAX_SEEN_VOICE_KEYS {
            if let Some(oldest) = self.seen_order.pop_front() {
                self.seen_set.remove(&oldest);
            }
        }
        true
    }

    pub fn seed_from_snapshot(
        &mut self,
        sessions: &[Session],
        permissions: &[PendingPermissionInfo],
    ) {
        self.prev_session_statuses.clear();
        self.prev_subagent_statuses.clear();
        for sess in sessions {
            self.prev_session_statuses
                .insert(sess.id.clone(), sess.status);
            for sub in &sess.subagents {
                self.prev_subagent_statuses
                    .insert(format!("{}:{}", sess.id, sub.id), sub.status);
            }
        }
        self.prev_permission_ids.clear();
        for perm in permissions {
            self.prev_permission_ids.insert(perm.id.clone());
        }
        self.realtime_handled_targets.clear();
        self.initialized = true;
    }

    pub fn record_turn_started(&mut self, session_id: &str) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }
        self.realtime_handled_targets.remove(sid);
        self.prev_session_statuses
            .insert(sid.to_string(), SessionStatus::Running);
    }

    pub fn plan_turn_completed_speech(
        &mut self,
        session_id: &str,
        cancelled: bool,
        error: Option<&str>,
        captured_assistant_text: Option<&str>,
        session: Option<&Session>,
        active_target: Option<&VoiceTarget>,
    ) -> Vec<PlannedSpeech> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Vec::new();
        }
        self.realtime_turn_seq = self.realtime_turn_seq.saturating_add(1);
        self.realtime_handled_targets.insert(sid.to_string());

        if cancelled {
            self.prev_session_statuses
                .insert(sid.to_string(), SessionStatus::Idle);
            return Vec::new();
        }

        let project_name = session.map(|s| s.project_name.as_str()).unwrap_or("");
        let is_active = active_target.is_some_and(|t| t.matches_event(sid, None));

        if let Some(err) = error.map(str::trim).filter(|e| !e.is_empty()) {
            self.prev_session_statuses
                .insert(sid.to_string(), SessionStatus::Error);
            if !self.settings.enabled || !self.settings.auto_speak {
                return Vec::new();
            }
            if !is_active && self.settings.announce_scope != VoiceAnnounceScope::AllSessions {
                return Vec::new();
            }
            let key = format!("error:{sid}:rt:{}", self.realtime_turn_seq);
            if !self.mark_seen_key(key) {
                return Vec::new();
            }
            let text = build_error_announcement(err, project_name, self.settings.lang);
            self.remember_announcement(text.clone());
            return vec![PlannedSpeech {
                text,
                priority: SpeechPriority::Normal,
                message_key: None,
                record_as_last: true,
            }];
        }

        self.prev_session_statuses
            .insert(sid.to_string(), SessionStatus::Idle);
        if !self.settings.enabled || !self.settings.auto_speak {
            return Vec::new();
        }

        if is_active {
            let key = format!("rt-completed:{sid}:{}", self.realtime_turn_seq);
            if !self.mark_seen_key(key) {
                return Vec::new();
            }
            let summary = session.map(|s| s.summary.as_str()).unwrap_or("");
            let text = build_completion_announcement(
                project_name,
                summary,
                captured_assistant_text,
                self.settings.lang,
                self.settings.completion_verbosity,
            );
            self.remember_announcement(text.clone());
            return vec![PlannedSpeech {
                text,
                priority: SpeechPriority::Normal,
                message_key: None,
                record_as_last: true,
            }];
        }

        if self.settings.announce_scope == VoiceAnnounceScope::AllSessions {
            let key = format!("bg-rt-completed:{sid}:{}", self.realtime_turn_seq);
            if !self.mark_seen_key(key) {
                return Vec::new();
            }
            let projects = if project_name.trim().is_empty() {
                Vec::new()
            } else {
                vec![project_name.to_string()]
            };
            let text = build_completion_count_announcement(1, self.settings.lang, &projects);
            self.remember_announcement(text.clone());
            return vec![PlannedSpeech {
                text,
                priority: SpeechPriority::Normal,
                message_key: None,
                record_as_last: true,
            }];
        }

        Vec::new()
    }

    pub fn plan_permission_speech(
        &mut self,
        perm: &PendingPermissionInfo,
        project_name: &str,
        is_active: bool,
    ) -> Vec<PlannedSpeech> {
        self.prev_permission_ids.insert(perm.id.clone());
        if !self.settings.enabled || !self.settings.auto_speak {
            return Vec::new();
        }
        if !is_active && self.settings.announce_scope != VoiceAnnounceScope::AllSessions {
            return Vec::new();
        }
        let key = format!("permission:{}:0", perm.id);
        if !self.mark_seen_key(key) {
            return Vec::new();
        }
        let text = build_permission_announcement(perm, 0, project_name, self.settings.lang);
        self.remember_announcement(text.clone());
        vec![PlannedSpeech {
            text,
            priority: SpeechPriority::High,
            message_key: None,
            record_as_last: true,
        }]
    }

    pub fn plan_question_step_speech(
        &mut self,
        perm: &PendingPermissionInfo,
        step_index: usize,
        project_name: &str,
    ) -> Option<PlannedSpeech> {
        if !self.settings.enabled || !self.settings.auto_speak {
            return None;
        }
        let key = format!("permission:{}:{step_index}", perm.id);
        if !self.mark_seen_key(key) {
            return None;
        }
        let text =
            build_permission_announcement(perm, step_index, project_name, self.settings.lang);
        self.remember_announcement(text.clone());
        Some(PlannedSpeech {
            text,
            priority: SpeechPriority::High,
            message_key: None,
            record_as_last: true,
        })
    }

    #[cfg(test)]
    pub fn plan_snapshot_diff_speech(
        &mut self,
        sessions: &[Session],
        permissions: &[PendingPermissionInfo],
        session_errors: &HashMap<String, String>,
        active_target: Option<&VoiceTarget>,
    ) -> Vec<PlannedSpeech> {
        let empty = HashSet::new();
        self.plan_snapshot_diff_speech_with_active_turns(
            sessions,
            permissions,
            session_errors,
            active_target,
            &empty,
        )
    }

    pub fn plan_snapshot_diff_speech_with_active_turns(
        &mut self,
        sessions: &[Session],
        permissions: &[PendingPermissionInfo],
        session_errors: &HashMap<String, String>,
        active_target: Option<&VoiceTarget>,
        active_turn_ids: &HashSet<String>,
    ) -> Vec<PlannedSpeech> {
        if !self.initialized {
            self.seed_from_snapshot(sessions, permissions);
            return Vec::new();
        }

        let mut planned = Vec::new();
        let mut bg_done_count = 0usize;
        let mut bg_done_projects = Vec::new();
        let mut current_sids = HashSet::new();
        let mut current_sub_keys = HashSet::new();

        for sess in sessions {
            current_sids.insert(sess.id.clone());
            let prev = self.prev_session_statuses.get(&sess.id).copied();
            let next = if active_turn_ids.contains(&sess.id) {
                SessionStatus::Running
            } else {
                sess.status
            };

            if self.realtime_handled_targets.contains(&sess.id) {
                if !is_active_status(next) {
                    self.realtime_handled_targets.remove(&sess.id);
                }
                self.prev_session_statuses.insert(sess.id.clone(), next);
            } else {
                if let Some(prev_status) = prev
                    && is_active_status(prev_status)
                    && !is_active_status(next)
                    && self.settings.enabled
                    && self.settings.auto_speak
                {
                    let is_active = active_target.is_some_and(|t| t.matches_event(&sess.id, None));
                    match next {
                        SessionStatus::Error
                            if is_active
                                || self.settings.announce_scope
                                    == VoiceAnnounceScope::AllSessions =>
                        {
                            let err_text = session_errors
                                .get(&sess.id)
                                .map(String::as_str)
                                .unwrap_or(&sess.summary);
                            let key = format!("error:{}:{}", sess.id, sess.updated_at_ms);
                            if self.mark_seen_key(key) {
                                let text = build_error_announcement(
                                    err_text,
                                    &sess.project_name,
                                    self.settings.lang,
                                );
                                self.remember_announcement(text.clone());
                                planned.push(PlannedSpeech {
                                    text,
                                    priority: SpeechPriority::Normal,
                                    message_key: None,
                                    record_as_last: true,
                                });
                            }
                        }
                        SessionStatus::Idle => {
                            if is_active {
                                let key =
                                    format!("snap-completed:{}:{}", sess.id, sess.updated_at_ms);
                                if self.mark_seen_key(key) {
                                    let text = build_completion_announcement(
                                        &sess.project_name,
                                        &sess.summary,
                                        None,
                                        self.settings.lang,
                                        self.settings.completion_verbosity,
                                    );
                                    self.remember_announcement(text.clone());
                                    planned.push(PlannedSpeech {
                                        text,
                                        priority: SpeechPriority::Normal,
                                        message_key: None,
                                        record_as_last: true,
                                    });
                                }
                            } else if self.settings.announce_scope
                                == VoiceAnnounceScope::AllSessions
                            {
                                let key =
                                    format!("bg-completed:{}:{}", sess.id, sess.updated_at_ms);
                                if self.mark_seen_key(key) {
                                    bg_done_count = bg_done_count.saturating_add(1);
                                    if !sess.project_name.trim().is_empty() {
                                        bg_done_projects.push(sess.project_name.clone());
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                self.prev_session_statuses.insert(sess.id.clone(), next);
            }

            for sub in &sess.subagents {
                let sub_key = format!("{}:{}", sess.id, sub.id);
                current_sub_keys.insert(sub_key.clone());
                let prev_sub = self.prev_subagent_statuses.get(&sub_key).copied();
                if let Some(prev_status) = prev_sub
                    && is_active_status(prev_status)
                    && !is_active_status(sub.status)
                    && self.settings.enabled
                    && self.settings.auto_speak
                {
                    let is_active = active_target
                        .is_some_and(|t| t.matches_event(&sess.id, Some(sub.id.as_str())));
                    if sub.status == SessionStatus::Error {
                        if is_active
                            || self.settings.announce_scope == VoiceAnnounceScope::AllSessions
                        {
                            let key = format!("error:{sub_key}:{}", sub.updated_at_ms);
                            if self.mark_seen_key(key) {
                                let text = build_error_announcement(
                                    &sub.name,
                                    &sess.project_name,
                                    self.settings.lang,
                                );
                                self.remember_announcement(text.clone());
                                planned.push(PlannedSpeech {
                                    text,
                                    priority: SpeechPriority::Normal,
                                    message_key: None,
                                    record_as_last: true,
                                });
                            }
                        }
                    } else if sub.status == SessionStatus::Idle {
                        if is_active {
                            let key = format!("snap-completed:{sub_key}:{}", sub.updated_at_ms);
                            if self.mark_seen_key(key) {
                                let text = build_completion_announcement(
                                    &sess.project_name,
                                    &sub.name,
                                    None,
                                    self.settings.lang,
                                    self.settings.completion_verbosity,
                                );
                                self.remember_announcement(text.clone());
                                planned.push(PlannedSpeech {
                                    text,
                                    priority: SpeechPriority::Normal,
                                    message_key: None,
                                    record_as_last: true,
                                });
                            }
                        } else if self.settings.announce_scope == VoiceAnnounceScope::AllSessions {
                            let key = format!("bg-completed:{sub_key}:{}", sub.updated_at_ms);
                            if self.mark_seen_key(key) {
                                bg_done_count = bg_done_count.saturating_add(1);
                                if !sess.project_name.trim().is_empty() {
                                    bg_done_projects.push(sess.project_name.clone());
                                }
                            }
                        }
                    }
                }
                self.prev_subagent_statuses.insert(sub_key, sub.status);
            }
        }

        self.prev_session_statuses
            .retain(|sid, _| current_sids.contains(sid));
        self.realtime_handled_targets
            .retain(|sid| current_sids.contains(sid));
        self.prev_subagent_statuses
            .retain(|key, _| current_sub_keys.contains(key));

        if bg_done_count > 0 {
            let text = build_completion_count_announcement(
                bg_done_count,
                self.settings.lang,
                &bg_done_projects,
            );
            self.remember_announcement(text.clone());
            planned.push(PlannedSpeech {
                text,
                priority: SpeechPriority::Normal,
                message_key: None,
                record_as_last: true,
            });
        }

        let mut current_perm_ids = HashSet::new();
        for perm in permissions {
            current_perm_ids.insert(perm.id.clone());
            if !self.prev_permission_ids.contains(&perm.id) {
                let root_id = perm.effective_session_id();
                let sub_id = perm
                    .parent_session_id
                    .as_deref()
                    .filter(|p| !p.trim().is_empty() && perm.session_id != *p)
                    .map(|_| perm.session_id.as_str());
                let project_name = sessions
                    .iter()
                    .find(|s| s.id == root_id)
                    .map(|s| s.project_name.as_str())
                    .unwrap_or("");
                let is_active = active_target.is_some_and(|t| t.matches_event(root_id, sub_id));
                planned.extend(self.plan_permission_speech(perm, project_name, is_active));
            }
        }
        self.prev_permission_ids = current_perm_ids;

        planned
    }

    pub fn should_cancel_on_target_change(
        &self,
        prev: &Option<VoiceTarget>,
        next: &Option<VoiceTarget>,
    ) -> bool {
        self.settings.announce_scope == VoiceAnnounceScope::ActiveChat && prev != next
    }

    pub fn can_speak_message(&self, msg: &ChatMessage) -> bool {
        if !self.settings.enabled {
            return false;
        }
        if !msg.role.trim().eq_ignore_ascii_case("assistant") {
            return false;
        }
        if msg.content.trim().is_empty() {
            return false;
        }
        !sanitize_for_speech(&msg.content, None, self.settings.lang, false).is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::split_layout::{SplitDirection, SplitLeafTarget};
    use crate::state::{ChatViewMode, WorkspaceState};
    use agent_desk_core::acp::PendingPermissionInfo;
    use agent_desk_core::models::{
        AgentType, ChatMessage, Session, SessionStatus, SubagentInfo, WorkspaceSnapshot,
    };
    use agent_desk_core::questions::AskQuestionItem;
    use agent_desk_core::voice::settings::{
        VoiceAnnounceScope, VoiceCompletionVerbosity, VoiceLang,
    };

    fn make_session(id: &str, status: SessionStatus, updated_at_ms: i64) -> Session {
        Session {
            id: id.to_string(),
            agent_type: AgentType::Antigravity,
            project_name: "agent-desk".to_string(),
            workspace_path: "/tmp/ws".to_string(),
            node_id: "local".to_string(),
            title: "Test".to_string(),
            summary: "Tóm tắt cũ".to_string(),
            status,
            updated_at_ms,
            ..Session::default()
        }
    }

    fn make_perm(id: &str, session_id: &str) -> PendingPermissionInfo {
        PendingPermissionInfo {
            id: id.to_string(),
            session_id: session_id.to_string(),
            tool_name: "run_command".to_string(),
            summary: "cargo test".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 0,
            questions: vec![],
            parent_session_id: None,
            subagent_name: None,
        }
    }

    #[test]
    fn resolve_active_voice_target_single_and_split_subagent() {
        let mut ws = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![make_session("s1", SessionStatus::Idle, 10)],
            ..WorkspaceSnapshot::default()
        });
        assert_eq!(
            resolve_active_voice_target(&ws),
            Some(VoiceTarget::Session {
                session_id: "s1".to_string()
            })
        );

        ws.chat_view_mode = ChatViewMode::Subagent {
            parent_session_id: "s1".to_string(),
            subagent_id: "sub1".to_string(),
        };
        assert_eq!(
            resolve_active_voice_target(&ws),
            Some(VoiceTarget::Subagent {
                parent_session_id: "s1".to_string(),
                subagent_id: "sub1".to_string(),
            })
        );

        ws.chat_view_mode = ChatViewMode::Diff;
        assert_eq!(resolve_active_voice_target(&ws), None);

        // Split workspace focused on a Subagent leaf while chat_view_mode is Chat
        // MUST resolve to VoiceTarget::Subagent, NOT collapse to parent session.
        ws.chat_view_mode = ChatViewMode::Chat;
        let scope = ws.active_split_scope();
        let layout = ws
            .split_workspace
            .ensure_scope_layout(&scope, Some("s1"), 100)
            .unwrap();
        let first_id = layout.focused_leaf().unwrap().id.clone();
        let new_pane = layout
            .split_pane(
                &first_id,
                SplitDirection::Row,
                SplitLeafTarget::Subagent {
                    parent_session_id: "s1".to_string(),
                    subagent_id: "sub-split".to_string(),
                },
            )
            .unwrap();
        assert!(layout.focus_pane(&new_pane));
        assert_eq!(
            resolve_active_voice_target(&ws),
            Some(VoiceTarget::Subagent {
                parent_session_id: "s1".to_string(),
                subagent_id: "sub-split".to_string(),
            })
        );
    }

    #[test]
    fn cancelled_turn_and_completed_turn_suppress_snapshot_duplicate() {
        let settings = VoiceSettings {
            enabled: true,
            completion_verbosity: VoiceCompletionVerbosity::Brief,
            lang: VoiceLang::ViVn,
            ..VoiceSettings::default()
        };
        let mut voice = DesktopVoiceState::new(settings);

        let running = vec![make_session("s1", SessionStatus::Running, 100)];
        voice.seed_from_snapshot(&running, &[]);

        assert!(
            voice
                .plan_turn_completed_speech(
                    "s1",
                    true,
                    None,
                    Some("partial"),
                    Some(&running[0]),
                    Some(&VoiceTarget::Session {
                        session_id: "s1".to_string()
                    }),
                )
                .is_empty()
        );
        let after_cancel = vec![make_session("s1", SessionStatus::Idle, 999)];
        assert!(
            voice
                .plan_snapshot_diff_speech(&after_cancel, &[], &HashMap::new(), None)
                .is_empty()
        );

        voice.record_turn_started("s1");
        let completed = voice.plan_turn_completed_speech(
            "s1",
            false,
            None,
            Some("Đã sửa xong."),
            Some(&running[0]),
            Some(&VoiceTarget::Session {
                session_id: "s1".to_string(),
            }),
        );
        assert_eq!(completed.len(), 1);
        assert!(completed[0].text.contains("Đã sửa xong."));

        let dup_snap = vec![make_session("s1", SessionStatus::Idle, 1500)];
        assert!(
            voice
                .plan_snapshot_diff_speech(
                    &dup_snap,
                    &[],
                    &HashMap::new(),
                    Some(&VoiceTarget::Session {
                        session_id: "s1".to_string()
                    }),
                )
                .is_empty()
        );
    }

    #[test]
    fn snapshot_idle_while_local_turn_is_streaming_does_not_announce_completion() {
        let settings = VoiceSettings {
            enabled: true,
            completion_verbosity: VoiceCompletionVerbosity::Brief,
            lang: VoiceLang::ViVn,
            ..VoiceSettings::default()
        };
        let mut voice = DesktopVoiceState::new(settings);

        let initial = vec![make_session("s1", SessionStatus::Idle, 100)];
        voice.seed_from_snapshot(&initial, &[]);

        // User sends a message -> TurnStarted runs before disk snapshot flips to Running.
        voice.record_turn_started("s1");

        let mut stale_idle = make_session("s1", SessionStatus::Idle, 100);
        stale_idle.summary = "Tin nhắn người dùng vừa gửi".to_string();
        let active_target = VoiceTarget::Session {
            session_id: "s1".to_string(),
        };
        let active_turns = HashSet::from(["s1".to_string()]);

        let planned = voice.plan_snapshot_diff_speech_with_active_turns(
            &[stale_idle.clone()],
            &[],
            &HashMap::new(),
            Some(&active_target),
            &active_turns,
        );
        assert!(
            planned.is_empty(),
            "stale Idle snapshot must not announce completion while local turn is streaming"
        );

        // Once the turn genuinely completes on TurnCompleted, announcement fires once.
        let completed = voice.plan_turn_completed_speech(
            "s1",
            false,
            None,
            Some("Agent đã trả lời xong."),
            Some(&stale_idle),
            Some(&active_target),
        );
        assert_eq!(completed.len(), 1);
        assert!(completed[0].text.contains("Agent đã trả lời xong."));
    }

    #[test]
    fn snapshot_diff_external_completion_and_background_batch() {
        let settings = VoiceSettings {
            enabled: true,
            announce_scope: VoiceAnnounceScope::AllSessions,
            ..VoiceSettings::default()
        };
        let mut voice = DesktopVoiceState::new(settings);

        let mut s1 = make_session("s1", SessionStatus::Running, 100);
        s1.subagents.push(SubagentInfo {
            id: "sub1".to_string(),
            status: SessionStatus::Running,
            ..SubagentInfo::default()
        });
        let s2 = make_session("s2", SessionStatus::Running, 100);
        voice.seed_from_snapshot(&[s1.clone(), s2.clone()], &[]);

        s1.status = SessionStatus::Idle;
        s1.updated_at_ms = 200;
        s1.subagents[0].status = SessionStatus::Idle;
        let mut s2_done = s2;
        s2_done.status = SessionStatus::Idle;
        s2_done.project_name = "other-repo".to_string();
        s2_done.updated_at_ms = 200;

        let active = VoiceTarget::Session {
            session_id: "s1".to_string(),
        };
        let planned = voice.plan_snapshot_diff_speech(
            &[s1.clone(), s2_done.clone()],
            &[],
            &HashMap::new(),
            Some(&active),
        );
        assert_eq!(planned.len(), 2);
        assert!(
            planned
                .iter()
                .any(|p| p.text == "Dự án agent desk đã xong.")
        );
        assert!(
            planned
                .iter()
                .any(|p| p.text == "Dự án agent desk và other repo đã xong.")
        );

        voice.apply_settings_patch(&VoiceSettingsPatch {
            announce_scope: Some(VoiceAnnounceScope::ActiveChat),
            ..VoiceSettingsPatch::default()
        });
        let running = vec![make_session("s2", SessionStatus::Running, 300)];
        voice.seed_from_snapshot(&running, &[]);
        let done = vec![make_session("s2", SessionStatus::Idle, 400)];
        assert!(
            voice
                .plan_snapshot_diff_speech(&done, &[], &HashMap::new(), Some(&active))
                .is_empty()
        );
    }

    #[test]
    fn permission_and_question_step_dedup_and_advance() {
        let settings = VoiceSettings {
            enabled: true,
            ..VoiceSettings::default()
        };
        let mut voice = DesktopVoiceState::new(settings);
        let mut perm = make_perm("q1", "s1");
        perm.tool_name = "ask_question".to_string();
        perm.questions = vec![
            AskQuestionItem {
                question: "Câu 1?".to_string(),
                options: vec!["A".to_string()],
                is_multi_select: false,
            },
            AskQuestionItem {
                question: "Câu 2?".to_string(),
                options: vec!["B".to_string()],
                is_multi_select: false,
            },
        ];

        let first = voice.plan_permission_speech(&perm, "agent-desk", true);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].priority, SpeechPriority::High);
        assert!(first[0].text.contains("Câu 1?"));

        assert!(
            voice
                .plan_permission_speech(&perm, "agent-desk", true)
                .is_empty()
        );

        let step2 = voice.plan_question_step_speech(&perm, 1, "agent-desk");
        assert!(step2.is_some_and(|p| p.text.contains("Câu 2?")));
    }

    #[test]
    fn should_cancel_on_target_change_only_in_active_chat() {
        let settings = VoiceSettings {
            announce_scope: VoiceAnnounceScope::ActiveChat,
            ..VoiceSettings::default()
        };
        let mut voice = DesktopVoiceState::new(settings);
        let t1 = Some(VoiceTarget::Session {
            session_id: "s1".to_string(),
        });
        let t2 = Some(VoiceTarget::Subagent {
            parent_session_id: "s1".to_string(),
            subagent_id: "sub1".to_string(),
        });
        assert!(voice.should_cancel_on_target_change(&t1, &t2));
        assert!(!voice.should_cancel_on_target_change(&t1, &t1));

        voice.apply_settings_patch(&VoiceSettingsPatch {
            announce_scope: Some(VoiceAnnounceScope::AllSessions),
            ..VoiceSettingsPatch::default()
        });
        assert!(!voice.should_cancel_on_target_change(&t1, &t2));
    }

    #[test]
    fn can_speak_message_filters_non_assistant_and_tool_only() {
        let settings = VoiceSettings {
            enabled: true,
            ..VoiceSettings::default()
        };
        let voice = DesktopVoiceState::new(settings);

        let user_msg = ChatMessage {
            role: "user".to_string(),
            content: "hi".to_string(),
            ..ChatMessage::default()
        };
        assert!(!voice.can_speak_message(&user_msg));

        let tool_only = ChatMessage {
            role: "assistant".to_string(),
            content: "".to_string(),
            tool_name: "run_command".to_string(),
            ..ChatMessage::default()
        };
        assert!(!voice.can_speak_message(&tool_only));

        let code_only = ChatMessage {
            role: "assistant".to_string(),
            content: "```rs\nfn x(){}\n```".to_string(),
            ..ChatMessage::default()
        };
        assert!(voice.can_speak_message(&code_only));
    }

    #[test]
    fn voice_state_stt_generation_filtering_and_origin() {
        let mut voice = DesktopVoiceState::default();
        voice.set_speaking(true, Some("m1".to_string()));
        voice.pending_start_origin = Some(VoiceSttOrigin::Subagent);
        voice.arm_auto_listen_for_speech("s-1".to_string());
        let prev_seq = voice.auto_listen_timer_seq;

        assert!(voice.begin_listening(7, VoiceSttOrigin::Subagent));
        assert!(voice.listening);
        assert_eq!(voice.listening_generation, 7);
        assert_eq!(voice.stt_origin, VoiceSttOrigin::Subagent);
        assert!(voice.interim_transcript.is_empty());
        assert!(voice.pending_start_origin.is_none());
        assert!(!voice.auto_listen_armed);
        assert!(voice.auto_listen_speech_id.is_none());
        assert!(voice.auto_listen_timer_seq > prev_seq);
        assert!(!voice.speaking);

        // Stale SttStarted must not regress listening_generation or overwrite origin.
        assert!(!voice.begin_listening(6, VoiceSttOrigin::Chat));
        assert_eq!(voice.listening_generation, 7);
        assert_eq!(voice.stt_origin, VoiceSttOrigin::Subagent);

        assert!(!voice.update_interim(6, "stale".to_string()));
        assert!(voice.interim_transcript.is_empty());
        assert!(voice.update_interim(7, "hello world".to_string()));
        assert_eq!(voice.interim_transcript, "hello world");

        assert!(!voice.finish_listening(6));
        assert!(voice.listening);
        assert_eq!(voice.interim_transcript, "hello world");

        assert!(voice.finish_listening(7));
        assert!(!voice.listening);
        assert!(voice.interim_transcript.is_empty());
        assert!(!voice.finish_listening(7));
        // Finished generation must also reject stale earlier generation.
        assert!(!voice.begin_listening(6, VoiceSttOrigin::Chat));
        assert!(!voice.listening);
        assert_eq!(voice.listening_generation, 7);
    }

    #[test]
    fn voice_state_auto_listen_arm_consume_and_cancel_invalidation() {
        let mut voice = DesktopVoiceState::default();
        // Unarmed consume returns None and leaves timer seq unchanged.
        let seq0 = voice.auto_listen_timer_seq;
        assert_eq!(
            voice.consume_auto_listen_on_tts_finished(
                "u-0",
                true,
                true,
                true,
                SttPermissionStatus::Authorized
            ),
            None
        );
        assert_eq!(voice.auto_listen_timer_seq, seq0);

        // Stale/mismatched utterance ID must NOT consume or clear armed state.
        voice.arm_auto_listen_for_speech("u-2".to_string());
        assert!(voice.auto_listen_armed);
        assert_eq!(voice.auto_listen_speech_id.as_deref(), Some("u-2"));
        assert_eq!(
            voice.consume_auto_listen_on_tts_finished(
                "u-1",
                false,
                true,
                true,
                SttPermissionStatus::Authorized
            ),
            None
        );
        assert!(voice.auto_listen_armed);
        assert_eq!(voice.auto_listen_speech_id.as_deref(), Some("u-2"));
        assert_eq!(voice.auto_listen_timer_seq, seq0);

        // Matching ID + eligible returns Some(new_seq) and clears both fields.
        let token = voice
            .consume_auto_listen_on_tts_finished(
                "u-2",
                true,
                true,
                true,
                SttPermissionStatus::Authorized,
            )
            .expect("expected timer token");
        assert!(!voice.auto_listen_armed);
        assert!(voice.auto_listen_speech_id.is_none());
        assert!(voice.should_auto_listen_after_completion(
            token,
            true,
            true,
            SttPermissionStatus::Authorized,
            true
        ));

        // Guard flags must block auto-listen.
        assert!(!voice.should_auto_listen_after_completion(
            token.saturating_sub(1),
            true,
            true,
            SttPermissionStatus::Authorized,
            true
        ));
        assert!(!voice.should_auto_listen_after_completion(
            0,
            true,
            true,
            SttPermissionStatus::Authorized,
            true
        ));
        assert!(!voice.should_auto_listen_after_completion(
            token,
            false,
            true,
            SttPermissionStatus::Authorized,
            true
        ));
        assert!(!voice.should_auto_listen_after_completion(
            token,
            true,
            false,
            SttPermissionStatus::Authorized,
            true
        ));
        assert!(!voice.should_auto_listen_after_completion(
            token,
            true,
            true,
            SttPermissionStatus::MicDenied,
            true
        ));
        assert!(!voice.should_auto_listen_after_completion(
            token,
            true,
            true,
            SttPermissionStatus::Authorized,
            false
        ));

        voice.set_speaking(true, None);
        assert!(!voice.should_auto_listen_after_completion(
            token,
            true,
            true,
            SttPermissionStatus::Authorized,
            true
        ));
        voice.set_speaking(false, None);

        voice.begin_listening(1, VoiceSttOrigin::Chat);
        assert!(!voice.should_auto_listen_after_completion(
            token,
            true,
            true,
            SttPermissionStatus::Authorized,
            true
        ));
        voice.finish_listening(1);

        // `invalidate_auto_listen_timer` expires in-flight timers while preserving armed state.
        voice.arm_auto_listen_for_speech("u-3".to_string());
        let token_before_speech = voice.auto_listen_timer_seq.saturating_add(1);
        voice.auto_listen_timer_seq = token_before_speech;
        voice.invalidate_auto_listen_timer();
        assert!(voice.auto_listen_armed);
        assert_eq!(voice.auto_listen_speech_id.as_deref(), Some("u-3"));
        assert!(!voice.should_auto_listen_after_completion(
            token_before_speech,
            true,
            true,
            SttPermissionStatus::Authorized,
            true
        ));
        voice.cancel_pending_auto_listen();
        assert!(!voice.auto_listen_armed);
        assert!(voice.auto_listen_speech_id.is_none());

        // Cancel invalidates prior timer token.
        voice.arm_auto_listen_for_speech("u-4".to_string());
        let token2 = voice
            .consume_auto_listen_on_tts_finished(
                "u-4",
                true,
                true,
                true,
                SttPermissionStatus::Authorized,
            )
            .expect("expected second timer token");
        voice.cancel_pending_auto_listen();
        assert!(!voice.auto_listen_armed);
        assert!(voice.auto_listen_speech_id.is_none());
        assert!(!voice.should_auto_listen_after_completion(
            token2,
            true,
            true,
            SttPermissionStatus::Authorized,
            true
        ));

        // Incomplete or unauthorized consume with matching ID clears armed state and returns None.
        voice.arm_auto_listen_for_speech("u-5".to_string());
        assert_eq!(
            voice.consume_auto_listen_on_tts_finished(
                "u-5",
                false,
                true,
                true,
                SttPermissionStatus::Authorized
            ),
            None
        );
        assert!(!voice.auto_listen_armed);
        assert!(voice.auto_listen_speech_id.is_none());

        voice.arm_auto_listen_for_speech("u-6".to_string());
        assert_eq!(
            voice.consume_auto_listen_on_tts_finished(
                "u-6",
                true,
                true,
                true,
                SttPermissionStatus::SpeechDenied
            ),
            None
        );
        assert!(!voice.auto_listen_armed);
        assert!(voice.auto_listen_speech_id.is_none());
    }

    #[test]
    fn voice_state_stt_status_labels_and_help_text_cover_all_statuses() {
        assert_eq!(
            stt_status_label(false, SttPermissionStatus::Authorized),
            "Not supported"
        );
        assert_eq!(
            stt_status_label(true, SttPermissionStatus::Authorized),
            "Ready"
        );
        assert_eq!(
            stt_status_label(true, SttPermissionStatus::NotDetermined),
            "Permission needed"
        );
        assert_eq!(
            stt_status_label(true, SttPermissionStatus::MicDenied),
            "Microphone denied"
        );
        assert_eq!(
            stt_status_label(true, SttPermissionStatus::SpeechDenied),
            "Speech recognition denied"
        );
        assert_eq!(
            stt_status_label(true, SttPermissionStatus::Restricted),
            "Restricted"
        );
        assert_eq!(
            stt_status_label(true, SttPermissionStatus::Unavailable),
            "Unavailable"
        );

        assert!(stt_permission_help_text(SttPermissionStatus::Authorized).is_none());
        assert!(stt_permission_help_text(SttPermissionStatus::NotDetermined).is_none());
        assert!(
            stt_permission_help_text(SttPermissionStatus::MicDenied)
                .is_some_and(|t| t.contains("System Settings") && t.contains("Microphone"))
        );
        assert!(
            stt_permission_help_text(SttPermissionStatus::SpeechDenied)
                .is_some_and(|t| t.contains("System Settings") && t.contains("Speech Recognition"))
        );
        assert!(stt_permission_help_text(SttPermissionStatus::Restricted).is_some());
        assert!(stt_permission_help_text(SttPermissionStatus::Unavailable).is_some());
    }

    #[test]
    fn voice_state_truncates_interim_utf8_and_gates_subagent_mic() {
        assert_eq!(truncate_interim_transcript("   ", 10), "");
        assert_eq!(truncate_interim_transcript("hello", 0), "");
        assert_eq!(truncate_interim_transcript("xin chào", 10), "xin chào");
        let truncated = truncate_interim_transcript("đang nghe câu tiếng Việt rất dài", 12);
        assert!(truncated.starts_with('…'));
        assert!(truncated.chars().count() <= 12);
        assert!(truncated.ends_with("dài"));

        assert!(!should_show_subagent_mic(false, true, 1, false, false));
        assert!(!should_show_subagent_mic(true, false, 1, false, false));
        assert!(!should_show_subagent_mic(true, true, 0, false, false));
        assert!(!should_show_subagent_mic(true, true, 2, false, false));
        assert!(should_show_subagent_mic(true, true, 1, false, false));
        assert!(should_show_subagent_mic(true, true, 0, true, false));
        assert!(should_show_subagent_mic(true, true, 2, false, true));
    }

    #[test]
    fn col3_renders_voice_strip_matches_single_strip_invariant() {
        let mut ws = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![make_session("s1", SessionStatus::Idle, 10)],
            ..WorkspaceSnapshot::default()
        });
        assert!(!col3_renders_voice_strip(&ws));

        ws.chat_view_mode = ChatViewMode::Subagent {
            parent_session_id: "s1".to_string(),
            subagent_id: "sub1".to_string(),
        };
        assert!(!col3_renders_voice_strip(&ws));

        ws.chat_view_mode = ChatViewMode::Workflows;
        assert!(col3_renders_voice_strip(&ws));
        ws.chat_view_mode = ChatViewMode::PullRequests;
        assert!(col3_renders_voice_strip(&ws));
        ws.chat_view_mode = ChatViewMode::Extensions;
        assert!(col3_renders_voice_strip(&ws));
        ws.chat_view_mode = ChatViewMode::Features;
        assert!(col3_renders_voice_strip(&ws));

        ws.chat_view_mode = ChatViewMode::Chat;
        ws.begin_new_session_draft().unwrap();
        assert!(col3_renders_voice_strip(&ws));
        ws.cancel_new_session_draft();
        assert!(!col3_renders_voice_strip(&ws));

        let scope = ws.active_split_scope();
        let layout = ws
            .split_workspace
            .ensure_scope_layout(&scope, Some("s1"), 100)
            .unwrap();
        let first_id = layout.focused_leaf().unwrap().id.clone();
        layout
            .split_pane(
                &first_id,
                SplitDirection::Row,
                SplitLeafTarget::Session {
                    session_id: "s1".to_string(),
                },
            )
            .unwrap();
        assert!(col3_renders_voice_strip(&ws));
    }

    #[test]
    fn plan_spotlight_voice_toggle_routes_and_guards_all_states() {
        let mut ws = WorkspaceState::new(WorkspaceSnapshot {
            sessions: vec![make_session("s1", SessionStatus::Idle, 10)],
            ..WorkspaceSnapshot::default()
        });
        // Disabled voice returns concise hint.
        assert_eq!(
            plan_spotlight_voice_toggle(&ws, false),
            SpotlightVoiceTogglePlan::Hint("Enable Voice in Settings to use voice input.")
        );
        // Active listening or starting stops/cancels even on non-Chat screens with voice disabled.
        ws.chat_view_mode = ChatViewMode::Workflows;
        ws.voice.listening = true;
        assert_eq!(
            plan_spotlight_voice_toggle(&ws, false),
            SpotlightVoiceTogglePlan::StopOrCancel
        );
        ws.voice.listening = false;
        assert_eq!(
            plan_spotlight_voice_toggle(&ws, true),
            SpotlightVoiceTogglePlan::StopOrCancel
        );

        // Enabled voice on non-Chat screen refuses to start listening.
        ws.voice.settings.enabled = true;
        assert_eq!(
            plan_spotlight_voice_toggle(&ws, false),
            SpotlightVoiceTogglePlan::Hint("Open a chat or subagent to use voice input.")
        );
        ws.chat_view_mode = ChatViewMode::Diff;
        assert_eq!(
            plan_spotlight_voice_toggle(&ws, false),
            SpotlightVoiceTogglePlan::Hint("Open a chat or subagent to use voice input.")
        );

        // Chat, Subagent, and NewSession draft route to their respective origins.
        ws.chat_view_mode = ChatViewMode::Chat;
        assert_eq!(
            plan_spotlight_voice_toggle(&ws, false),
            SpotlightVoiceTogglePlan::Start(VoiceSttOrigin::Chat)
        );
        ws.chat_view_mode = ChatViewMode::Subagent {
            parent_session_id: "s1".to_string(),
            subagent_id: "sub1".to_string(),
        };
        assert_eq!(
            plan_spotlight_voice_toggle(&ws, false),
            SpotlightVoiceTogglePlan::Start(VoiceSttOrigin::Subagent)
        );
        ws.begin_new_session_draft().unwrap();
        assert_eq!(
            plan_spotlight_voice_toggle(&ws, false),
            SpotlightVoiceTogglePlan::Start(VoiceSttOrigin::NewSession)
        );
    }

    #[test]
    fn resolve_voice_mic_button_state_prioritizes_listening_starting_speaking() {
        assert_eq!(
            resolve_voice_mic_button_state(false, false, false),
            VoiceMicButtonState::Idle
        );
        assert_eq!(
            resolve_voice_mic_button_state(false, false, true),
            VoiceMicButtonState::Speaking
        );
        assert_eq!(
            resolve_voice_mic_button_state(false, true, true),
            VoiceMicButtonState::Starting
        );
        assert_eq!(
            resolve_voice_mic_button_state(true, true, true),
            VoiceMicButtonState::Listening
        );
    }

    #[test]
    fn should_show_voice_status_strip_excludes_speaking_only() {
        assert!(!should_show_voice_status_strip(false, false, false));
        assert!(should_show_voice_status_strip(true, false, false));
        assert!(should_show_voice_status_strip(false, true, false));
        assert!(should_show_voice_status_strip(false, false, true));
    }
}
