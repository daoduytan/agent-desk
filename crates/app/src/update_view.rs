//! Desktop GPUI updater actions, update banner, and `Settings -> General` App Updates card.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_desk_core::notifications::NotificationRecord;
use agent_desk_core::settings_store::{SettingsStore, default_state_db_path};
use agent_desk_core::updater::{
    InstallCapability, StagingProgress, UpdateCheckResult, UpdateReleaseInfo, check_for_update,
    prepare_staged_update, spawn_apply_and_relaunch_helper, validate_release_url,
    validate_repo_slug,
};
use agent_desk_server::{EmbeddedServerHandle, ServerRuntimeStatus};
use gpui::{Context, Div, FontWeight, Rgba, SharedString, div, prelude::*, px, relative};

use crate::icons::{IconName, icon};
use crate::notification_center_state::NotificationCenterState;
use crate::notification_center_view::{
    build_app_update_notification_input, publish_notification_offline,
};
use crate::remote_access_state::SettingsTab;
use crate::theme::ThemeTokens;
use crate::ui_kit;
use crate::update_state::{UpdateBackgroundEvent, UpdateUiStatus};
use crate::view::AgentDeskView;

fn token_alpha(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

const UPDATE_QUIT_WATCHDOG_TIMEOUT: Duration = Duration::from_secs(5);

/// Ensures the process exits promptly during an in-place update even if a synchronous
/// `cx.on_app_quit` shutdown hook blocks longer than the updater helper waits.
fn spawn_update_quit_watchdog(timeout: Duration) {
    let _ = std::thread::Builder::new()
        .name("agent-desk-update-quit-watchdog".to_string())
        .spawn(move || {
            std::thread::sleep(timeout);
            std::process::exit(0);
        });
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn resolve_home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Returns the updater staging/log root directory (`<home>/.agent-desk/updates`).
pub(crate) fn default_updates_root(home_dir: &Path) -> PathBuf {
    default_state_db_path(home_dir)
        .parent()
        .map(|dir| dir.join("updates"))
        .unwrap_or_else(|| home_dir.join(".agent-desk").join("updates"))
}

/// Validates a release URL strictly (`https://` only, no credentials/whitespace/control chars)
/// before passing it to `/usr/bin/open`.
pub(crate) fn validate_openable_release_url(url: &str) -> Result<String, String> {
    validate_release_url(url, false).map_err(|err| err.to_string())
}

/// Picks the preferred manual download URL (`dmg_url` when present and non-empty, else `download_url`).
pub(crate) fn resolve_manual_download_url(release: &UpdateReleaseInfo) -> &str {
    release
        .dmg_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .unwrap_or(&release.download_url)
}

/// Opens a strictly validated `https://` release URL via `/usr/bin/open`.
fn open_validated_url_with_system(url: &str) -> Result<(), String> {
    let validated = validate_openable_release_url(url)?;
    Command::new("/usr/bin/open")
        .arg(&validated)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("Failed to open browser: {err}"))
}

/// Validates the repository input field: empty string clears the override; non-empty must be `owner/repo`.
pub(crate) fn format_repo_input_validation(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    validate_repo_slug(trimmed).map_err(|err| err.to_string())
}

/// Returns the concise install-mode badge label shown in `Settings -> General`.
pub(crate) fn install_mode_badge_label(capability: &InstallCapability) -> &'static str {
    match capability {
        InstallCapability::SelfUpdate { .. } => "Installed App",
        InstallCapability::ManualDownloadOnly { .. } => "Manual Download Only",
    }
}

/// Returns the primary action label for an available or retryable release.
pub(crate) fn primary_update_action_label(
    capability: &InstallCapability,
    is_retry: bool,
) -> &'static str {
    match capability {
        InstallCapability::SelfUpdate { .. } if is_retry => "Retry Update",
        InstallCapability::SelfUpdate { .. } => "Update & Restart",
        InstallCapability::ManualDownloadOnly { .. } => "Open Download",
    }
}

/// Returns `true` when clicking the top banner's primary action should open `Settings -> General`
/// so the user immediately sees live download/verify progress and any error/retry UI.
pub(crate) fn should_open_settings_on_banner_primary(capability: &InstallCapability) -> bool {
    matches!(capability, InstallCapability::SelfUpdate { .. })
}

/// Updates `draft` when `next_text` differs from the last observed value, clearing `error`.
/// Returns `true` when an existing error was cleared and the view should re-render.
pub(crate) fn sync_update_repo_draft_on_edit(
    draft: &mut String,
    error: &mut Option<String>,
    next_text: &str,
) -> bool {
    if draft.as_str() == next_text {
        return false;
    }
    draft.clear();
    draft.push_str(next_text);
    error.take().is_some()
}

/// Extracts a short `YYYY-MM-DD` date prefix from an ISO-8601 `published_at` string.
pub(crate) fn release_published_date(published_at: Option<&str>) -> Option<&str> {
    let trimmed = published_at?.trim();
    if let Some(prefix) = trimmed.get(..10) {
        let bytes = prefix.as_bytes();
        if bytes[4] == b'-'
            && bytes[7] == b'-'
            && bytes
                .iter()
                .enumerate()
                .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
        {
            return Some(prefix);
        }
    }
    (!trimmed.is_empty()).then_some(trimmed)
}

