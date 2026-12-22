//! Pure, GPU-free state machine for desktop auto-update checks, download progress,
//! banner dismissal, and retry handling.

use agent_desk_core::updater::{
    InstallCapability, ManualOnlyReason, StagedUpdate, UpdateCheckResult, UpdateReleaseInfo,
    UpdateSettings,
};

const BYTES_PER_MB: f64 = 1024.0 * 1024.0;

/// Current lifecycle status displayed by the desktop updater UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateUiStatus {
    Idle,
    Checking {
        manual: bool,
    },
    UpToDate {
        checked_at_ms: i64,
    },
    Available(UpdateReleaseInfo),
    Downloading {
        release: UpdateReleaseInfo,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Verifying {
        release: UpdateReleaseInfo,
    },
    Applying {
        version: String,
    },
    Failed {
        message: String,
        release: Option<UpdateReleaseInfo>,
    },
}

/// Events sent from background updater worker threads back to the GPUI view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateBackgroundEvent {
    CheckFinished {
        manual: bool,
        checked_at_ms: i64,
        result: Result<UpdateCheckResult, String>,
    },
    DownloadProgress {
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Verifying,
    StagedReady {
        staged: StagedUpdate,
    },
    ActionFailed {
        message: String,
    },
}

/// Pure desktop update state separated from GPUI rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppUpdateState {
    pub current_version: String,
    pub settings: UpdateSettings,
    pub compile_time_repo: Option<String>,
    pub install_capability: InstallCapability,
    pub status: UpdateUiStatus,
    pub last_checked_at_ms: Option<i64>,
}

impl AppUpdateState {
    /// Creates a new desktop update state initialized to [`UpdateUiStatus::Idle`].
    pub fn new(
        current_version: String,
        mut settings: UpdateSettings,
        compile_time_repo: Option<String>,
        install_capability: InstallCapability,
    ) -> Self {
        settings.normalize();
        let compile_time_repo = compile_time_repo
            .map(|repo| repo.trim().to_string())
            .filter(|repo| !repo.is_empty());
        Self {
            current_version: current_version.trim().to_string(),
            settings,
            compile_time_repo,
            install_capability,
            status: UpdateUiStatus::Idle,
            last_checked_at_ms: None,
        }
    }

    /// Resolves the GitHub `owner/repo` slug, preferring persisted user settings over compile-time default.
    pub fn effective_repo(&self) -> Option<String> {
        let configured = self.settings.repo.trim();
        if !configured.is_empty() {
            return Some(configured.to_string());
        }
        self.compile_time_repo
            .as_deref()
            .map(str::trim)
            .filter(|repo| !repo.is_empty())
            .map(ToString::to_string)
    }

    /// Returns `true` when an update check, download, verification, or apply is in flight.
    pub fn is_busy(&self) -> bool {
        matches!(
            self.status,
            UpdateUiStatus::Checking { .. }
                | UpdateUiStatus::Downloading { .. }
                | UpdateUiStatus::Verifying { .. }
                | UpdateUiStatus::Applying { .. }
        )
    }

    /// Returns `true` when the sidebar should surface an available or active update indicator.
    pub fn should_show_sidebar_badge(&self) -> bool {
        matches!(
            self.status,
            UpdateUiStatus::Available(_)
                | UpdateUiStatus::Downloading { .. }
                | UpdateUiStatus::Verifying { .. }
                | UpdateUiStatus::Applying { .. }
                | UpdateUiStatus::Failed {
                    release: Some(_),
                    ..
                }
        )
    }

    /// Returns `true` when the top update banner should be displayed for an undismissed release.
    pub fn should_show_update_banner(&self) -> bool {
        let UpdateUiStatus::Available(release) = &self.status else {
            return false;
        };
        !is_version_dismissed(self.settings.dismissed_version.as_deref(), &release.version)
    }

