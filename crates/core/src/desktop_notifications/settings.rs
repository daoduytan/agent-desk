use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

/// Per-device Tier-2 macOS desktop notification channel settings persisted in `state.db`.
///
/// `enabled` and `sound` govern native macOS banner delivery. The legacy `notify_done`,
/// `notify_error`, and `notify_permission` fields remain deserializable for backward
/// compatibility and migration into [`crate::notifications::NotificationPreferences`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopNotificationSettings {
    /// Tier-2 macOS banner channel master switch.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Tier-2 macOS banner sound toggle.
    #[serde(default = "default_true")]
    pub sound: bool,
    /// Legacy per-event flag retained for migration into `NotificationPreferences`.
    #[serde(default = "default_true")]
    pub notify_done: bool,
    /// Legacy per-event flag retained for migration into `NotificationPreferences`.
    #[serde(default = "default_true")]
    pub notify_error: bool,
    /// Legacy per-event flag retained for migration into `NotificationPreferences`.
    #[serde(default = "default_true")]
    pub notify_permission: bool,
}

impl Default for DesktopNotificationSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            sound: true,
            notify_done: true,
            notify_error: true,
            notify_permission: true,
        }
    }
}

/// Partial update payload applied onto [`DesktopNotificationSettings`].
///
/// `enabled` and `sound` update Tier-2 macOS channel toggles; the legacy per-event
/// fields remain accepted for backward compatibility with existing callers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopNotificationSettingsPatch {
    pub enabled: Option<bool>,
    pub sound: Option<bool>,
    pub notify_done: Option<bool>,
    pub notify_error: Option<bool>,
    pub notify_permission: Option<bool>,
}

impl DesktopNotificationSettings {
    /// Merges non-`None` patch fields onto `self` and returns the updated copy.
    pub fn apply_patch(&self, patch: &DesktopNotificationSettingsPatch) -> Self {
        let mut next = self.clone();
        if let Some(v) = patch.enabled {
            next.enabled = v;
        }
        if let Some(v) = patch.sound {
            next.sound = v;
        }
        if let Some(v) = patch.notify_done {
            next.notify_done = v;
        }
        if let Some(v) = patch.notify_error {
            next.notify_error = v;
        }
        if let Some(v) = patch.notify_permission {
            next.notify_permission = v;
        }
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_notification_settings_defaults_patch_and_serde() {
        let def = DesktopNotificationSettings::default();
        assert!(
            def.enabled
                && def.sound
                && def.notify_done
                && def.notify_error
                && def.notify_permission
        );

        let patched = def.apply_patch(&DesktopNotificationSettingsPatch {
            sound: Some(false),
            notify_error: Some(false),
            ..DesktopNotificationSettingsPatch::default()
        });
        assert!(patched.enabled);
        assert!(!patched.sound);
        assert!(patched.notify_done);
        assert!(!patched.notify_error);
        assert!(patched.notify_permission);

        let decoded: DesktopNotificationSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(decoded, def);
    }

    #[test]
    fn desktop_notification_settings_deserializes_minimal_tier2_and_legacy_json() {
        let minimal: DesktopNotificationSettings =
            serde_json::from_str(r#"{"enabled": true, "sound": false}"#).unwrap();
        assert!(minimal.enabled);
        assert!(!minimal.sound);
        assert!(minimal.notify_done);
        assert!(minimal.notify_error);
        assert!(minimal.notify_permission);

        let legacy: DesktopNotificationSettings = serde_json::from_str(
            r#"{"enabled": false, "sound": true, "notifyDone": false, "notifyError": true, "notifyPermission": false}"#,
        )
        .unwrap();
        assert!(!legacy.enabled);
        assert!(legacy.sound);
        assert!(!legacy.notify_done);
        assert!(legacy.notify_error);
        assert!(!legacy.notify_permission);

        let channel_patched = legacy.apply_patch(&DesktopNotificationSettingsPatch {
            enabled: Some(true),
            sound: Some(false),
            ..DesktopNotificationSettingsPatch::default()
        });
        assert!(channel_patched.enabled);
        assert!(!channel_patched.sound);
        assert!(!channel_patched.notify_done);
        assert!(channel_patched.notify_error);
        assert!(!channel_patched.notify_permission);
    }
}