const INDETERMINATE_DOWNLOAD_PROGRESS_FRACTION: f32 = 0.35;

/// Computes the visual fill fraction `[0.0, 1.0]` for the update progress bar.
/// Keeps `Verifying` and `Applying` at `1.0` so the bar never drops backward after download.
pub(crate) fn update_progress_bar_fraction(
    status: &UpdateUiStatus,
    download_fraction: Option<f32>,
) -> f32 {
    match status {
        UpdateUiStatus::Verifying { .. } | UpdateUiStatus::Applying { .. } => 1.0,
        UpdateUiStatus::Downloading { .. } => {
            download_fraction.unwrap_or(INDETERMINATE_DOWNLOAD_PROGRESS_FRACTION)
        }
        UpdateUiStatus::Idle
        | UpdateUiStatus::Checking { .. }
        | UpdateUiStatus::UpToDate { .. }
        | UpdateUiStatus::Available(_)
        | UpdateUiStatus::Failed { .. } => 0.0,
    }
}

/// Formats an English relative timestamp for the last completed update check.
pub(crate) fn format_checked_time_ago(checked_at_ms: i64, now_ms: i64) -> String {
    let elapsed_secs = now_ms.saturating_sub(checked_at_ms).max(0) / 1000;
    if elapsed_secs < 10 {
        "just now".to_string()
    } else if elapsed_secs < 60 {
        format!("{elapsed_secs}s ago")
    } else if elapsed_secs < 3600 {
        format!("{}m ago", elapsed_secs / 60)
    } else if elapsed_secs < 86_400 {
        format!("{}h ago", elapsed_secs / 3600)
    } else {
        format!("{}d ago", elapsed_secs / 86_400)
    }
}

/// Server sink abstraction for publishing deduplicated `app_update` notifications.
pub(crate) trait AppUpdateNotificationSink {
    fn publish_app_update_notification(
        &self,
        version: &str,
        notes: Option<&str>,
    ) -> Option<NotificationRecord>;
}

impl AppUpdateNotificationSink for EmbeddedServerHandle {
    fn publish_app_update_notification(
        &self,
        version: &str,
        notes: Option<&str>,
    ) -> Option<NotificationRecord> {
        EmbeddedServerHandle::publish_app_update_notification(self, version, notes)
    }
}

/// Outcome returned when publishing an available app update notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AppUpdatePublishOutcome {
    Online,
    Offline(Box<NotificationRecord>),
    SuppressedOrDuplicate,
}

/// Publishes an `app_update` notification through the live embedded server hub when online
/// (so both Desktop and Mobile PWA receive it), or directly via `SettingsStore` when offline.
pub(crate) fn publish_app_update_notification_with_fallback(
    release: &UpdateReleaseInfo,
    checked_at_ms: i64,
    notification_center: &mut NotificationCenterState,
    server_sink: Option<&dyn AppUpdateNotificationSink>,
    settings_store: Option<&SettingsStore>,
) -> AppUpdatePublishOutcome {
    let notes = (!release.notes.trim().is_empty()).then_some(release.notes.as_str());
    if let Some(sink) = server_sink {
        let _ = sink.publish_app_update_notification(&release.version, notes);
        return AppUpdatePublishOutcome::Online;
    }
    let Some(input) = build_app_update_notification_input(&release.version, notes, checked_at_ms)
    else {
        return AppUpdatePublishOutcome::SuppressedOrDuplicate;
    };
    match publish_notification_offline(notification_center, input, checked_at_ms, settings_store) {
        Some(record) => AppUpdatePublishOutcome::Offline(Box::new(record)),
        None => AppUpdatePublishOutcome::SuppressedOrDuplicate,
    }
}

impl AgentDeskView {
    fn persist_update_settings(&self) -> Result<(), String> {
        let Some(store) = self.settings_store.as_deref() else {
            return Ok(());
        };
        store
            .set_update_settings(&self.update_state.settings)
            .map_err(|err| format!("Failed to save update settings: {err}"))
    }

    /// Triggers a background update check against GitHub Releases (`latest.json`).
    pub(crate) fn trigger_update_check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.update_state.is_busy() {
            return;
        }
        let repo = self.update_state.effective_repo();
        if repo.is_none() {
            if manual {
                self.update_state.apply_check_result(
                    true,
                    now_epoch_ms(),
                    Ok(UpdateCheckResult::Unconfigured),
                );
                cx.notify();
            }
            return;
        }

        self.update_state.begin_check(manual);
        cx.notify();

        let current_version = self.update_state.current_version.clone();
        let transport = Arc::clone(&self.update_transport);
        let tx = self.update_event_tx.clone();
        let tx_fallback = tx.clone();