    /// Returns a clamped `[0.0, 1.0]` download fraction when total byte size is known and positive.
    pub fn download_progress_fraction(&self) -> Option<f32> {
        let UpdateUiStatus::Downloading {
            downloaded_bytes,
            total_bytes: Some(total),
            ..
        } = &self.status
        else {
            return None;
        };
        if *total == 0 {
            return None;
        }
        let fraction = (*downloaded_bytes as f64 / *total as f64).clamp(0.0, 1.0);
        Some(fraction as f32)
    }

    /// Formats a human-readable progress label for active download/verification/apply states.
    pub fn format_progress_label(&self) -> Option<String> {
        match &self.status {
            UpdateUiStatus::Downloading {
                downloaded_bytes,
                total_bytes,
                ..
            } => {
                let downloaded_mb = *downloaded_bytes as f64 / BYTES_PER_MB;
                match total_bytes {
                    Some(total) if *total > 0 => {
                        let total_mb = *total as f64 / BYTES_PER_MB;
                        let percent = (self.download_progress_fraction().unwrap_or(0.0) * 100.0)
                            .round() as u32;
                        Some(format!(
                            "{downloaded_mb:.1} / {total_mb:.1} MB ({percent}%)"
                        ))
                    }
                    _ => Some(format!("{downloaded_mb:.1} MB")),
                }
            }
            UpdateUiStatus::Verifying { .. } => Some("Verifying SHA-256 checksum...".to_string()),
            UpdateUiStatus::Applying { .. } => {
                Some("Applying update and restarting...".to_string())
            }
            UpdateUiStatus::Idle
            | UpdateUiStatus::Checking { .. }
            | UpdateUiStatus::UpToDate { .. }
            | UpdateUiStatus::Available(_)
            | UpdateUiStatus::Failed { .. } => None,
        }
    }

    /// Returns a human-readable explanation when self-update is unavailable.
    pub fn manual_only_description(&self) -> Option<String> {
        match &self.install_capability {
            InstallCapability::SelfUpdate { .. } => None,
            InstallCapability::ManualDownloadOnly { reason } => Some(match reason {
                ManualOnlyReason::NotRunningFromAppBundle => {
                    "Running outside an .app bundle; download the DMG to install manually."
                        .to_string()
                }
                ManualOnlyReason::BundleDirectoryNotWritable { dir } => format!(
                    "App directory '{}' is not writable; download the DMG to install manually.",
                    dir.display()
                ),
            }),
        }
    }

    /// Transitions into [`UpdateUiStatus::Checking`] unless already busy.
    pub fn begin_check(&mut self, manual: bool) {
        if self.is_busy() {
            return;
        }
        self.status = UpdateUiStatus::Checking { manual };
    }

    /// Applies the outcome of a background update check.
    pub fn apply_check_result(
        &mut self,
        manual: bool,
        checked_at_ms: i64,
        result: Result<UpdateCheckResult, String>,
    ) {
        self.last_checked_at_ms = Some(checked_at_ms);
        match result {
            Ok(UpdateCheckResult::UpdateAvailable(release)) => {
                self.status = UpdateUiStatus::Available(release);
            }
            Ok(UpdateCheckResult::UpToDate { .. }) => {
                self.status = UpdateUiStatus::UpToDate { checked_at_ms };
            }
            Ok(UpdateCheckResult::Unconfigured) => {
                self.status = if manual {
                    UpdateUiStatus::Failed {
                        message: "Update repository is not configured.".to_string(),
                        release: None,
                    }
                } else {
                    UpdateUiStatus::Idle
                };
            }
            Err(message) => {
                self.status = if manual {
                    UpdateUiStatus::Failed {
                        message,
                        release: None,
                    }
                } else {
                    UpdateUiStatus::Idle
                };
            }
        }
    }

    /// Transitions into [`UpdateUiStatus::Downloading`] for the selected release.
    pub fn begin_download(&mut self, release: UpdateReleaseInfo) {
        let total_bytes = release.size_bytes;
        self.status = UpdateUiStatus::Downloading {
            release,
            downloaded_bytes: 0,
            total_bytes,
        };
    }

