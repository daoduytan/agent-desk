use serde::{Deserialize, Serialize};

use crate::desktop_notifications::settings::DesktopNotificationSettings;

use super::models::{NotificationCategory, NotificationKind};

fn default_true() -> bool {
    true
}

/// Tier-1 notification preferences controlling which events are recorded and delivered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NotificationPreferences {
    /// Master switch for all notifications across categories.
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub session_done: bool,
    #[serde(default = "default_true")]
    pub session_error: bool,
    #[serde(default = "default_true")]
    pub session_permission: bool,
    #[serde(default = "default_true")]
    pub git_new_pr: bool,
    #[serde(default = "default_true")]
    pub workflow_checkpoint: bool,
    #[serde(default = "default_true")]
    pub workflow_status: bool,
    #[serde(default = "default_true")]
    pub automation_status: bool,
    #[serde(default = "default_true")]
    pub app_update: bool,
}

impl Default for NotificationPreferences {
    fn default() -> Self {
        Self {
            enabled: true,
            session_done: true,
            session_error: true,
            session_permission: true,
            git_new_pr: true,
            workflow_checkpoint: true,
            workflow_status: true,
            automation_status: true,
            app_update: true,
        }
    }
}

/// Partial update payload applied onto [`NotificationPreferences`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NotificationPreferencesPatch {
    pub enabled: Option<bool>,
    pub session_done: Option<bool>,
    pub session_error: Option<bool>,
    pub session_permission: Option<bool>,
    pub git_new_pr: Option<bool>,
    pub workflow_checkpoint: Option<bool>,
    pub workflow_status: Option<bool>,
    pub automation_status: Option<bool>,
    pub app_update: Option<bool>,
}

impl NotificationPreferencesPatch {
    /// Builds a patch toggling a single [`NotificationKind`].
    pub fn for_kind(kind: NotificationKind, enabled: bool) -> Self {
        let mut patch = Self::default();
        match kind {
            NotificationKind::SessionDone => patch.session_done = Some(enabled),
            NotificationKind::SessionError => patch.session_error = Some(enabled),
            NotificationKind::SessionPermission => patch.session_permission = Some(enabled),
            NotificationKind::GitNewPr => patch.git_new_pr = Some(enabled),
            NotificationKind::WorkflowCheckpoint => patch.workflow_checkpoint = Some(enabled),
            NotificationKind::WorkflowStatus => patch.workflow_status = Some(enabled),
            NotificationKind::AutomationStatus => patch.automation_status = Some(enabled),
            NotificationKind::AppUpdate => patch.app_update = Some(enabled),
        }
        patch
    }

    /// Builds a patch toggling every [`NotificationKind`] within `category`.
    pub fn for_category(category: NotificationCategory, enabled: bool) -> Self {
        let mut patch = Self::default();
        for kind in category.kinds() {
            match kind {
                NotificationKind::SessionDone => patch.session_done = Some(enabled),
                NotificationKind::SessionError => patch.session_error = Some(enabled),
                NotificationKind::SessionPermission => patch.session_permission = Some(enabled),
                NotificationKind::GitNewPr => patch.git_new_pr = Some(enabled),
                NotificationKind::WorkflowCheckpoint => patch.workflow_checkpoint = Some(enabled),
                NotificationKind::WorkflowStatus => patch.workflow_status = Some(enabled),
                NotificationKind::AutomationStatus => patch.automation_status = Some(enabled),
                NotificationKind::AppUpdate => patch.app_update = Some(enabled),
            }
        }
        patch
    }

    /// Returns `true` when no fields are set in this patch.
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.session_done.is_none()
            && self.session_error.is_none()
            && self.session_permission.is_none()
            && self.git_new_pr.is_none()
            && self.workflow_checkpoint.is_none()
            && self.workflow_status.is_none()
            && self.automation_status.is_none()
            && self.app_update.is_none()
    }
}

impl NotificationPreferences {
    /// Returns the stored per-event flag independent of the master `enabled` toggle.
    pub fn kind_enabled(&self, kind: NotificationKind) -> bool {
        match kind {
            NotificationKind::SessionDone => self.session_done,
            NotificationKind::SessionError => self.session_error,
            NotificationKind::SessionPermission => self.session_permission,
            NotificationKind::GitNewPr => self.git_new_pr,
            NotificationKind::WorkflowCheckpoint => self.workflow_checkpoint,
            NotificationKind::WorkflowStatus => self.workflow_status,
            NotificationKind::AutomationStatus => self.automation_status,
            NotificationKind::AppUpdate => self.app_update,
        }
    }

    /// Returns `false` when master `enabled` is `false`; otherwise returns the per-event toggle.
    pub fn allows_kind(&self, kind: NotificationKind) -> bool {
        self.enabled && self.kind_enabled(kind)
    }

    /// Returns `true` when at least one kind in `category` has its per-event toggle enabled.
    pub fn any_kind_enabled_in_category(&self, category: NotificationCategory) -> bool {
        category.kinds().iter().any(|&kind| self.kind_enabled(kind))
    }

    /// Returns `true` when every kind in `category` has its per-event toggle enabled.
    pub fn all_kinds_enabled_in_category(&self, category: NotificationCategory) -> bool {
        category.kinds().iter().all(|&kind| self.kind_enabled(kind))
    }

    /// Returns `true` when master `enabled` is `true` and at least one kind in `category` is enabled.
    pub fn allows_category(&self, category: NotificationCategory) -> bool {
        self.enabled && self.any_kind_enabled_in_category(category)
    }