        if let Err(err) = std::thread::Builder::new()
            .name("agent-desk-update-check".to_string())
            .spawn(move || {
                let result =
                    check_for_update(&current_version, repo.as_deref(), transport.as_ref())
                        .map_err(|err| err.to_string());
                let _ = tx.send(UpdateBackgroundEvent::CheckFinished {
                    manual,
                    checked_at_ms: now_epoch_ms(),
                    result,
                });
            })
        {
            let _ = tx_fallback.send(UpdateBackgroundEvent::CheckFinished {
                manual,
                checked_at_ms: now_epoch_ms(),
                result: Err(format!("Failed to start update check thread: {err}")),
            });
        }
    }

    /// Validates and opens a release download URL in the system browser.
    pub(crate) fn open_release_download_url(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Err(message) = open_validated_url_with_system(url) {
            self.update_state.apply_action_error(message);
            cx.notify();
        }
    }

    /// Starts an in-place `.app` update or opens the manual DMG download depending on install capability.
    pub(crate) fn trigger_update_install(
        &mut self,
        release: UpdateReleaseInfo,
        cx: &mut Context<Self>,
    ) {
        if self.update_state.is_busy() {
            return;
        }
        let target_app = match &self.update_state.install_capability {
            InstallCapability::ManualDownloadOnly { .. } => {
                let url = resolve_manual_download_url(&release).to_string();
                self.open_release_download_url(&url, cx);
                return;
            }
            InstallCapability::SelfUpdate { app_bundle_path } => app_bundle_path.clone(),
        };

        self.update_state.begin_download(release.clone());
        cx.notify();

        let updates_root = default_updates_root(&resolve_home_dir());
        let transport = Arc::clone(&self.update_transport);
        let tx = self.update_event_tx.clone();
        let tx_fallback = tx.clone();

        if let Err(err) = std::thread::Builder::new()
            .name("agent-desk-update-download".to_string())
            .spawn(move || {
                let outcome = prepare_staged_update(
                    &release,
                    &target_app,
                    &updates_root,
                    transport.as_ref(),
                    &|progress| {
                        let event = match progress {
                            StagingProgress::Downloading {
                                downloaded_bytes,
                                total_bytes,
                            } => UpdateBackgroundEvent::DownloadProgress {
                                downloaded_bytes,
                                total_bytes,
                            },
                            StagingProgress::Verifying => UpdateBackgroundEvent::Verifying,
                        };
                        let _ = tx.send(event);
                    },
                );
                let final_event = match outcome {
                    Ok(staged) => UpdateBackgroundEvent::StagedReady { staged },
                    Err(err) => UpdateBackgroundEvent::ActionFailed {
                        message: err.to_string(),
                    },
                };
                let _ = tx.send(final_event);
            })
        {
            let _ = tx_fallback.send(UpdateBackgroundEvent::ActionFailed {
                message: format!("Failed to start update download thread: {err}"),
            });
        }
    }

    /// Applies an event emitted by background update check or download worker threads.
    pub(crate) fn handle_update_background_event(
        &mut self,
        event: UpdateBackgroundEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            UpdateBackgroundEvent::CheckFinished {
                manual,
                checked_at_ms,
                result,
            } => {
                if !manual && let Err(ref err) = result {
                    eprintln!("agent-desk: background update check failed: {err}");
                }
                let available_release = match &result {
                    Ok(UpdateCheckResult::UpdateAvailable(release)) => Some(release.clone()),
                    _ => None,
                };
                self.update_state
                    .apply_check_result(manual, checked_at_ms, result);
                if let Some(release) = available_release {
                    let server_sink: Option<&dyn AppUpdateNotificationSink> =
                        if matches!(self.server_status, ServerRuntimeStatus::Running { .. }) {
                            self.server_handle
                                .as_deref()
                                .map(|h| h as &dyn AppUpdateNotificationSink)
                        } else {
                            None
                        };
                    let outcome = publish_app_update_notification_with_fallback(
                        &release,
                        checked_at_ms,
                        &mut self.state.notification_center,
                        server_sink,
                        self.settings_store.as_deref(),
                    );
                    if let AppUpdatePublishOutcome::Offline(record) = outcome {
                        self.maybe_deliver_desktop_notification_for_record(&record, cx);
                    }
                }
            }
            UpdateBackgroundEvent::DownloadProgress {
                downloaded_bytes,
                total_bytes,
            } => {
                self.update_state
                    .update_download_progress(downloaded_bytes, total_bytes);
            }
            UpdateBackgroundEvent::Verifying => {
                self.update_state.mark_verifying();
            }
            UpdateBackgroundEvent::StagedReady { staged } => {
                let updates_root = default_updates_root(&resolve_home_dir());
                match spawn_apply_and_relaunch_helper(std::process::id(), &staged, &updates_root) {
                    Ok(_script_path) => {
                        self.update_state.mark_applying(staged.version);
                        cx.notify();
                        spawn_update_quit_watchdog(UPDATE_QUIT_WATCHDOG_TIMEOUT);
                        cx.quit();
                        return;
                    }
                    Err(err) => {
                        self.update_state.apply_action_error(err.to_string());
                    }
                }
            }
            UpdateBackgroundEvent::ActionFailed { message } => {
                self.update_state.apply_action_error(message);
            }
        }
        cx.notify();
    }

    /// Validates and persists the `GitHub Releases Repository` override input.
    pub(crate) fn save_update_repo_from_input(&mut self, cx: &mut Context<Self>) {
        let raw = self.update_repo_input.read(cx).content().to_string();
        let normalized = match format_repo_input_validation(&raw) {
            Ok(slug) => slug,
            Err(message) => {
                self.update_repo_error = Some(message);
                cx.notify();
                return;
            }
        };

        let before_repo = self.update_state.effective_repo();
        let prev_repo = self.update_state.settings.repo.clone();
        self.update_state.settings.repo = normalized.clone();
        if let Err(err) = self.persist_update_settings() {
            self.update_state.settings.repo = prev_repo;
            self.update_repo_error = Some(err);
            cx.notify();
            return;
        }

        self.update_state
            .reset_status_if_repo_changed(before_repo.as_deref());
        self.update_repo_error = None;
        self.update_repo_draft = normalized.clone();
        if raw != normalized {
            self.update_repo_input.update(cx, |input, cx| {
                input.restore_text(normalized, cx);
            });
        }
        cx.notify();
    }

    /// Toggles automatic update checks on launch and persists the change to `state.db`.
    pub(crate) fn toggle_auto_check_updates(&mut self, cx: &mut Context<Self>) {
        let prev = self.update_state.settings.auto_check;
        self.update_state.settings.auto_check = !prev;
        if let Err(err) = self.persist_update_settings() {
            self.update_state.settings.auto_check = prev;
            eprintln!("agent-desk: {err}");
        }
        cx.notify();
    }

    /// Dismisses the update banner for the currently advertised version and persists to `state.db`.
    pub(crate) fn dismiss_update_banner(&mut self, cx: &mut Context<Self>) {
        if self.update_state.dismiss_available_banner().is_some() {
            if let Err(err) = self.persist_update_settings() {
                eprintln!("agent-desk: {err}");
            }
            cx.notify();
        }
    }

    /// Sleek hairline banner displayed beneath `render_top_bar` when an undismissed release is available.
    pub(crate) fn render_update_banner(
        &self,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.update_state.should_show_update_banner() {
            return None;
        }
        let UpdateUiStatus::Available(release) = &self.update_state.status else {
            return None;
        };

        let open_settings_on_primary =
            should_open_settings_on_banner_primary(&self.update_state.install_capability);
        let primary_label = if open_settings_on_primary {
            "Update & Restart"
        } else {
            "Download DMG"
        };
        let release_for_primary = release.clone();
        let hover_secondary = p.bg_hover;

        Some(
            div()
                .w_full()
                .min_h(px(36.0))
                .px(px(14.0))
                .py(px(5.0))
                .flex_shrink_0()
                .border_b_1()
                .border_color(token_alpha(p.accent_primary, 0.28))
                .bg(token_alpha(p.accent_primary, 0.10))
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(160.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(icon(IconName::Download, p.accent_primary, px(14.0)))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .child(format!("Agent Desk v{} is available", release.version)),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("update-banner-primary-btn")
                                .h(px(24.0))
                                .px(px(10.0))
                                .rounded(px(6.0))
                                .bg(p.btn_primary_bg)
                                .hover(|s| s.bg(p.btn_primary_hover))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.btn_primary_ink)
                                .on_click(cx.listener(move |this, _event, window, cx| {
                                    if open_settings_on_primary {
                                        this.open_settings_modal(SettingsTab::General, window, cx);
                                    }
                                    this.trigger_update_install(release_for_primary.clone(), cx);
                                }))
                                .child(primary_label),
                        )
                        .child(
                            div()
                                .id("update-banner-details-btn")
                                .h(px(24.0))
                                .px(px(9.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(p.border_strong)
                                .bg(p.bg_card)
                                .hover(move |s| s.bg(hover_secondary))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .on_click(cx.listener(|this, _event, window, cx| {
                                    this.open_settings_modal(SettingsTab::General, window, cx);
                                }))
                                .child("Details"),
                        )
                        .child(
                            ui_kit::with_tooltip(
                                ui_kit::icon_button(
                                    "update-banner-dismiss-btn",
                                    IconName::X,
                                    px(24.0),
                                    px(13.0),
                                    false,
                                    p,
                                ),
                                "Dismiss",
                                p,
                            )
                            .on_click(cx.listener(
                                |this, _event, _window, cx| {
                                    this.dismiss_update_banner(cx);
                                },
                            )),
                        ),
                ),
        )
    }

    fn render_update_action_row(
        &self,
        release: &UpdateReleaseInfo,
        is_retry: bool,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_self_update = matches!(
            self.update_state.install_capability,
            InstallCapability::SelfUpdate { .. }
        );
        let primary_label =
            primary_update_action_label(&self.update_state.install_capability, is_retry);
        let primary_icon = if is_self_update {
            IconName::Download
        } else {
            IconName::ExternalLink
        };
        let release_for_primary = release.clone();
        let dmg_url = resolve_manual_download_url(release).to_string();

        let mut row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(
                self.settings_button(
                    "updates-primary-action-btn",
                    primary_label,
                    Some(primary_icon),
                    true,
                    p,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.trigger_update_install(release_for_primary.clone(), cx);
                })),
            );

        if is_self_update {
            row = row.child(
                self.settings_button(
                    "updates-download-dmg-btn",
                    "Download DMG",
                    Some(IconName::ExternalLink),
                    false,
                    p,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.open_release_download_url(&dmg_url, cx);
                })),
            );
        }

        row
    }

    fn render_update_status_block(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let now_ms = now_epoch_ms();
        let mut block = div()
            .w_full()
            .px(px(18.0))
            .py(px(14.0))
            .border_t_1()
            .border_color(p.border_hairline)
            .flex()
            .flex_col()
            .gap(px(10.0));

        match &self.update_state.status {
            UpdateUiStatus::Idle => {
                if self.update_state.effective_repo().is_none() {
                    block = block.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(7.0))
                            .text_xs()
                            .text_color(p.accent_amber_ink)
                            .child(icon(IconName::AlertTriangle, p.accent_amber_ink, px(14.0)))
                            .child("No update repository configured. Set owner/repo above to enable checks."),
                    );
                } else {
                    block = block.child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("Ready to check GitHub Releases for newer versions."),
                    );
                }
            }
            UpdateUiStatus::Checking { .. } => {
                block = block.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .text_xs()
                        .text_color(p.text_secondary)
                        .child(icon(IconName::RefreshCw, p.accent_primary, px(13.0)))
                        .child("Checking GitHub Releases for updates..."),
                );
            }
            UpdateUiStatus::UpToDate { checked_at_ms } => {
                let rel = format_checked_time_ago(*checked_at_ms, now_ms);
                block = block.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(7.0))
                        .text_xs()
                        .text_color(p.text_secondary)
                        .child(icon(IconName::CheckCircle, p.status_positive, px(14.0)))
                        .child(format!(
                            "You are up to date (v{}) · Checked {rel}",
                            self.update_state.current_version
                        )),
                );
            }
            UpdateUiStatus::Available(release) => {
                let mut heading = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(7.0))
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(icon(IconName::Download, p.accent_primary, px(14.0)))
                            .child(format!("Agent Desk v{} is available", release.version)),
                    );
                if let Some(date) = release_published_date(release.published_at.as_deref()) {
                    heading = heading.child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(format!("Released {date}")),
                    );
                }
                block = block.child(heading);

                if !release.notes.trim().is_empty() {
                    block = block.child(
                        div()
                            .w_full()
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_raised)
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("updates-release-notes-scroll")
                                    .w_full()
                                    .max_h(px(180.0))
                                    .px(px(12.0))
                                    .py(px(10.0))
                                    .overflow_y_scroll()
                                    .overflow_x_hidden()
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .child(release.notes.trim().to_string()),
                            ),
                    );
                }

                block = block.child(self.render_update_action_row(release, false, p, cx));
            }
            UpdateUiStatus::Downloading { release, .. } | UpdateUiStatus::Verifying { release } => {
                let label = self
                    .update_state
                    .format_progress_label()
                    .unwrap_or_else(|| "Preparing update...".to_string());
                let fraction = update_progress_bar_fraction(
                    &self.update_state.status,
                    self.update_state.download_progress_fraction(),
                );
                let fill_color =
                    if matches!(self.update_state.status, UpdateUiStatus::Verifying { .. }) {
                        p.status_positive
                    } else {
                        p.accent_primary
                    };
                block = block
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child(format!("Updating to v{}", release.version)),
                            )
                            .child(div().text_xs().text_color(p.text_muted).child(label)),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(6.0))
                            .rounded_full()
                            .bg(p.bg_hover)
                            .overflow_hidden()
                            .child(div().h_full().w(relative(fraction)).bg(fill_color)),
                    );
            }
            UpdateUiStatus::Applying { version } => {
                let label = self
                    .update_state
                    .format_progress_label()
                    .unwrap_or_else(|| "Applying update and restarting...".to_string());
                block = block
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child(format!("Installing v{version}")),
                            )
                            .child(div().text_xs().text_color(p.text_muted).child(label)),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(6.0))
                            .rounded_full()
                            .bg(p.bg_hover)
                            .overflow_hidden()
                            .child(div().h_full().w_full().bg(p.status_positive)),
                    );
            }
            UpdateUiStatus::Failed { message, release } => {
                block = block.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(7.0))
                        .text_xs()
                        .text_color(p.status_negative_ink)
                        .child(icon(
                            IconName::AlertTriangle,
                            p.status_negative_ink,
                            px(14.0),
                        ))
                        .child(div().flex_1().min_w_0().child(message.clone())),
                );
                if let Some(release) = release {
                    block = block.child(self.render_update_action_row(release, true, p, cx));
                }
            }
        }

        block
    }

    /// **App Updates** card appended to `Settings -> General`.
    pub(crate) fn render_app_updates_section(
        &self,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_self_update = matches!(
            self.update_state.install_capability,
            InstallCapability::SelfUpdate { .. }
        );
        let is_busy = self.update_state.is_busy();
        let auto_check = self.update_state.settings.auto_check;
        let mode_label = install_mode_badge_label(&self.update_state.install_capability);

        let mode_pill = div()
            .flex_shrink_0()
            .px(px(8.0))
            .py(px(3.0))
            .rounded_full()
            .border_1()
            .border_color(if is_self_update {
                token_alpha(p.status_positive, 0.35)
            } else {
                token_alpha(p.accent_amber, 0.35)
            })
            .bg(if is_self_update {
                token_alpha(p.status_positive, 0.12)
            } else {
                token_alpha(p.accent_amber, 0.12)
            })
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if is_self_update {
                p.status_positive
            } else {
                p.accent_amber_ink
            })
            .child(mode_label);

        let version_desc = self
            .update_state
            .manual_only_description()
            .unwrap_or_else(|| {
                "Updates are downloaded from GitHub Releases, verified via SHA-256, and swapped safely on restart."
                    .to_string()
            });

        let check_label = if matches!(self.update_state.status, UpdateUiStatus::Checking { .. }) {
            "Checking..."
        } else {
            "Check for Updates"
        };
        let mut check_btn = self.settings_button(
            "updates-check-now-btn",
            check_label,
            Some(IconName::RefreshCw),
            false,
            p,
        );
        if is_busy {
            check_btn = check_btn.opacity(0.6);
        } else {
            check_btn = check_btn.on_click(cx.listener(|this, _event, _window, cx| {
                this.trigger_update_check(true, cx);
            }));
        }

        let top_row = div()
            .w_full()
            .px(px(18.0))
            .py(px(14.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(200.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child(format!(
                                        "Agent Desk v{}",
                                        self.update_state.current_version
                                    )),
                            )
                            .child(mode_pill),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(p.text_muted)
                            .child(version_desc),
                    ),
            )
            .child(check_btn);

        let auto_check_row = div()
            .id("updates-auto-check-row")
            .w_full()
            .min_w_0()
            .cursor_pointer()
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.toggle_auto_check_updates(cx);
            }))
            .child(
                self.settings_row(
                    "Automatically check for updates on launch",
                    if auto_check {
                        "On: Checks GitHub Releases silently 3 seconds after launch."
                    } else {
                        "Off: Only checks when you click Check for Updates."
                    },
                    self.settings_switch("updates-auto-check-switch", auto_check, false, p)
                        .into_any_element(),
                    true,
                    p,
                ),
            );

        let repo_desc = match self.update_state.compile_time_repo.as_deref() {
            Some(default_repo) => format!(
                "Override the owner/repo slug used to check latest.json (build default: {default_repo})."
            ),
            None => {
                "Public GitHub repository slug (owner/repo) hosting latest.json and release assets."
                    .to_string()
            }
        };

        let mut repo_row = div()
            .w_full()
            .px(px(18.0))
            .py(px(14.0))
            .border_t_1()
            .border_color(p.border_hairline)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child("GitHub Releases Repository"),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(p.text_muted)
                            .child(repo_desc),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(if self.update_repo_error.is_some() {
                                p.status_negative_border
                            } else {
                                p.border_strong
                            })
                            .bg(p.bg_deep)
                            .child(self.update_repo_input.clone()),
                    )
                    .child(
                        self.settings_button(
                            "updates-save-repo-btn",
                            "Save",
                            Some(IconName::Check),
                            false,
                            p,
                        )
                        .on_click(cx.listener(
                            |this, _event, _window, cx| {
                                this.save_update_repo_from_input(cx);
                            },
                        )),
                    ),
            );

        if let Some(err) = self.update_repo_error.as_deref() {
            repo_row = repo_row.child(
                div()
                    .text_xs()
                    .text_color(p.status_negative_ink)
                    .child(err.to_string()),
            );
        }

        let card = self
            .settings_card(p)
            .child(top_row)
            .child(auto_check_row)
            .child(repo_row)
            .child(self.render_update_status_block(p, cx));

        self.settings_section(
            "App Updates",
            Some(SharedString::from(format!(
                "v{}",
                self.update_state.current_version
            ))),
            None,
            card.into_any_element(),
            p,
        )
    }
}