    /// Updates byte progress while in [`UpdateUiStatus::Downloading`].
    pub fn update_download_progress(&mut self, downloaded_bytes: u64, total_bytes: Option<u64>) {
        if let UpdateUiStatus::Downloading {
            downloaded_bytes: current_downloaded,
            total_bytes: current_total,
            ..
        } = &mut self.status
        {
            *current_downloaded = downloaded_bytes;
            *current_total = total_bytes;
        }
    }

    /// Transitions from [`UpdateUiStatus::Downloading`] to [`UpdateUiStatus::Verifying`].
    pub fn mark_verifying(&mut self) {
        if let UpdateUiStatus::Downloading { release, .. } = &self.status {
            self.status = UpdateUiStatus::Verifying {
                release: release.clone(),
            };
        }
    }

    /// Transitions to [`UpdateUiStatus::Applying`] just before spawning the relaunch helper.
    pub fn mark_applying(&mut self, version: String) {
        self.status = UpdateUiStatus::Applying { version };
    }

    /// Records a download/verify/apply error while preserving any associated release for retry.
    pub fn apply_action_error(&mut self, message: String) {
        let release = match &self.status {
            UpdateUiStatus::Available(release)
            | UpdateUiStatus::Downloading { release, .. }
            | UpdateUiStatus::Verifying { release } => Some(release.clone()),
            UpdateUiStatus::Failed { release, .. } => release.clone(),
            UpdateUiStatus::Idle
            | UpdateUiStatus::Checking { .. }
            | UpdateUiStatus::UpToDate { .. }
            | UpdateUiStatus::Applying { .. } => None,
        };
        self.status = UpdateUiStatus::Failed { message, release };
    }

    /// Dismisses the currently available update banner and returns the dismissed version string.
    pub fn dismiss_available_banner(&mut self) -> Option<String> {
        let UpdateUiStatus::Available(release) = &self.status else {
            return None;
        };
        let version = release.version.clone();
        self.settings.dismissed_version = Some(version.clone());
        Some(version)
    }

    /// Resets non-busy status to [`UpdateUiStatus::Idle`] when [`Self::effective_repo`]
    /// differs from `previous_effective_repo`, clearing stale `Unconfigured` errors or releases.
    pub fn reset_status_if_repo_changed(&mut self, previous_effective_repo: Option<&str>) -> bool {
        let after_repo = self.effective_repo();
        if after_repo.as_deref() != previous_effective_repo && !self.is_busy() {
            self.status = UpdateUiStatus::Idle;
            return true;
        }
        false
    }
}

fn normalize_version_tag(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed)
}

