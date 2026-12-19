use serde::{Deserialize, Serialize};

pub const MIN_VOICE_RATE: f32 = 0.8;
pub const MAX_VOICE_RATE: f32 = 1.5;
pub const DEFAULT_VOICE_RATE: f32 = 1.05;
const BASE_MACOS_SAY_WPM: f32 = 175.0;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VoiceLang {
    #[default]
    #[serde(rename = "vi-VN")]
    ViVn,
    #[serde(rename = "en-US")]
    EnUs,
}

impl VoiceLang {
    pub fn as_bcp47(self) -> &'static str {
        match self {
            Self::ViVn => "vi-VN",
            Self::EnUs => "en-US",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceInputMode {
    #[default]
    TapToTalk,
    AutoListen,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceAnnounceScope {
    ActiveChat,
    #[default]
    AllSessions,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceCompletionVerbosity {
    #[default]
    Short,
    Brief,
    Full,
}

fn default_true() -> bool {
    true
}

fn default_rate() -> f32 {
    DEFAULT_VOICE_RATE
}

/// Per-device Voice configuration persisted in `state.db` for Desktop GPUI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VoiceSettings {
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub auto_speak: bool,
    pub completion_verbosity: VoiceCompletionVerbosity,
    pub announce_scope: VoiceAnnounceScope,
    pub input_mode: VoiceInputMode,
    pub auto_send: bool,
    #[serde(default = "default_true")]
    pub voice_commands: bool,
    pub lang: VoiceLang,
    #[serde(rename = "voiceURI")]
    pub voice_uri: String,
    #[serde(default = "default_rate")]
    pub rate: f32,
    #[serde(default = "default_true")]
    pub keep_screen_awake: bool,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_speak: true,
            completion_verbosity: VoiceCompletionVerbosity::Short,
            announce_scope: VoiceAnnounceScope::AllSessions,
            input_mode: VoiceInputMode::TapToTalk,
            auto_send: false,
            voice_commands: true,
            lang: VoiceLang::ViVn,
            voice_uri: String::new(),
            rate: DEFAULT_VOICE_RATE,
            keep_screen_awake: true,
        }
    }
}

/// Partial update payload applied onto [`VoiceSettings`] and normalized.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceSettingsPatch {
    pub enabled: Option<bool>,
    pub auto_speak: Option<bool>,
    pub completion_verbosity: Option<VoiceCompletionVerbosity>,
    pub announce_scope: Option<VoiceAnnounceScope>,
    pub input_mode: Option<VoiceInputMode>,
    pub auto_send: Option<bool>,
    pub voice_commands: Option<bool>,
    pub lang: Option<VoiceLang>,
    #[serde(rename = "voiceURI")]
    pub voice_uri: Option<String>,
    pub rate: Option<f32>,
    pub keep_screen_awake: Option<bool>,
}

fn normalize_rate(rate: f32) -> f32 {
    if !rate.is_finite() {
        return DEFAULT_VOICE_RATE;
    }
    let clamped = rate.clamp(MIN_VOICE_RATE, MAX_VOICE_RATE);
    (clamped * 100.0).round() / 100.0
}

/// Converts normalized voice rate (`0.8..=1.5`) into macOS `/usr/bin/say -r` WPM (`140..=263`).
pub fn rate_to_macos_wpm(rate: f32) -> u16 {
    let normalized = normalize_rate(rate);
    ((BASE_MACOS_SAY_WPM * normalized).round() as i32).clamp(140, 263) as u16
}

impl VoiceSettings {
    /// Clamps and rounds numeric values so persisted or imported settings remain valid.
    pub fn normalize(&self) -> Self {
        Self {
            enabled: self.enabled,
            auto_speak: self.auto_speak,
            completion_verbosity: self.completion_verbosity,
            announce_scope: self.announce_scope,
            input_mode: self.input_mode,
            auto_send: self.auto_send,
            voice_commands: self.voice_commands,
            lang: self.lang,
            voice_uri: self.voice_uri.clone(),
            rate: normalize_rate(self.rate),
            keep_screen_awake: self.keep_screen_awake,
        }
    }