#[cfg(test)]
mod tests {
    use agent_desk_core::updater::ManualOnlyReason;

    use super::*;

    fn sample_release(dmg_url: Option<&str>) -> UpdateReleaseInfo {
        UpdateReleaseInfo {
            version: "0.2.0".to_string(),
            tag: "v0.2.0".to_string(),
            published_at: Some("2026-12-22T10:15:00Z".to_string()),
            notes: "Improved updater reliability".to_string(),
            download_url: "https://github.com/acme/desk/releases/download/v0.2.0/app.zip"
                .to_string(),
            dmg_url: dmg_url.map(ToString::to_string),
            sha256: "a".repeat(64),
            size_bytes: Some(12_345_678),
        }
    }

    #[test]
    fn default_updates_root_sits_next_to_state_db() {
        let root = default_updates_root(Path::new("/Users/tester"));
        assert_eq!(root, PathBuf::from("/Users/tester/.agent-desk/updates"));
    }

    #[test]
    fn validate_openable_release_url_accepts_https_and_rejects_unsafe_urls() {
        assert!(
            validate_openable_release_url("https://github.com/acme/desk/releases/latest").is_ok()
        );
        for bad in [
            "http://github.com/acme/desk/releases/latest",
            "http://127.0.0.1:8080/app.dmg",
            "file:///Applications/Agent%20Desk.app",
            "javascript:alert(1)",
            "https://user:pass@github.com/acme/desk/app.dmg",
            "https://github.com/acme/desk/app.dmg\n",
            "",
        ] {
            assert!(
                validate_openable_release_url(bad).is_err(),
                "expected URL to be rejected: {bad:?}"
            );
        }
    }

