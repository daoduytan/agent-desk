# Desktop macOS Notifications & Settings UI Fix Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver native macOS desktop notifications for coding agent completions, errors, and permission approvals whenever Agent Desk is unfocused (with click-to-open-session), and fix + redesign the `Settings → Notifications` UI.

**Architecture:** `crates/core` owns SQLite-persisted `DesktopNotificationSettings`, pure notification planning/formatting (`plan_desktop_notification`), and a `clang -fobjc-arc` Objective-C `UNUserNotificationCenter` bridge with a safe `osascript` fallback for unbundled dev binaries. `crates/server` emits a race-free `ServerUiEvent::AgentTurnNotify` after `workflow_consumed` filtering so intermediate workflow turns do not spam desktop alerts. `crates/app` observes GPUI window activation, dispatches alerts only when `cx.active_window().is_none()`, handles click-to-focus + session navigation, and fixes the horizontal overflow chain in `Settings → Notifications`.

**Tech Stack:** Rust (Edition 2024), GPUI 0.2.2, SQLite (`rusqlite`), Objective-C (`UserNotifications.framework`, `Foundation.framework`, compiled via `clang -fobjc-arc` in `crates/core/build.rs`), macOS `osascript` fallback.

**Spec:** [2026-12-23-desktop-notifications-design.md](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/docs/superpowers/specs/2026-12-23-desktop-notifications-design.md)

## Global Constraints

- Crate dependency boundaries (`AGENTS.md`): `crates/core` must not depend on `gpui`, `axum`, or `AppKit`; `crates/server` must not depend on `gpui`; `crates/app` connects `core` + `server` + GPUI.
- Zero new external Rust crates in `Cargo.toml` / `Cargo.lock`.
- Objective-C bridge must compile cleanly with `-fobjc-arc -Wall -Wextra -Werror -O2 -mmacosx-version-min=12.0` and must never call `[UNUserNotificationCenter currentNotificationCenter]` unless `NSBundle.mainBundle.bundleURL.pathExtension` is `"app"` (case-insensitive) and `bundleIdentifier` is non-empty.
- Product code returns `Result` / handles errors cleanly (no `unwrap()`/`expect()` outside `#[cfg(test)]`), uses saturating arithmetic for counters, and never blocks the GPUI UI thread on notification delivery or `osascript`.
- Keep pure Rust state/logic separated from GPUI `Render` so all behavior is unit-testable without GPU or macOS Notification Center.
- Quality gate before finishing: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` (0 errors, 0 warnings; use `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if `xcode-select` points to CommandLineTools).

## Review Focus