fn is_version_dismissed(dismissed: Option<&str>, available_version: &str) -> bool {
    let Some(dismissed_raw) = dismissed else {
        return false;
    };
    let dismissed_norm = normalize_version_tag(dismissed_raw);
    let available_norm = normalize_version_tag(available_version);
    !dismissed_norm.is_empty() && dismissed_norm == available_norm
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn sample_release(version: &str) -> UpdateReleaseInfo {
        UpdateReleaseInfo {
            version: version.to_string(),
            tag: format!("v{version}"),
            published_at: Some("2026-12-22T00:00:00Z".to_string()),
            notes: "Bug fixes and improvements".to_string(),
            download_url: format!(
                "https://github.com/acme/agent-desk/releases/download/v{version}/Agent-Desk-{version}-arm64.zip"
            ),
            dmg_url: Some(format!(
                "https://github.com/acme/agent-desk/releases/download/v{version}/Agent-Desk-{version}-arm64.dmg"
            )),
            sha256: "a".repeat(64),
            size_bytes: Some(29_779_558),
        }
    }

    fn self_update_capability() -> InstallCapability {
        InstallCapability::SelfUpdate {
            app_bundle_path: PathBuf::from("/Applications/Agent Desk.app"),
        }
    }

    #[test]
    fn effective_repo_prefers_settings_over_compile_time_default() {
        let state = AppUpdateState::new(
            "0.1.0".to_string(),
            UpdateSettings {
                repo: "  custom/repo  ".to_string(),
                auto_check: true,
                dismissed_version: None,
            },
            Some("default/repo".to_string()),
            self_update_capability(),
        );
        assert_eq!(state.effective_repo().as_deref(), Some("custom/repo"));

        let fallback_state = AppUpdateState::new(
            "0.1.0".to_string(),
            UpdateSettings {
                repo: "   ".to_string(),
                auto_check: true,
                dismissed_version: None,
            },
            Some("  default/repo  ".to_string()),
            self_update_capability(),
        );
        assert_eq!(
            fallback_state.effective_repo().as_deref(),
            Some("default/repo")
        );

        let none_state = AppUpdateState::new(
            "0.1.0".to_string(),
            UpdateSettings::default(),
            Some("  ".to_string()),
            self_update_capability(),
        );
        assert_eq!(none_state.effective_repo(), None);
    }

    #[test]
    fn auto_check_failure_stays_silent_while_manual_check_surfaces_error() {
        let mut state = AppUpdateState::new(
            "0.1.0".to_string(),
            UpdateSettings::default(),
            Some("acme/agent-desk".to_string()),
            self_update_capability(),
        );

        state.begin_check(false);
        assert!(state.is_busy());
        assert_eq!(state.status, UpdateUiStatus::Checking { manual: false });

        state.apply_check_result(false, 1_700_000_000_000, Err("network timeout".to_string()));
        assert!(!state.is_busy());
        assert_eq!(state.status, UpdateUiStatus::Idle);
        assert_eq!(state.last_checked_at_ms, Some(1_700_000_000_000));

        // Auto-check with Unconfigured also stays silent.
        state.apply_check_result(
            false,
            1_700_000_000_500,
            Ok(UpdateCheckResult::Unconfigured),
        );
        assert_eq!(state.status, UpdateUiStatus::Idle);

        state.begin_check(true);
        assert!(state.is_busy());
        assert_eq!(state.status, UpdateUiStatus::Checking { manual: true });

        state.apply_check_result(true, 1_700_000_001_000, Err("network timeout".to_string()));
        assert!(!state.is_busy());
        assert_eq!(
            state.status,
            UpdateUiStatus::Failed {
                message: "network timeout".to_string(),
                release: None,
            }
        );

        // Manual check with Unconfigured surfaces a helpful error message.
        state.apply_check_result(true, 1_700_000_002_000, Ok(UpdateCheckResult::Unconfigured));
        assert!(matches!(
            state.status,
            UpdateUiStatus::Failed { release: None, .. }
        ));
    }

    #[test]
    fn banner_visibility_respects_dismissed_version_but_reappears_for_newer_version() {
        let mut state = AppUpdateState::new(
            "0.1.0".to_string(),
            UpdateSettings::default(),
            Some("acme/agent-desk".to_string()),
            self_update_capability(),
        );
        assert_eq!(state.dismiss_available_banner(), None);

        state.apply_check_result(
            false,
            1_700_000_000_000,
            Ok(UpdateCheckResult::UpdateAvailable(sample_release("0.2.0"))),
        );
        assert!(state.should_show_update_banner());

        let dismissed = state.dismiss_available_banner();
        assert_eq!(dismissed.as_deref(), Some("0.2.0"));
        assert_eq!(state.settings.dismissed_version.as_deref(), Some("0.2.0"));
        assert!(!state.should_show_update_banner());

        // Re-checking the same dismissed version (even with 'v' prefix) keeps banner hidden.
        state.apply_check_result(
            true,
            1_700_000_010_000,
            Ok(UpdateCheckResult::UpdateAvailable(sample_release("v0.2.0"))),
        );
        assert!(!state.should_show_update_banner());

        // Newer version re-shows banner.
        state.apply_check_result(
            false,
            1_700_000_020_000,
            Ok(UpdateCheckResult::UpdateAvailable(sample_release("0.3.0"))),
        );
        assert!(state.should_show_update_banner());
    }

    #[test]
    fn sidebar_badge_stays_visible_even_when_banner_dismissed() {
        let mut state = AppUpdateState::new(
            "0.1.0".to_string(),
            UpdateSettings::default(),
            Some("acme/agent-desk".to_string()),
            self_update_capability(),
        );
        assert!(!state.should_show_sidebar_badge());

        state.apply_check_result(
            false,
            1_700_000_000_000,
            Ok(UpdateCheckResult::UpdateAvailable(sample_release("0.2.0"))),
        );
        assert!(state.should_show_sidebar_badge());

        state.dismiss_available_banner();
        assert!(!state.should_show_update_banner());
        assert!(state.should_show_sidebar_badge());
    }

    #[test]
    fn download_progress_fraction_and_label_format_mb_cleanly() {
        let mut state = AppUpdateState::new(
            "0.1.0".to_string(),
            UpdateSettings::default(),
            Some("acme/agent-desk".to_string()),
            self_update_capability(),
        );
        assert_eq!(state.download_progress_fraction(), None);
        assert_eq!(state.format_progress_label(), None);

        let total = 29_779_558_u64; // 28.4 MiB
        let half = 14_889_779_u64; // 14.2 MiB
        state.begin_download(sample_release("0.2.0"));
        assert!(state.is_busy());

        state.update_download_progress(half, Some(total));
        let frac = state.download_progress_fraction().expect("fraction");
        assert!((frac - 0.5).abs() < 0.001);
        assert_eq!(
            state.format_progress_label().as_deref(),
            Some("14.2 / 28.4 MB (50%)")
        );

        // Overshoot clamps safely to 1.0 (100%).
        state.update_download_progress(total + 5_000_000, Some(total));
        assert_eq!(state.download_progress_fraction(), Some(1.0));

        // Zero total bytes treated as indeterminate.
        state.update_download_progress(half, Some(0));
        assert_eq!(state.download_progress_fraction(), None);
        assert_eq!(state.format_progress_label().as_deref(), Some("14.2 MB"));

        // Indeterminate total_bytes == None.
        state.update_download_progress(half, None);
        assert_eq!(state.download_progress_fraction(), None);
        assert_eq!(state.format_progress_label().as_deref(), Some("14.2 MB"));

        state.mark_verifying();
        assert!(state.is_busy());
        assert!(matches!(state.status, UpdateUiStatus::Verifying { .. }));
        assert_eq!(state.download_progress_fraction(), None);
        assert_eq!(
            state.format_progress_label().as_deref(),
            Some("Verifying SHA-256 checksum...")
        );

        state.mark_applying("0.2.0".to_string());
        assert!(state.is_busy());
        assert_eq!(
            state.format_progress_label().as_deref(),
            Some("Applying update and restarting...")
        );
    }

    #[test]
    fn action_error_preserves_available_release_for_retry() {
        let mut state = AppUpdateState::new(
            "0.1.0".to_string(),
            UpdateSettings::default(),
            Some("acme/agent-desk".to_string()),
            self_update_capability(),
        );
        let release = sample_release("0.2.0");

        state.begin_download(release.clone());
        state.mark_verifying();
        state.apply_action_error("checksum mismatch".to_string());

        assert!(!state.is_busy());
        assert_eq!(
            state.status,
            UpdateUiStatus::Failed {
                message: "checksum mismatch".to_string(),
                release: Some(release.clone()),
            }
        );
        assert!(state.should_show_sidebar_badge());

        // A second error while already Failed preserves the release for another retry.
        state.apply_action_error("disk full".to_string());
        assert_eq!(
            state.status,
            UpdateUiStatus::Failed {
                message: "disk full".to_string(),
                release: Some(release),
            }
        );
    }

    #[test]
    fn manual_only_description_reports_install_capability_reason() {
        let self_state = AppUpdateState::new(
            "0.1.0".to_string(),
            UpdateSettings::default(),
            None,
            self_update_capability(),
        );
        assert_eq!(self_state.manual_only_description(), None);

        let non_bundle = AppUpdateState::new(
            "0.1.0".to_string(),
            UpdateSettings::default(),
            None,
            InstallCapability::ManualDownloadOnly {
                reason: ManualOnlyReason::NotRunningFromAppBundle,
            },
        );
        assert!(
            non_bundle
                .manual_only_description()
                .expect("reason")
                .contains(".app bundle")
        );

        let readonly_dir = AppUpdateState::new(
            "0.1.0".to_string(),
            UpdateSettings::default(),
            None,
            InstallCapability::ManualDownloadOnly {
                reason: ManualOnlyReason::BundleDirectoryNotWritable {
                    dir: PathBuf::from("/Applications"),
                },
            },
        );
        assert!(
            readonly_dir
                .manual_only_description()
                .expect("reason")
                .contains("/Applications")
        );
    }

    #[test]
    fn reset_status_if_repo_changed_clears_stale_error_and_release_unless_busy() {
        // Unconfigured error cleared when saving a new valid repo.
        let mut state = AppUpdateState::new(
            "0.1.0".to_string(),
            UpdateSettings::default(),
            None,
            self_update_capability(),
        );
        state.apply_check_result(true, 1_700_000_000_000, Ok(UpdateCheckResult::Unconfigured));
        let before = state.effective_repo();
        state.settings.repo = "acme/agent-desk".to_string();
        assert!(state.reset_status_if_repo_changed(before.as_deref()));
        assert_eq!(state.status, UpdateUiStatus::Idle);

        // Stale release cleared when switching to a different repo.
        state.apply_check_result(
            false,
            1_700_000_001_000,
            Ok(UpdateCheckResult::UpdateAvailable(sample_release("0.2.0"))),
        );
        let before = state.effective_repo();
        state.settings.repo = "other/repo".to_string();
        assert!(state.reset_status_if_repo_changed(before.as_deref()));
        assert_eq!(state.status, UpdateUiStatus::Idle);

        // Effective repo unchanged (explicit override matches compile-time default) preserves status.
        let mut default_state = AppUpdateState::new(
            "0.1.0".to_string(),
            UpdateSettings::default(),
            Some("acme/agent-desk".to_string()),
            self_update_capability(),
        );
        let release = sample_release("0.2.0");
        default_state.apply_check_result(
            false,
            1_700_000_002_000,
            Ok(UpdateCheckResult::UpdateAvailable(release.clone())),
        );
        let before = default_state.effective_repo();
        default_state.settings.repo = "acme/agent-desk".to_string();
        assert!(!default_state.reset_status_if_repo_changed(before.as_deref()));
        assert_eq!(default_state.status, UpdateUiStatus::Available(release));

        // Busy download status is preserved even if repo changes.
        let before = state.effective_repo();
        state.begin_download(sample_release("0.3.0"));
        state.settings.repo = "third/repo".to_string();
        assert!(!state.reset_status_if_repo_changed(before.as_deref()));
        assert!(matches!(state.status, UpdateUiStatus::Downloading { .. }));

        // Clearing repo back to None when idle resets Available -> Idle.
        state.apply_check_result(
            false,
            1_700_000_003_000,
            Ok(UpdateCheckResult::UpdateAvailable(sample_release("0.3.0"))),
        );
        let before = state.effective_repo();
        state.settings.repo.clear();
        assert!(state.reset_status_if_repo_changed(before.as_deref()));
        assert_eq!(state.status, UpdateUiStatus::Idle);
    }
}