    #[test]
    fn resolve_manual_download_url_prefers_dmg_and_falls_back_to_zip() {
        let with_dmg = sample_release(Some(
            "https://github.com/acme/desk/releases/download/v0.2.0/app.dmg",
        ));
        assert_eq!(
            resolve_manual_download_url(&with_dmg),
            "https://github.com/acme/desk/releases/download/v0.2.0/app.dmg"
        );

        let blank_dmg = sample_release(Some("   "));
        assert_eq!(
            resolve_manual_download_url(&blank_dmg),
            "https://github.com/acme/desk/releases/download/v0.2.0/app.zip"
        );

        let no_dmg = sample_release(None);
        assert_eq!(
            resolve_manual_download_url(&no_dmg),
            "https://github.com/acme/desk/releases/download/v0.2.0/app.zip"
        );
    }

    #[test]
    fn format_repo_input_validation_allows_empty_or_valid_slug_and_rejects_invalid() {
        assert_eq!(format_repo_input_validation("   ").as_deref(), Ok(""));
        assert_eq!(
            format_repo_input_validation("  acme/agent-desk-releases  ").as_deref(),
            Ok("acme/agent-desk-releases")
        );
        for bad in [
            "acme",
            "acme/a/b",
            "../repo",
            "acme/.. ",
            "https://github.com/a/b",
        ] {
            assert!(
                format_repo_input_validation(bad).is_err(),
                "expected repo slug to fail: {bad:?}"
            );
        }
    }

