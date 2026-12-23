use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

/// Per-device macOS desktop notification preferences persisted in `state.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DesktopNotificationSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub sound: bool,
    #[serde(default = "default_true")]
    pub notify_done: bool,
    #[serde(default = "default_true")]
    pub notify_error: bool,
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
}