    /// Merges non-`None` patch fields onto `self` and returns the updated copy.
    pub fn apply_patch(&self, patch: &NotificationPreferencesPatch) -> Self {
        let mut next = self.clone();
        if let Some(v) = patch.enabled {
            next.enabled = v;
        }
        if let Some(v) = patch.session_done {
            next.session_done = v;
        }
        if let Some(v) = patch.session_error {
            next.session_error = v;
        }
        if let Some(v) = patch.session_permission {
            next.session_permission = v;
        }
        if let Some(v) = patch.git_new_pr {
            next.git_new_pr = v;
        }
        if let Some(v) = patch.workflow_checkpoint {
            next.workflow_checkpoint = v;
        }
        if let Some(v) = patch.workflow_status {
            next.workflow_status = v;
        }
        if let Some(v) = patch.automation_status {
            next.automation_status = v;
        }
        if let Some(v) = patch.app_update {
            next.app_update = v;
        }
        next
    }

    /// Migrates legacy per-event flags from [`DesktopNotificationSettings`].
    ///
    /// Keeps Tier-1 `enabled` as `true` because `legacy.enabled` is retained as the Tier-2
    /// macOS banner channel toggle rather than the global Notification Center master switch.
    pub fn from_legacy_desktop_settings(legacy: &DesktopNotificationSettings) -> Self {
        Self {
            enabled: true,
            session_done: legacy.notify_done,
            session_error: legacy.notify_error,
            session_permission: legacy.notify_permission,
            git_new_pr: true,
            workflow_checkpoint: true,
            workflow_status: true,
            automation_status: true,
            app_update: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_allow_all_kinds_and_master_switch_gates_everything() {
        let mut prefs = NotificationPreferences::default();
        for kind in NotificationKind::ALL {
            assert!(prefs.kind_enabled(kind));
            assert!(prefs.allows_kind(kind));
        }
        for category in NotificationCategory::ALL {
            assert!(prefs.any_kind_enabled_in_category(category));
            assert!(prefs.all_kinds_enabled_in_category(category));
            assert!(prefs.allows_category(category));
        }

        prefs.enabled = false;
        for kind in NotificationKind::ALL {
            assert!(prefs.kind_enabled(kind));
            assert!(!prefs.allows_kind(kind));
        }
        for category in NotificationCategory::ALL {
            assert!(prefs.any_kind_enabled_in_category(category));
            assert!(!prefs.allows_category(category));
        }
    }

    #[test]
    fn patch_toggles_each_kind_independently_and_by_category() {
        let def = NotificationPreferences::default();
        assert!(NotificationPreferencesPatch::default().is_empty());

        for target in NotificationKind::ALL {
            let patch = NotificationPreferencesPatch::for_kind(target, false);
            assert!(!patch.is_empty());
            let next = def.apply_patch(&patch);
            for other in NotificationKind::ALL {
                assert_eq!(next.allows_kind(other), other != target);
            }
        }

        let wf_off = def.apply_patch(&NotificationPreferencesPatch::for_category(
            NotificationCategory::Workflow,
            false,
        ));
        assert!(!wf_off.allows_category(NotificationCategory::Workflow));
        assert!(!wf_off.any_kind_enabled_in_category(NotificationCategory::Workflow));
        assert!(!wf_off.all_kinds_enabled_in_category(NotificationCategory::Workflow));
        assert!(wf_off.allows_category(NotificationCategory::Session));
        assert!(wf_off.allows_category(NotificationCategory::Git));
        assert!(wf_off.allows_category(NotificationCategory::Update));

        let partial = def.apply_patch(&NotificationPreferencesPatch::for_kind(
            NotificationKind::WorkflowStatus,
            false,
        ));
        assert!(partial.any_kind_enabled_in_category(NotificationCategory::Workflow));
        assert!(!partial.all_kinds_enabled_in_category(NotificationCategory::Workflow));
        assert!(partial.allows_category(NotificationCategory::Workflow));
    }

    #[test]
    fn migrates_legacy_desktop_settings_and_defaults_new_categories_to_true() {
        let legacy = DesktopNotificationSettings {
            enabled: false,
            sound: false,
            notify_done: false,
            notify_error: true,
            notify_permission: false,
        };
        let migrated = NotificationPreferences::from_legacy_desktop_settings(&legacy);
        assert!(migrated.enabled);
        assert!(!migrated.allows_kind(NotificationKind::SessionDone));
        assert!(migrated.allows_kind(NotificationKind::SessionError));
        assert!(!migrated.allows_kind(NotificationKind::SessionPermission));
        assert!(migrated.allows_kind(NotificationKind::GitNewPr));
        assert!(migrated.allows_kind(NotificationKind::WorkflowCheckpoint));
        assert!(migrated.allows_kind(NotificationKind::WorkflowStatus));
        assert!(migrated.allows_kind(NotificationKind::AutomationStatus));
        assert!(migrated.allows_kind(NotificationKind::AppUpdate));
    }

    #[test]
    fn empty_and_partial_json_deserialize_with_true_defaults() {
        let from_empty: NotificationPreferences = serde_json::from_str("{}").unwrap();
        assert_eq!(from_empty, NotificationPreferences::default());

        let from_partial: NotificationPreferences =
            serde_json::from_str(r#"{"gitNewPr": false, "appUpdate": false}"#).unwrap();
        assert!(from_partial.enabled);
        assert!(!from_partial.git_new_pr);
        assert!(!from_partial.app_update);
        assert!(from_partial.session_done);
        assert!(from_partial.workflow_checkpoint);
    }
}