    #[test]
    fn badge_action_labels_date_and_relative_time_format_cleanly() {
        let self_cap = InstallCapability::SelfUpdate {
            app_bundle_path: PathBuf::from("/Applications/Agent Desk.app"),
        };
        let manual_cap = InstallCapability::ManualDownloadOnly {
            reason: ManualOnlyReason::NotRunningFromAppBundle,
        };

        assert_eq!(install_mode_badge_label(&self_cap), "Installed App");
        assert_eq!(
            install_mode_badge_label(&manual_cap),
            "Manual Download Only"
        );
        assert_eq!(
            primary_update_action_label(&self_cap, false),
            "Update & Restart"
        );
        assert_eq!(primary_update_action_label(&self_cap, true), "Retry Update");
        assert_eq!(
            primary_update_action_label(&manual_cap, false),
            "Open Download"
        );
        assert_eq!(
            release_published_date(Some("2026-12-22T10:15:00Z")),
            Some("2026-12-22")
        );
        assert_eq!(release_published_date(Some("   ")), None);
        assert_eq!(format_checked_time_ago(100_000, 105_000), "just now");
        assert_eq!(format_checked_time_ago(100_000, 145_000), "45s ago");
        assert_eq!(format_checked_time_ago(100_000, 400_000), "5m ago");
        assert_eq!(format_checked_time_ago(100_000, 7_300_000), "2h ago");
        assert_eq!(format_checked_time_ago(100_000, 172_900_000), "2d ago");
    }