    /// Merges non-`None` patch fields onto `self` and returns a normalized copy.
    pub fn apply_patch(&self, patch: &VoiceSettingsPatch) -> Self {
        let mut next = self.clone();
        if let Some(v) = patch.enabled {
            next.enabled = v;
        }
        if let Some(v) = patch.auto_speak {
            next.auto_speak = v;
        }
        if let Some(v) = patch.completion_verbosity {
            next.completion_verbosity = v;
        }
        if let Some(v) = patch.announce_scope {
            next.announce_scope = v;
        }
        if let Some(v) = patch.input_mode {
            next.input_mode = v;
        }
        if let Some(v) = patch.auto_send {
            next.auto_send = v;
        }
        if let Some(v) = patch.voice_commands {
            next.voice_commands = v;
        }
        if let Some(v) = patch.lang {
            next.lang = v;
        }
        if let Some(v) = &patch.voice_uri {
            next.voice_uri = v.clone();
        }
        if let Some(v) = patch.rate {
            next.rate = v;
        }
        if let Some(v) = patch.keep_screen_awake {
            next.keep_screen_awake = v;
        }
        next.normalize()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_stage5d1_spec() {
        let s = VoiceSettings::default();
        assert!(!s.enabled);
        assert!(s.auto_speak);
        assert_eq!(s.completion_verbosity, VoiceCompletionVerbosity::Short);
        assert_eq!(s.announce_scope, VoiceAnnounceScope::AllSessions);
        assert_eq!(s.input_mode, VoiceInputMode::TapToTalk);
        assert!(!s.auto_send);
        assert!(s.voice_commands);
        assert_eq!(s.lang, VoiceLang::ViVn);
        assert_eq!(s.voice_uri, "");
        assert!((s.rate - 1.05).abs() < f32::EPSILON);
        assert!(s.keep_screen_awake);
    }

    #[test]
    fn normalize_clamps_rounds_and_handles_nan() {
        let low = VoiceSettings {
            rate: 0.1,
            ..VoiceSettings::default()
        }
        .normalize();
        assert!((low.rate - 0.8).abs() < f32::EPSILON);

        let high = VoiceSettings {
            rate: 9.0,
            ..VoiceSettings::default()
        }
        .normalize();
        assert!((high.rate - 1.5).abs() < f32::EPSILON);

        let nan = VoiceSettings {
            rate: f32::NAN,
            ..VoiceSettings::default()
        }
        .normalize();
        assert!((nan.rate - 1.05).abs() < f32::EPSILON);

        let rounded = VoiceSettings {
            rate: 1.126,
            ..VoiceSettings::default()
        }
        .normalize();
        assert!((rounded.rate - 1.13).abs() < 0.0001);
    }

    #[test]
    fn patch_updates_only_supplied_fields_and_normalizes() {
        let base = VoiceSettings::default();
        let patched = base.apply_patch(&VoiceSettingsPatch {
            enabled: Some(true),
            lang: Some(VoiceLang::EnUs),
            rate: Some(2.0),
            voice_uri: Some("Samantha".to_string()),
            ..VoiceSettingsPatch::default()
        });
        assert!(patched.enabled);
        assert_eq!(patched.lang, VoiceLang::EnUs);
        assert!((patched.rate - 1.5).abs() < f32::EPSILON);
        assert_eq!(patched.voice_uri, "Samantha");
        assert!(patched.auto_speak);
        assert_eq!(
            patched.completion_verbosity,
            VoiceCompletionVerbosity::Short
        );
    }

    #[test]
    fn rate_to_macos_wpm_maps_spec_bounds() {
        assert_eq!(rate_to_macos_wpm(0.8), 140);
        assert_eq!(rate_to_macos_wpm(1.05), 184);
        assert_eq!(rate_to_macos_wpm(1.5), 263);
        assert_eq!(rate_to_macos_wpm(f32::NAN), 184);
        assert_eq!(rate_to_macos_wpm(0.1), 140);
        assert_eq!(rate_to_macos_wpm(9.0), 263);
    }

    #[test]
    fn json_round_trip_uses_camel_case_keys() {
        let settings = VoiceSettings {
            enabled: true,
            completion_verbosity: VoiceCompletionVerbosity::Brief,
            announce_scope: VoiceAnnounceScope::ActiveChat,
            input_mode: VoiceInputMode::AutoListen,
            lang: VoiceLang::EnUs,
            voice_uri: "com.apple.voice.compact.en-US.Samantha".to_string(),
            rate: 1.2,
            ..VoiceSettings::default()
        };
        let val = serde_json::to_value(&settings).unwrap();
        assert_eq!(val["autoSpeak"], true);
        assert_eq!(val["completionVerbosity"], "brief");
        assert_eq!(val["announceScope"], "active_chat");
        assert_eq!(val["inputMode"], "auto_listen");
        assert_eq!(val["autoSend"], false);
        assert_eq!(val["voiceCommands"], true);
        assert_eq!(val["lang"], "en-US");
        assert_eq!(val["voiceURI"], "com.apple.voice.compact.en-US.Samantha");
        assert_eq!(val["keepScreenAwake"], true);

        let decoded: VoiceSettings = serde_json::from_value(val).unwrap();
        assert_eq!(decoded, settings);
    }
}