1. **Multi-byte UTF-8 (Vietnamese/emoji) near truncation limits & special chars (`"`, `\`, newlines) in `osascript` fallback:** Truncation must slice on char boundaries without panicking, whitespace collapses cleanly, and `osascript` passes strings via `argv` rather than string interpolation. (Pinned in Task 1 & Task 2)
2. **Queued follow-up prompts & intermediate Workflow turns:** Clean `TurnCompleted` that immediately dispatches a queued prompt or is consumed by `WorkflowEngine` must not spam "Agent completed", while a real `AgentError` must never be swallowed by a stale queued-done suppression counter. (Pinned in Task 3 & Task 4)
3. **Unbundled binary safety (`cargo run` / `cargo test`):** Calling `MacOsNotificationBackend` outside a `.app` bundle must report `DevFallback`, never touch `UNUserNotificationCenter`, and never raise an Objective-C exception on create/deliver/destroy. (Pinned in Task 2)
4. **Click-to-open-session on filtered, non-Chat, or subagent-permission targets:** Clicking a notification must resolve subagent permissions to the root session, switch `ChatViewMode` back to `Chat`, and clear incompatible sidebar filters so the target session is selected and visible. (Pinned in Task 4)
5. **macOS permission states (`Denied` / `NotDetermined` / `DevFallback`) & narrow Settings modal width:** Status pill, sidebar dot, contextual action buttons, and wrapped notice banners must reflect every state cleanly with zero horizontal clipping. (Pinned in Task 4 & Task 5)

---

### Task 1: Core Desktop Notification Settings, SQLite Persistence & Pure Planner

**Files:**
- Create: `crates/core/src/desktop_notifications/settings.rs`
- Create: `crates/core/src/desktop_notifications/mod.rs`
- Modify: `crates/core/src/lib.rs:1-45`
- Modify: `crates/core/src/settings_store.rs:20-30`, `crates/core/src/settings_store.rs:340-360`

**Interfaces:**
- Consumes: `SettingsStore::get_kv`, `SettingsStore::set_kv`, `CoreError` (`crates/core/src/settings_store.rs`)
- Produces:
  - `DesktopNotificationSettings { enabled: bool, sound: bool, notify_done: bool, notify_error: bool, notify_permission: bool }` (all default `true`, `#[serde(rename_all = "camelCase")]`)
  - `DesktopNotificationSettingsPatch { enabled: Option<bool>, sound: Option<bool>, notify_done: Option<bool>, notify_error: Option<bool>, notify_permission: Option<bool> }` with `DesktopNotificationSettings::apply_patch(&self, patch: &DesktopNotificationSettingsPatch) -> Self`
  - `SettingsStore::load_desktop_notification_settings(&self) -> Result<DesktopNotificationSettings, CoreError>`
  - `SettingsStore::save_desktop_notification_settings(&self, settings: &DesktopNotificationSettings) -> Result<(), CoreError>`
  - `DesktopNotificationEvent` (`AgentDone`, `AgentError`, `PermissionRequested`, `Test { timestamp_ms: i64 }`)
  - `DesktopNotificationPayload { identifier, title, subtitle, body, sound, session_id }`
  - `DesktopNotificationPermission` (`NotDetermined`, `Authorized`, `Denied`, `Provisional`, `DevFallback`, `Unavailable`)
  - `DesktopNotificationAction` (`PermissionUpdated(DesktopNotificationPermission)`, `Clicked { session_id: String }`, `DeliveryFailed { message: String }`)
  - `DesktopNotificationEventSink = Arc<dyn Fn(DesktopNotificationAction) + Send + Sync>`
  - `DesktopNotificationBackend: Send + Sync` trait (`permission_status`, `is_bundled_app`, `set_event_sink`, `refresh_permission`, `request_permission`, `deliver`, `open_system_settings`)
  - `DesktopNotificationService` wrapping `Arc<dyn DesktopNotificationBackend>` and returning `(Self, mpsc::Receiver<DesktopNotificationAction>)` from `DesktopNotificationService::new(backend)`
  - `plan_desktop_notification(settings: &DesktopNotificationSettings, event: &DesktopNotificationEvent, app_focused: bool) -> Option<DesktopNotificationPayload>`

- [ ] **Step 1: Write failing unit tests for settings, SQLite roundtrip, and `plan_desktop_notification`**

Add unit tests in `crates/core/src/desktop_notifications/settings.rs`, `crates/core/src/desktop_notifications/mod.rs`, and `crates/core/src/settings_store.rs`:

```rust
// crates/core/src/desktop_notifications/settings.rs #[cfg(test)]
#[test]
fn desktop_notification_settings_defaults_patch_and_serde() {
    let def = DesktopNotificationSettings::default();
    assert!(def.enabled && def.sound && def.notify_done && def.notify_error && def.notify_permission);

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

// crates/core/src/settings_store.rs #[cfg(test)]
#[test]
fn settings_store_roundtrips_and_recovers_from_corrupt_desktop_notification_settings() {
    let dir = TempDir::new("desktop-notif-settings");
    let store = SettingsStore::open(dir.path().join("state.db")).unwrap();
    assert_eq!(
        store.load_desktop_notification_settings().unwrap(),
        DesktopNotificationSettings::default()
    );
    let custom = DesktopNotificationSettings {
        enabled: true,
        sound: false,
        notify_done: true,
        notify_error: false,
        notify_permission: true,
    };
    store.save_desktop_notification_settings(&custom).unwrap();
    assert_eq!(store.load_desktop_notification_settings().unwrap(), custom);

    store.set_kv(SETTING_BUCKET, DESKTOP_NOTIFICATION_SETTINGS_KEY, "{bad json").unwrap();
    assert_eq!(
        store.load_desktop_notification_settings().unwrap(),
        DesktopNotificationSettings::default()
    );
}

// crates/core/src/desktop_notifications/mod.rs #[cfg(test)]
#[test]
fn plan_desktop_notification_filters_focus_master_and_per_event_flags() {
    let settings = DesktopNotificationSettings::default();
    let done = DesktopNotificationEvent::AgentDone {
        session_id: "s-1".into(),
        session_title: "Fix auth".into(),
        project_name: "agent-desk".into(),
        summary: Some("All tests pass.".into()),
    };
    assert!(plan_desktop_notification(&settings, &done, true).is_none());

    let p = plan_desktop_notification(&settings, &done, false).unwrap();
    assert_eq!(p.identifier, "done-s-1");
    assert_eq!(p.title, "Agent completed");
    assert_eq!(p.subtitle, "agent-desk · Fix auth");
    assert_eq!(p.body, "All tests pass.");
    assert!(p.sound);
    assert_eq!(p.session_id.as_deref(), Some("s-1"));

    let mut off = settings.clone();
    off.enabled = false;
    assert!(plan_desktop_notification(&off, &done, false).is_none());

    // Test event bypasses both `enabled == false` and `app_focused == true`.
    let test_p = plan_desktop_notification(&off, &DesktopNotificationEvent::Test { timestamp_ms: 42 }, true).unwrap();
    assert_eq!(test_p.identifier, "test-42");
    assert_eq!(test_p.title, "Agent Desk");
    assert_eq!(test_p.subtitle, "Desktop notifications");
    assert_eq!(test_p.session_id, None);
    assert!(test_p.sound);
}

#[test]
fn plan_desktop_notification_handles_error_permission_utf8_truncation_and_dedup() {
    let settings = DesktopNotificationSettings { sound: false, ..Default::default() };
    let long_vi = "Đã hoàn thành kiểm tra cấu hình thông báo máy tính ".repeat(6);
    let err = DesktopNotificationEvent::AgentError {
        session_id: "s-2".into(),
        session_title: "agent-desk".into(),
        project_name: "agent-desk".into(),
        error: format!("Line 1\n\t{long_vi}"),
    };
    let ep = plan_desktop_notification(&settings, &err, false).unwrap();
    assert_eq!(ep.identifier, "err-s-2");
    assert_eq!(ep.title, "Agent error");
    assert_eq!(ep.subtitle, "agent-desk"); // deduplicated equal project/title
    assert!(!ep.body.contains('\n'));
    assert!(ep.body.ends_with('…'));
    assert!(ep.body.chars().count() <= 160);
    assert!(!ep.sound);

    let perm = DesktopNotificationEvent::PermissionRequested {
        session_id: "s-root".into(),
        perm_id: "perm-99".into(),
        session_title: String::new(),
        project_name: "my-repo".into(),
        tool_name: "Bash".into(),
        command_preview: Some("cargo test --workspace".into()),
    };
    let pp = plan_desktop_notification(&settings, &perm, false).unwrap();
    assert_eq!(pp.identifier, "perm-perm-99");
    assert_eq!(pp.title, "Approval needed");
    assert_eq!(pp.subtitle, "my-repo");
    assert_eq!(pp.body, "Bash: cargo test --workspace");
    assert_eq!(pp.session_id.as_deref(), Some("s-root"));
}
```

- [ ] **Step 2: Run targeted tests to verify they fail**

Run: `cargo test -p agent-desk-core desktop_notification`
Expected: FAIL (module/types/methods not yet defined).

- [ ] **Step 3: Implement `settings.rs`, `mod.rs`, `lib.rs` export, and `SettingsStore` helpers**

- Create `crates/core/src/desktop_notifications/settings.rs` with `DesktopNotificationSettings` and `DesktopNotificationSettingsPatch`.
- Create `crates/core/src/desktop_notifications/mod.rs` with all types in the Interfaces block, `MAX_BODY_CHARS = 160`, `MAX_SUBTITLE_CHARS = 80`, whitespace collapsing + UTF-8 char-boundary truncation helper (`…` suffix when exceeding max chars), exact copy from Spec §5.2, and `DesktopNotificationService` (wiring backend event sink into an `mpsc::Sender<DesktopNotificationAction>`).
- Export `pub mod desktop_notifications;` in `crates/core/src/lib.rs`.
- Add `DESKTOP_NOTIFICATION_SETTINGS_KEY = "desktop_notification_settings_v1"`, `load_desktop_notification_settings`, and `save_desktop_notification_settings` in `crates/core/src/settings_store.rs` mirroring `load_voice_settings` / `save_voice_settings`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p agent-desk-core desktop_notification`
Expected: PASS (all new unit tests green).

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/desktop_notifications/settings.rs crates/core/src/desktop_notifications/mod.rs crates/core/src/lib.rs crates/core/src/settings_store.rs
git commit -m "feat(core): add desktop notification settings, persistence, and planner"
```

---

### Task 2: macOS `UNUserNotificationCenter` Bridge & Dev `osascript` Fallback

**Files:**
- Create: `crates/core/src/desktop_notifications/macos_notifications.m`
- Create: `crates/core/src/desktop_notifications/macos.rs`
- Modify: `crates/core/build.rs:1-85`
- Modify: `crates/core/src/desktop_notifications/mod.rs`

**Interfaces:**
- Consumes: `DesktopNotificationBackend`, `DesktopNotificationPayload`, `DesktopNotificationPermission`, `DesktopNotificationAction`, `DesktopNotificationEventSink` (Task 1)
- Produces:
  - `pub fn default_desktop_notification_backend() -> Arc<dyn DesktopNotificationBackend>` (re-exported from `agent_desk_core::desktop_notifications`)
  - `pub fn permission_code_to_status(code: i32) -> DesktopNotificationPermission`
  - `pub fn build_osascript_args(payload: &DesktopNotificationPayload) -> Vec<String>` (pure helper used by dev fallback)

- [ ] **Step 1: Write failing unit tests for callback decoding, `osascript` argv builder, and unbundled macOS backend safety**

Add tests in `crates/core/src/desktop_notifications/macos.rs`:

```rust
#[test]
fn permission_code_and_callback_event_decoding() {
    assert_eq!(permission_code_to_status(0), DesktopNotificationPermission::NotDetermined);
    assert_eq!(permission_code_to_status(1), DesktopNotificationPermission::Authorized);
    assert_eq!(permission_code_to_status(2), DesktopNotificationPermission::Denied);
    assert_eq!(permission_code_to_status(3), DesktopNotificationPermission::Provisional);
    assert_eq!(permission_code_to_status(4), DesktopNotificationPermission::DevFallback);
    assert_eq!(permission_code_to_status(99), DesktopNotificationPermission::Unavailable);

    assert_eq!(
        decode_callback_event(NOTIF_EVENT_CLICKED, 0, "sess-123"),
        Some(DesktopNotificationAction::Clicked { session_id: "sess-123".into() })
    );
    assert_eq!(decode_callback_event(NOTIF_EVENT_CLICKED, 0, "   "), None);
    assert_eq!(
        decode_callback_event(NOTIF_EVENT_PERMISSION, 2, ""),
        Some(DesktopNotificationAction::PermissionUpdated(DesktopNotificationPermission::Denied))
    );
    assert_eq!(
        decode_callback_event(NOTIF_EVENT_ERROR, 0, "Blocked"),
        Some(DesktopNotificationAction::DeliveryFailed { message: "Blocked".into() })
    );
}

#[test]
fn build_osascript_args_passes_user_strings_as_argv_without_interpolation() {
    let payload = DesktopNotificationPayload {
        identifier: "err-1".into(),
        title: r#"Agent "error" \ test"#.into(),
        subtitle: "proj · task".into(),
        body: "Line 1 \"quoted\"".into(),
        sound: true,
        session_id: Some("s-1".into()),
    };
    let args = build_osascript_args(&payload);
    // Uses `-e`, script containing `on run argv`, `--`, title, subtitle, body.
    assert_eq!(args[0], "-e");
    assert!(args[1].contains("on run argv"));
    assert!(args[1].contains("sound name \"default\""));
    assert!(!args[1].contains("quoted"));
    assert_eq!(args[2], "--");
    assert_eq!(args[3], payload.title);
    assert_eq!(args[4], payload.subtitle);
    assert_eq!(args[5], payload.body);

    let silent = DesktopNotificationPayload { sound: false, ..payload };
    let silent_args = build_osascript_args(&silent);
    assert!(!silent_args[1].contains("sound name"));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_backend_is_safe_outside_app_bundle_under_cargo_test() {
    let backend = default_desktop_notification_backend();
    assert!(!backend.is_bundled_app());
    assert_eq!(backend.permission_status(), DesktopNotificationPermission::DevFallback);
    // Must not crash or throw ObjC exceptions when refreshing/requesting outside `.app`.
    backend.refresh_permission();
    backend.request_permission();
}
```

- [ ] **Step 2: Run targeted tests to verify they fail**

Run: `cargo test -p agent-desk-core desktop_notifications::macos`
Expected: FAIL (module/functions not yet defined).

- [ ] **Step 3: Implement `macos_notifications.m`, `macos.rs`, and update `crates/core/build.rs`**

- Create `crates/core/src/desktop_notifications/macos_notifications.m`:
  - Mirror `crates/core/src/voice/macos_stt.m`'s serial dispatch queue + callback queue + `destroyed` flag + synchronous `ad_notif_destroy` safety pattern.
  - `ad_notif_is_bundled_app()`: returns `1` iff `[[[NSBundle mainBundle].bundleURL pathExtension] caseInsensitiveCompare:@"app"] == NSOrderedSame` and `[NSBundle mainBundle].bundleIdentifier.length > 0`, else `0`.
  - `ADNotificationDelegate : NSObject <UNUserNotificationCenterDelegate>`:
    - `willPresentNotification:withCompletionHandler:`: if `[notification.request.identifier hasPrefix:@"test-"]` invoke with `UNNotificationPresentationOptionBanner | UNNotificationPresentationOptionSound`, else `0`.
    - `didReceiveNotificationResponse:withCompletionHandler:`: read `userInfo[@"session_id"]` (`NSString`), emit `AD_NOTIF_EVENT_CLICKED` if non-empty, call `completionHandler()`.
  - `ad_notif_create(ctx, cb)`: if `!ad_notif_is_bundled_app()`, return `NULL` (do NOT touch `UNUserNotificationCenter`). Otherwise set delegate on `[UNUserNotificationCenter currentNotificationCenter]` and asynchronously refresh permission status.
  - `ad_notif_refresh_permission(handle)`, `ad_notif_request_permission(handle)`, `ad_notif_deliver(handle, id, title, subtitle, body, sound, session_id)` implementing Spec §5.3 (including requesting permission once when `NotDetermined` during deliver, submitting `UNNotificationRequest` with immediate `nil` trigger, and emitting `AD_NOTIF_EVENT_ERROR` on `Denied` for `test-*` or delivery errors).
  - `ad_notif_destroy(handle)`: clears delegate if still set to this handle, marks `destroyed = YES`, drains callback queue synchronously, releases retained ObjC state.
- Update `crates/core/build.rs`:
  - Add `println!("cargo:rerun-if-changed=src/desktop_notifications/macos_notifications.m");`.
  - Compile `src/desktop_notifications/macos_notifications.m` with the same `clang -fobjc-arc -Wall -Wextra -Werror -O2 -mmacosx-version-min=12.0` helper into `libagent_desk_macos_notifications.a`, emit `cargo:rustc-link-lib=static=agent_desk_macos_notifications` and `cargo:rustc-link-lib=framework=UserNotifications`.
- Create `crates/core/src/desktop_notifications/macos.rs`:
  - Implement `permission_code_to_status`, `decode_callback_event`, `build_osascript_args`.
  - Under `#[cfg(target_os = "macos")]`: `MacOsNotificationBackend` holding `handle: *mut c_void`, `ctx_ptr: *const CallbackState`, `cached_permission: AtomicI32`, `bundled: bool`.
  - When `!self.bundled`, `deliver()` spawns a background `std::thread::spawn` running `Command::new("osascript").args(build_osascript_args(&payload)).output()` and emits `DeliveryFailed` if `osascript` fails (never blocking caller).
  - `open_system_settings()` spawns `open x-apple.systempreferences:com.apple.Notifications-Settings.extension`.
  - Under `#[cfg(not(target_os = "macos"))]`: `StubNotificationBackend` returning `Unavailable`.
  - Wire `pub mod macos;` and re-export `default_desktop_notification_backend` in `crates/core/src/desktop_notifications/mod.rs`.

- [ ] **Step 4: Run tests to verify ObjC compilation and unit tests pass**

Run: `cargo test -p agent-desk-core desktop_notifications`
Expected: PASS (ObjC compiles with `-Werror` and all tests pass).

- [ ] **Step 5: Commit**

```bash
git add crates/core/build.rs crates/core/src/desktop_notifications/macos_notifications.m crates/core/src/desktop_notifications/macos.rs crates/core/src/desktop_notifications/mod.rs
git commit -m "feat(core): add macOS UNUserNotificationCenter bridge with osascript dev fallback"
```

---

### Task 3: Server Race-Free `ServerUiEvent::AgentTurnNotify` Bridge

**Files:**
- Modify: `crates/server/src/routes.rs:138-165`
- Modify: `crates/server/src/runtime.rs:1915-2040`

**Interfaces:**
- Consumes: `handle_acp_bridge_event`, `ServerLiveState::streaming_turns`, `workflow_consumed` (`crates/server/src/runtime.rs`)
- Produces:
  - `ServerUiEvent::AgentTurnNotify { session_id: String, error: Option<String>, summary: Option<String> }` (`crates/server/src/routes.rs`)

- [ ] **Step 1: Write failing unit tests in `crates/server/src/runtime.rs`**

Add unit test in `crates/server/src/runtime.rs` `#[cfg(test)]` (alongside `acp_bridge_routes_turn_completed_to_workflow_engine_without_holding_live_and_suppresses_generic_push`):

```rust
#[test]
fn acp_bridge_emits_agent_turn_notify_for_regular_turns_and_suppresses_cancelled_and_workflow_turns() {
    // Set up live state with streaming assistant text for "s-normal", "s-err", "s-cancel", and a workflow-owned session "s-wf".
    // Subscribe a `mpsc::Sender<ServerUiEvent>` to `ui_event_tx`.
    // 1. Clean TurnCompleted on "s-normal" -> emits `ServerUiEvent::AgentTurnNotify { session_id: "s-normal", error: None, summary: Some("Final answer".into()) }`.
    // 2. Error TurnCompleted on "s-err" -> emits `ServerUiEvent::AgentTurnNotify { session_id: "s-err", error: Some("boom".into()), summary: None }`.
    // 3. Cancelled TurnCompleted on "s-cancel" -> emits NO `AgentTurnNotify`.
    // 4. Workflow-consumed TurnCompleted on "s-wf" -> emits NO `AgentTurnNotify`.
}
```

- [ ] **Step 2: Run targeted server test to verify it fails**

Run: `cargo test -p agent-desk-server acp_bridge_emits_agent_turn_notify`
Expected: FAIL (`ServerUiEvent::AgentTurnNotify` not defined).

- [ ] **Step 3: Add `ServerUiEvent::AgentTurnNotify` and emit it in `handle_acp_bridge_event`**

- In `crates/server/src/routes.rs`: add variant `AgentTurnNotify { session_id: String, error: Option<String>, summary: Option<String> }` to `ServerUiEvent`.
- In `crates/server/src/runtime.rs` (`handle_acp_bridge_event`):
  - Before `guard.apply_acp_event(&event, now_ms)`, capture `completed_summary: Option<String>` from `guard.streaming_turns.get(sid)` (the assistant text if non-empty) when `event` is `AcpEvent::TurnCompleted { cancelled: false, .. }`.
  - Right after `workflow_consumed` is computed, when `!workflow_consumed` and `completed_info` has `cancelled == false`, emit `ServerUiEvent::AgentTurnNotify { session_id, error, summary: completed_summary }` via `emit_ui_event_to(ui_event_tx, ...)`.

- [ ] **Step 4: Run server tests to verify pass**

Run: `cargo test -p agent-desk-server acp_bridge`
Expected: PASS (new test and existing `acp_bridge` workflow suppression tests pass).

- [ ] **Step 5: Commit**

```bash
git add crates/server/src/routes.rs crates/server/src/runtime.rs
git commit -m "feat(server): emit AgentTurnNotify UI event after workflow_consumed gate"
```

---

### Task 4: Desktop App State, Event Wiring, Focus Detection & Click-to-Open

**Files:**
- Create: `crates/app/src/notifications.rs`
- Modify: `crates/app/src/main.rs:1-40`
- Modify: `crates/app/src/state.rs` (`WorkspaceState` struct + `session_title_and_project` helper)
- Modify: `crates/app/src/view.rs` (`AgentDeskView` fields, `AgentDeskView::new`, `handle_server_ui_event`, `handle_acp_event`, action handlers)

**Interfaces:**
- Consumes:
  - `DesktopNotificationSettings`, `DesktopNotificationSettingsPatch`, `DesktopNotificationEvent`, `DesktopNotificationPayload`, `DesktopNotificationPermission`, `DesktopNotificationAction`, `DesktopNotificationService`, `default_desktop_notification_backend`, `plan_desktop_notification` (Tasks 1–2)
  - `ServerUiEvent::AgentTurnNotify`, `ServerUiEvent::HookPermissionRequested` (Task 3 & existing)
  - `WorkspaceState::select_session_from_spotlight` (`crates/app/src/state.rs`)
- Produces:
  - `DesktopNotificationBadge` (`Active`, `PermissionNeeded`, `Blocked`, `DevMode`, `Off`)
  - `DesktopNavDotState` (`Positive`, `Warning`, `Muted`)
  - `DesktopNotificationState` on `WorkspaceState` (`state.desktop_notifications`) with:
    - `settings: DesktopNotificationSettings`
    - `permission: DesktopNotificationPermission`
    - `last_error: Option<String>`
    - `last_notice: Option<String>`
    - `badge(&self) -> DesktopNotificationBadge`
    - `nav_dot(&self, server_online: bool) -> DesktopNavDotState`
    - `apply_patch(&mut self, patch: &DesktopNotificationSettingsPatch) -> DesktopNotificationSettings`
    - `apply_action(&mut self, action: &DesktopNotificationAction) -> Option<String>` (returns `Some(session_id)` for `Clicked`)
    - `record_queued_done_suppression(&mut self, session_id: &str)`
    - `consume_queued_done_suppression(&mut self, session_id: &str) -> bool`
  - `build_turn_notification_event(session_id: &str, session_title: &str, project_name: &str, error: Option<&str>, summary: Option<&str>) -> DesktopNotificationEvent`
  - `build_permission_notification_event(perm: &PendingPermissionInfo, session_title: &str, project_name: &str) -> DesktopNotificationEvent`
  - `AgentDeskView` handlers consumed by Task 5 UI:
    - `handle_update_desktop_notification_settings(&mut self, patch: DesktopNotificationSettingsPatch, cx: &mut Context<Self>)`
    - `handle_send_test_desktop_notification(&mut self, cx: &mut Context<Self>)`
    - `handle_request_desktop_notification_permission(&mut self, cx: &mut Context<Self>)`
    - `handle_open_macos_notification_settings(&mut self, cx: &mut Context<Self>)`

- [ ] **Step 1: Write failing unit tests in `crates/app/src/notifications.rs`**

```rust
#[test]
fn state_badge_and_nav_dot_cover_all_permission_and_server_combinations() {
    let mut st = DesktopNotificationState::new(
        DesktopNotificationSettings::default(),
        DesktopNotificationPermission::Authorized,
    );
    assert_eq!(st.badge(), DesktopNotificationBadge::Active);
    assert_eq!(st.nav_dot(false), DesktopNavDotState::Positive);

    st.permission = DesktopNotificationPermission::Denied;
    assert_eq!(st.badge(), DesktopNotificationBadge::Blocked);
    assert_eq!(st.nav_dot(true), DesktopNavDotState::Warning);

    st.permission = DesktopNotificationPermission::NotDetermined;
    assert_eq!(st.badge(), DesktopNotificationBadge::PermissionNeeded);
    assert_eq!(st.nav_dot(false), DesktopNavDotState::Positive);

    st.permission = DesktopNotificationPermission::DevFallback;
    assert_eq!(st.badge(), DesktopNotificationBadge::DevMode);

    st.apply_patch(&DesktopNotificationSettingsPatch { enabled: Some(false), ..Default::default() });
    assert_eq!(st.badge(), DesktopNotificationBadge::Off);
    assert_eq!(st.nav_dot(false), DesktopNavDotState::Muted);
    assert_eq!(st.nav_dot(true), DesktopNavDotState::Positive); // Mobile Web Push still ready
}

#[test]
fn queued_done_suppression_consumes_clean_done_only_and_never_swallows_error() {
    let mut st = DesktopNotificationState::new(
        DesktopNotificationSettings::default(),
        DesktopNotificationPermission::Authorized,
    );
    st.record_queued_done_suppression("s-1");
    assert!(st.consume_queued_done_suppression("s-1"));
    assert!(!st.consume_queued_done_suppression("s-1"));

    // Plan for an error event is never gated by queued-done suppression.
    let err_event = build_turn_notification_event("s-1", "Task", "repo", Some("failed"), None);
    let payload = plan_desktop_notification(&st.settings, &err_event, false).unwrap();
    assert_eq!(payload.identifier, "err-s-1");
}

#[test]
fn permission_notification_resolves_subagent_to_root_session_and_click_navigates_to_chat() {
    let perm = PendingPermissionInfo {
        id: "perm-7".into(),
        session_id: "sub-1".into(),
        tool_name: "Bash".into(),
        summary: "cargo test".into(),
        args_json: "{}".into(),
        created_at_ms: 1_000,
        questions: Vec::new(),
        parent_session_id: Some("root-1".into()),
        subagent_name: Some("worker".into()),
    };
    let ev = build_permission_notification_event(&perm, "Root Task", "agent-desk");
    let payload = plan_desktop_notification(&DesktopNotificationSettings::default(), &ev, false).unwrap();
    assert_eq!(payload.session_id.as_deref(), Some("root-1"));
    assert_eq!(payload.identifier, "perm-perm-7");
    assert_eq!(payload.body, "Bash: cargo test");

    // Verify WorkspaceState click target clears filters and switches ChatViewMode::Workflows -> Chat.
    let mut ws = WorkspaceState::new(WorkspaceSnapshot {
        sessions: vec![make_test_session("root-1", "agent-desk")],
        ..Default::default()
    });
    ws.chat_view_mode = ChatViewMode::Workflows;
    ws.selected_project = Some("other-project".into());
    ws.select_session_from_spotlight("root-1");
    assert_eq!(ws.chat_view_mode, ChatViewMode::Chat);
    assert_eq!(ws.selected_session_id.as_deref(), Some("root-1"));
}
```

- [ ] **Step 2: Run targeted app tests to verify they fail**

Run: `cargo test -p agent-desk-app notifications::tests`
Expected: FAIL (`notifications` module not yet defined).

- [ ] **Step 3: Implement `crates/app/src/notifications.rs` and wire into `main.rs`, `state.rs`, `view.rs`**

- Create `crates/app/src/notifications.rs` with `DesktopNotificationState`, `DesktopNotificationBadge`, `DesktopNavDotState`, `build_turn_notification_event`, `build_permission_notification_event`.
- Declare `mod notifications;` in `crates/app/src/main.rs`.
- Add `pub desktop_notifications: DesktopNotificationState` to `WorkspaceState` in `crates/app/src/state.rs` (defaulting to `DesktopNotificationSettings::default()` + `Unavailable` until hydrated in `AgentDeskView::new`) plus `pub fn session_title_and_project(&self, session_id: &str) -> (String, String)` checking `self.snapshot.sessions` then `self.synthetic_sessions`.
- In `crates/app/src/view.rs`:
  - Add fields `desktop_notifications: Arc<DesktopNotificationService>`, `main_window_handle: AnyWindowHandle`, `_notif_event_pump_task: Task<()>`, `_window_activation_sub: Subscription`.
  - In `AgentDeskView::new`:
    - Load `DesktopNotificationSettings` from `settings_store` (fallback `Default`).
    - Construct `(notif_service, notif_rx) = DesktopNotificationService::new(default_desktop_notification_backend())`, set `state.desktop_notifications = DesktopNotificationState::new(settings, notif_service.permission_status())`, store `Arc::new(notif_service)`.
    - Spawn `_notif_event_pump_task` draining `notif_rx` off the UI thread and calling `view.handle_desktop_notification_action(action, cx)`.
    - Register `_window_activation_sub = cx.observe_window_activation(window, |this, window, _cx| { if window.is_window_active() { this.desktop_notifications.refresh_permission(); } })`.
  - Add helper `maybe_deliver_desktop_notification(&self, event: &DesktopNotificationEvent, cx: &App)` checking `let app_focused = cx.active_window().is_some();`, running `plan_desktop_notification(&self.state.desktop_notifications.settings, event, app_focused)`, and calling `self.desktop_notifications.deliver(payload)`.
  - Wire triggers:
    - `handle_server_ui_event`:
      - `ServerUiEvent::AgentTurnNotify { session_id, error, summary }`: if `error.is_none() && self.state.desktop_notifications.consume_queued_done_suppression(&session_id)` skip; else look up `(title, project)` and call `maybe_deliver_desktop_notification`.
      - `ServerUiEvent::HookPermissionRequested(info)`: resolve `root_id = info.effective_session_id()`, look up `(title, project)`, build permission event, call `maybe_deliver_desktop_notification`.
    - `handle_acp_event`:
      - On `AcpEvent::TurnCompleted { cancelled: false, error: None, .. }`: if `effect.dispatch_next_queued.is_some()` call `self.state.desktop_notifications.record_queued_done_suppression(&sid)`.
      - When `self.server_handle.is_none()` and `AcpEvent::TurnCompleted { cancelled: false, .. }` (and not queued-dispatched): fire `maybe_deliver_desktop_notification` directly using captured streaming summary.
      - On `AcpEvent::PermissionRequested(info)` (captured before `apply_acp_event`): resolve `root_id`, look up `(title, project)`, build permission event, call `maybe_deliver_desktop_notification`.
  - Implement `handle_desktop_notification_action(&mut self, action: DesktopNotificationAction, cx: &mut Context<Self>)`:
    - Update `self.state.desktop_notifications.apply_action(&action)`.
    - If `Some(session_id)` (clicked): `cx.activate(true)`, best-effort `let _ = self.main_window_handle.update(cx, |_, window, _| window.activate_window());`, `self.close_active_modal_without_focus(cx)`, and `self.update_selection_and_notify(cx, move |state| state.select_session_from_spotlight(&session_id))`.
    - Otherwise `cx.notify()`.
  - Implement the 4 Settings action handlers (`handle_update_desktop_notification_settings` saving to `SettingsStore`, `handle_send_test_desktop_notification`, `handle_request_desktop_notification_permission`, `handle_open_macos_notification_settings`).

- [ ] **Step 4: Run app tests to verify pass**

Run: `cargo test -p agent-desk-app notifications::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/notifications.rs crates/app/src/main.rs crates/app/src/state.rs crates/app/src/view.rs
git commit -m "feat(app): wire desktop notifications on unfocused agent events and click-to-open"
```

---

### Task 5: Fix `Settings → Notifications` Overflow Bug & Build Desktop + Mobile UI

**Files:**
- Modify: `crates/app/src/remote_access_state.rs:90-105`
- Modify: `crates/app/src/remote_access_view.rs:780-955`, `crates/app/src/remote_access_view.rs:1010-1125`, `crates/app/src/remote_access_view.rs:3075-3215`

**Interfaces:**
- Consumes:
  - `self.state.desktop_notifications` (`DesktopNotificationState`, `DesktopNotificationBadge`, `DesktopNavDotState`) (Task 4)
  - `handle_update_desktop_notification_settings`, `handle_send_test_desktop_notification`, `handle_request_desktop_notification_permission`, `handle_open_macos_notification_settings` (Task 4)
- Produces:
  - Overflow-free shared Settings pane/card/row layout (`#settings-scroll-body`, `#settings-tab-body`, `settings_section`, `settings_card`, `settings_row`)
  - Updated `SettingsTab::Notifications` description, sidebar status dot, and two-section `append_notifications_tab` (**Desktop (macOS)** + **Mobile (Web Push)**)

- [ ] **Step 1: Write failing unit tests for `SettingsTab::Notifications` metadata and UI helper state**

Add/update test in `crates/app/src/remote_access_state.rs`:

```rust
#[test]
fn notifications_tab_description_covers_desktop_and_mobile_alerts() {
    let desc = SettingsTab::Notifications.description();
    assert!(desc.contains("macOS"));
    assert!(desc.contains("Web Push"));
}
```

- [ ] **Step 2: Run targeted test to verify it fails**

Run: `cargo test -p agent-desk-app notifications_tab_description`
Expected: FAIL (old description only mentions lock-screen Web Push).

- [ ] **Step 3: Fix horizontal overflow layout chain and build redesigned `Settings → Notifications` tab**

- In `crates/app/src/remote_access_state.rs`: update `SettingsTab::Notifications.description()` to `"macOS desktop alerts when Agent Desk is unfocused, plus Mobile Web Push readiness."`.
- In `crates/app/src/remote_access_view.rs`:
  - **Fix shared overflow chain:**
    - `#settings-scroll-body` (`pane`): add `.flex().flex_col()` so child `content` (`w_full().max_w(px(720.0)).min_w_0()`) constrains width consistently.
    - `#settings-tab-body`: add `.min_w_0()`.
    - `settings_section`: add `.min_w_0()` to both outer wrapper and `head`.
    - `settings_row`: add `.min_w_0()` to outer `row` and `.min_w_0()` to trailing control container; change left column `min_w(px(180.0))` to `min_w(px(160.0))` so narrower windows wrap cleanly without clipping buttons.
  - **Update `render_settings_nav_meta` for `SettingsTab::Notifications`:**
    - Use `self.state.desktop_notifications.nav_dot(server_online)` mapped to `p.status_positive` (`Positive`), `p.accent_amber` (`Warning`), or `p.border_strong` (`Muted`).
  - **Rebuild `append_notifications_tab` with two sections:**
    1. **`Desktop (macOS)` section:**
       - Status pill driven by `self.state.desktop_notifications.badge()` (`Active` / `Permission needed` / `Blocked in macOS` / `Dev mode` / `Off`).
       - Card rows:
         - **Desktop notifications** (master switch, clickable row toggling `enabled`).
         - **Notification sound** (switch for `sound`, dimmed `opacity(0.5)` and click-disabled when `!s.enabled`).
         - **Agent completes a task** (switch for `notify_done`, dimmed/disabled when `!s.enabled`).
         - **Agent encounters an error** (switch for `notify_error`, dimmed/disabled when `!s.enabled`).
         - **Approval needed** (switch for `notify_permission`, dimmed/disabled when `!s.enabled`).
         - **Test & permissions** row with **Send test** button + contextual **Allow notifications** button (when `NotDetermined`) or **Open System Settings** button (when `Denied`).
       - Contextual footer banners (using `.w_full().min_w_0()` wrapper + `.w_full().min_w_0().flex().flex_row().items_start().gap(px(10.0))` row + `.flex_shrink_0()` icon + `.flex_1().min_w_0()` text) for `Denied`, `DevFallback`, `last_error`, and `last_notice`.
    2. **`Mobile (Web Push)` section:**
       - Existing Web Push card (`Ready`/`Offline` pill, **Open Remote Access & QR** button, HTTPS tunnel banner) updated with the exact same `.w_full().min_w_0()` + `.flex_shrink_0()` icon wrapping fix so zero text or button ever clips horizontally.

- [ ] **Step 4: Run full workspace verification gate (`AGENTS.md`)**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
*(Prepend `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if `xcode-select` points to CommandLineTools; set `NotificationTimeoutSeconds` and retry with `BypassSandbox: true` only if sandbox blocks localhost socket tests or Xcode paths.)*
Expected: 0 errors, 0 warnings, all tests pass, `agent-desk` binary builds cleanly.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/remote_access_state.rs crates/app/src/remote_access_view.rs
git commit -m "fix(app): resolve Notifications settings overflow and add macOS desktop notification controls"
```