    #[test]
    fn release_published_date_handles_non_ascii_without_panicking() {
        // 11 bytes total; byte index 10 splits the final multi-byte 'é' code point.
        assert_eq!(release_published_date(Some("aééééé")), Some("aééééé"));
        assert_eq!(release_published_date(Some("🎉🎉🎉")), Some("🎉🎉🎉"));
        assert_eq!(
            release_published_date(Some("2026-12-2é")),
            Some("2026-12-2é")
        );
        assert_eq!(
            release_published_date(Some("2026-12-22")),
            Some("2026-12-22")
        );
        assert_eq!(
            release_published_date(Some("  2026-12-22T10:15:00Z  ")),
            Some("2026-12-22")
        );
        assert_eq!(release_published_date(Some("   ")), None);
        assert_eq!(release_published_date(None), None);
    }

    #[test]
    fn update_progress_bar_fraction_keeps_verifying_at_full_width() {
        let release = sample_release(None);

        let downloading_known = UpdateUiStatus::Downloading {
            release: release.clone(),
            downloaded_bytes: 50,
            total_bytes: Some(100),
        };
        assert!((update_progress_bar_fraction(&downloading_known, Some(0.5)) - 0.5).abs() < 0.001);

        let downloading_indeterminate = UpdateUiStatus::Downloading {
            release: release.clone(),
            downloaded_bytes: 50,
            total_bytes: None,
        };
        assert!(
            (update_progress_bar_fraction(&downloading_indeterminate, None)
                - INDETERMINATE_DOWNLOAD_PROGRESS_FRACTION)
                .abs()
                < 0.001
        );

        let verifying = UpdateUiStatus::Verifying { release };
        assert!((update_progress_bar_fraction(&verifying, None) - 1.0).abs() < f32::EPSILON);

        let applying = UpdateUiStatus::Applying {
            version: "0.2.0".to_string(),
        };
        assert!((update_progress_bar_fraction(&applying, None) - 1.0).abs() < f32::EPSILON);

        assert!(update_progress_bar_fraction(&UpdateUiStatus::Idle, None).abs() < f32::EPSILON);
    }

    #[test]
    fn banner_primary_opens_settings_only_for_self_update() {
        let self_cap = InstallCapability::SelfUpdate {
            app_bundle_path: PathBuf::from("/Applications/Agent Desk.app"),
        };
        let manual_cap = InstallCapability::ManualDownloadOnly {
            reason: ManualOnlyReason::NotRunningFromAppBundle,
        };
        assert!(should_open_settings_on_banner_primary(&self_cap));
        assert!(!should_open_settings_on_banner_primary(&manual_cap));
    }

    #[test]
    fn sync_update_repo_draft_on_edit_only_clears_error_when_text_changes() {
        let mut draft = "bad repo".to_string();
        let mut error = Some("invalid update repository".to_string());

        // Non-content notification (e.g. focus/selection change) preserves error.
        assert!(!sync_update_repo_draft_on_edit(
            &mut draft, &mut error, "bad repo"
        ));
        assert_eq!(draft, "bad repo");
        assert_eq!(error.as_deref(), Some("invalid update repository"));

        // Actual text edit updates draft, clears error, and requests redraw.
        assert!(sync_update_repo_draft_on_edit(
            &mut draft,
            &mut error,
            "acme/desk"
        ));
        assert_eq!(draft, "acme/desk");
        assert_eq!(error, None);

        // Subsequent edit without an existing error updates draft without redundant redraw.
        assert!(!sync_update_repo_draft_on_edit(
            &mut draft,
            &mut error,
            "acme/desk-2"
        ));
        assert_eq!(draft, "acme/desk-2");
        assert_eq!(error, None);
    }

    struct MockUpdateSink {
        calls: std::sync::Mutex<Vec<(String, Option<String>)>>,
    }

    impl AppUpdateNotificationSink for MockUpdateSink {
        fn publish_app_update_notification(
            &self,
            version: &str,
            notes: Option<&str>,
        ) -> Option<NotificationRecord> {
            self.calls
                .lock()
                .unwrap()
                .push((version.to_string(), notes.map(ToString::to_string)));
            None
        }
    }

    #[test]
    fn publish_app_update_uses_server_sink_online_and_deduped_store_offline() {
        use agent_desk_core::notifications::{
            NotificationKind, NotificationListFilter, NotificationPreferences, NotificationTarget,
        };
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-update-notif-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = SettingsStore::open(dir.join("state.db")).expect("open test state.db");

        let release = sample_release(None);
        let sink = MockUpdateSink {
            calls: std::sync::Mutex::new(Vec::new()),
        };
        let mut nc = NotificationCenterState::default();

        // Online path routes exclusively through server sink without writing directly to store.
        let online_outcome = publish_app_update_notification_with_fallback(
            &release,
            10_000,
            &mut nc,
            Some(&sink),
            Some(&store),
        );
        assert_eq!(online_outcome, AppUpdatePublishOutcome::Online);
        assert_eq!(
            *sink.calls.lock().unwrap(),
            vec![(
                "0.2.0".to_string(),
                Some("Improved updater reliability".to_string())
            )]
        );
        assert_eq!(store.unread_notification_count().unwrap(), 0);

        // Offline path persists to SettingsStore, normalizes version dedupe key, and updates state.
        let offline_outcome = publish_app_update_notification_with_fallback(
            &release,
            20_000,
            &mut nc,
            None,
            Some(&store),
        );
        let record = match offline_outcome {
            AppUpdatePublishOutcome::Offline(rec) => *rec,
            other => panic!("expected Offline outcome, got {other:?}"),
        };
        assert_eq!(record.kind, NotificationKind::AppUpdate);
        assert_eq!(record.dedupe_key.as_deref(), Some("app-update:0.2.0"));
        assert_eq!(
            record.target,
            Some(NotificationTarget::AppUpdate {
                version: "0.2.0".to_string()
            })
        );
        assert_eq!(nc.unread_count, 1);

        // Repeating check with leading 'v' is deduplicated permanently.
        let mut release_v = release.clone();
        release_v.version = "v0.2.0".to_string();
        assert_eq!(
            publish_app_update_notification_with_fallback(
                &release_v,
                999_999,
                &mut nc,
                None,
                Some(&store)
            ),
            AppUpdatePublishOutcome::SuppressedOrDuplicate
        );
        assert_eq!(
            store
                .list_notifications(&NotificationListFilter::default())
                .unwrap()
                .len(),
            1
        );

        // Preference gating suppresses app_update notifications when disabled.
        let mut newer = release;
        newer.version = "0.3.0".to_string();
        nc.apply_preferences(NotificationPreferences {
            app_update: false,
            ..NotificationPreferences::default()
        });
        assert_eq!(
            publish_app_update_notification_with_fallback(
                &newer,
                30_000,
                &mut nc,
                None,
                Some(&store)
            ),
            AppUpdatePublishOutcome::SuppressedOrDuplicate
        );
        nc.apply_preferences(NotificationPreferences {
            enabled: false,
            app_update: true,
            ..NotificationPreferences::default()
        });
        assert_eq!(
            publish_app_update_notification_with_fallback(
                &newer,
                31_000,
                &mut nc,
                None,
                Some(&store)
            ),
            AppUpdatePublishOutcome::SuppressedOrDuplicate
        );

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
