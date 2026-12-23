# Desktop macOS Notifications & Settings UI Fix — Design Spec

**Date:** 2026-12-23
**Status:** Draft (pending user approval)
**Scope:** Native macOS desktop notifications for coding agent events when unfocused + fixing and expanding the `Settings → Notifications` UI.

---

## 1. Intent & Why

Today, Agent Desk routes agent completions, errors, and permission prompts to a `push_tx` channel in `crates/server/src/runtime.rs`, which only delivers Mobile Web Push notifications via `PushService`. Users working on macOS who switch to another app (browser, IDE, terminal) while a coding agent is running get no desktop alert when the agent finishes, hits an error, or stops waiting for tool approval.

In addition, the existing `Settings → Notifications` tab in `crates/app/src/remote_access_view.rs` only shows a Mobile Web Push card and suffers from a horizontal overflow layout bug: an unconstrained amber HTTPS notice banner expands the card past the right edge of the Settings modal, clipping both the **Open Remote Access & QR** button and the warning text.

---

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
- Fire native macOS desktop notifications **only when Agent Desk is not focused** (`cx.active_window().is_none()`).
- Cover 3 coding agent events:
  1. **Agent completed (Done):** clean `AcpEvent::TurnCompleted { cancelled: false, error: None }` (and no immediately dispatched queued prompt keeping the session busy).
  2. **Agent error:** `AcpEvent::TurnCompleted { cancelled: false, error: Some(_) }`.
  3. **Permission approval needed:** `AcpEvent::PermissionRequested` and `ServerUiEvent::HookPermissionRequested` (covering ACP agents, CLI hooks, and Antigravity LS permissions).
- Include the session/project context and a short summary in the notification, with macOS default alert sound (configurable).
- Clicking a macOS notification brings Agent Desk to the front, closes any active modal/overlay, and navigates directly to that session (clearing incompatible sidebar filters if needed, matching Spotlight navigation).
- Persist desktop notification preferences in `SettingsStore` (`state.db`).
- Fix the horizontal overflow/clipping bug in `Settings → Notifications` (and its shared `settings_*` container chain in `crates/app/src/remote_access_view.rs`).
- Reorganize `Settings → Notifications` cleanly into two sections: **Desktop (macOS)** and **Mobile (Web Push)**, including master switch, sound switch, 3 per-event switches, permission status pill/guidance, and a **Send test** button.

### Non-Goals
- Desktop notifications for non-coding-agent alerts (`WorkflowPushAlert`, `AutomationPushAlert`, GitForge new PR/MR alerts) and intermediate Workflow-owned turns — those remain Mobile Web Push only in this iteration.
- Idle-timer detection while the Agent Desk window is actively focused, or in-app toast banners when focused.
- Cross-platform Linux/Windows desktop notification backends (this project targets macOS; non-macOS compiles cleanly with a stub `Unavailable` backend).
- Syncing desktop notification settings over the Mobile PWA REST API (desktop-only preferences; Mobile Web Push stays independent).

### Anti-Goals
- Never notify while the user is actively focused in any Agent Desk window (main or detached), except when the user explicitly clicks **Send test**.
- Never crash when running `cargo run` outside a `.app` bundle (macOS throws an Objective-C exception if `[UNUserNotificationCenter currentNotificationCenter]` is touched from an unbundled binary).
- Never block the GPUI UI thread when delivering notifications or running `osascript` fallback.
- Never add heavy third-party Rust crates (`objc2-*`, deprecated `mac-notification-sys`, etc.) when the repo already has a proven `clang -fobjc-arc` Objective-C bridge pattern in `crates/core/build.rs`.

---

## 3. Constraints

- **Crate dependency boundaries (`AGENTS.md`):**
  - `crates/core` owns settings persistence, pure notification planning/formatting logic, and the macOS Objective-C FFI backend (`UserNotifications` + `Foundation`). It must **not** depend on `gpui`, `axum`, or `AppKit`.
  - `crates/server` stays decoupled from `gpui`; it only emits a lightweight `ServerUiEvent::AgentTurnNotify` in `handle_acp_bridge_event` after `workflow_consumed` filtering (the same gate Mobile Web Push already uses) so `crates/app` never races with `WorkflowEngine` / `AcpBridgeSync`.
  - `crates/app` owns GPUI window focus detection, notification event handling (`ServerUiEvent` / fallback `AcpEvent` when embedded server is absent), click-to-open-session navigation, and the `Settings → Notifications` UI.
- **Zero new external Rust crates:** reuse `clang -fobjc-arc` in `crates/core/build.rs` (same pattern as `crates/core/src/voice/macos_stt.m`) and `std::process::Command` for the dev `osascript` fallback.
- **Pure state vs. GPUI `Render` separation:** keep `DesktopNotificationSettings`, `plan_desktop_notification`, and `DesktopNotificationState` pure Rust structs/functions testable without GPU or macOS Notification Center.
- **macOS packaging reality:**
  - Release and local `.app` builds (`scripts/package-macos.sh`) ship `Agent Desk.app` with `Contents/Info.plist` (`CFBundleIdentifier = com.agentdesk.desktop`).
  - Developer runs (`cargo run --bin agent-desk`) execute a bare Mach-O binary outside a `.app` bundle.

---

## 4. Approaches Considered

| Approach | Summary | Tradeoffs | Decision |
| --- | --- | --- | --- |
| **1. Native `UNUserNotificationCenter` ObjC bridge + dev `osascript` fallback** | Small `macos_notifications.m` compiled via `crates/core/build.rs` linking `UserNotifications.framework` + `Foundation.framework`, guarded by an `.app` bundle check; falls back to `osascript` when running outside `.app`. | Matches existing `macos_stt.m` architecture, zero new crates, native Agent Desk icon, real macOS permission status/prompt, sound, and **click-to-jump-to-session** in `.app` builds. Tradeoff: ~150 lines of ObjC; click-to-jump only works inside `.app` bundle (`cargo run` uses `osascript` fallback banner only). | **Selected** |
| **2. `osascript` (`display notification`) only** | Spawn `osascript` from Rust for every alert. | Simplest code and works identically under `cargo run`, but cannot handle click-to-jump-to-session, shows Script Editor icon instead of Agent Desk, and cannot inspect/request macOS Notification Center permissions. | Rejected |
| **3. Third-party Rust crates (`notify-rust` / `mac-notification-sys` / `objc2-user-notifications`)** | Add external crate bindings. | `mac-notification-sys`/`notify-rust` rely on deprecated `NSUserNotification` (unreliable on modern macOS); `objc2-user-notifications` pulls a large dependency graph violating YAGNI when `clang -fobjc-arc` already works in `crates/core/build.rs`. | Rejected |

---

## 5. Architecture & Detailed Design

### 5.1 Core Settings & Persistence (`crates/core`)

Add a new module `crates/core/src/desktop_notifications/` exported from `crates/core/src/lib.rs`:

- **`crates/core/src/desktop_notifications/settings.rs`:**
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  #[serde(rename_all = "camelCase")]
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
  ```
  - `Default` enables all fields (`true`) so desktop notifications work out of the box once macOS permission is granted.
  - `DesktopNotificationSettingsPatch` supports partial updates via `apply_patch(&self, patch) -> Self`, mirroring `VoiceSettings` / `VoiceSettingsPatch`.
- **`crates/core/src/settings_store.rs`:**
  - Key: `SETTING_BUCKET` (`"setting"`) / `DESKTOP_NOTIFICATION_SETTINGS_KEY` (`"desktop_notification_settings_v1"`).
  - Methods:
    - `load_desktop_notification_settings(&self) -> Result<DesktopNotificationSettings, CoreError>` (missing key or corrupt JSON falls back to `Default`).
    - `save_desktop_notification_settings(&self, settings: &DesktopNotificationSettings) -> Result<(), CoreError>`.

### 5.2 Pure Planning & Formatting Logic (`crates/core/src/desktop_notifications/mod.rs`)

- **Input event enum:**
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub enum DesktopNotificationEvent {
      AgentDone {
          session_id: String,
          session_title: String,
          project_name: String,
          summary: Option<String>,
      },
      AgentError {
          session_id: String,
          session_title: String,
          project_name: String,
          error: String,
      },
      PermissionRequested {
          session_id: String,
          perm_id: String,
          session_title: String,
          project_name: String,
          tool_name: String,
          command_preview: Option<String>,
      },
      Test {
          timestamp_ms: i64,
      },
  }
  ```
- **Output payload struct:**
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct DesktopNotificationPayload {
      pub identifier: String,
      pub title: String,
      pub subtitle: String,
      pub body: String,
      pub sound: bool,
      pub session_id: Option<String>,
  }
  ```
- **Pure planner `plan_desktop_notification(settings, event, app_focused) -> Option<DesktopNotificationPayload>`:**
  - `Test`: ignores `settings.enabled` and `app_focused` (so clicking **Send test** inside Settings always fires), uses `settings.sound`, `identifier = format!("test-{timestamp_ms}")`, `session_id = None`.
  - Non-`Test` events:
    - Return `None` if `!settings.enabled` or `app_focused == true`.
    - Return `None` if the matching per-event flag (`notify_done`, `notify_error`, `notify_permission`) is `false`.
  - **Context formatting:**
    - `subtitle` joins non-empty `project_name` and `session_title` with `" · "` (omits duplicates if both equal, falls back to whichever is non-empty, or empty string if neither).
    - Text fields collapse whitespace/newlines into single spaces and truncate safely at UTF-8 char boundaries (`MAX_BODY_CHARS = 160`, `MAX_SUBTITLE_CHARS = 80`, appending `"…"` when truncated).
    - Copy by kind:
      - **Done:** `identifier = "done-{session_id}"`, `title = "Agent completed"`, `body = truncated summary or "Session finished and is ready for review."`
      - **Error:** `identifier = "err-{session_id}"`, `title = "Agent error"`, `body = truncated error or "The agent stopped with an error."`
      - **Permission:** `identifier = "perm-{perm_id}"`, `title = "Approval needed"`, `body = "{tool_name}: {preview}"` (or `"{tool_name} requires approval."` if no preview; `"Permission required to continue."` if `tool_name` empty).
      - **Test:** `identifier = "test-{timestamp_ms}"`, `title = "Agent Desk"`, `subtitle = "Desktop notifications"`, `body = "Notifications are active on this Mac."`

### 5.3 macOS Native Bridge & Fallback (`crates/core/src/desktop_notifications/`)

- **Permission & callback types:**
  ```rust
  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub enum DesktopNotificationPermission {
      NotDetermined,
      Authorized,
      Denied,
      Provisional,
      DevFallback,
      Unavailable,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub enum DesktopNotificationAction {
      PermissionUpdated(DesktopNotificationPermission),
      Clicked { session_id: String },
      DeliveryFailed { message: String },
  }
  ```
- **Backend trait (`DesktopNotificationBackend: Send + Sync`):**
  - `permission_status(&self) -> DesktopNotificationPermission`
  - `is_bundled_app(&self) -> bool`
  - `refresh_permission(&self)`
  - `request_permission(&self)`
  - `deliver(&self, payload: DesktopNotificationPayload)`
  - `open_system_settings(&self) -> Result<(), String>`
- **Objective-C bridge (`crates/core/src/desktop_notifications/macos_notifications.m` + `macos.rs`):**
  - Compiled in `crates/core/build.rs` alongside `macos_stt.m` with `-fobjc-arc -Wall -Wextra -Werror -O2 -mmacosx-version-min=12.0`, archived into `libagent_desk_macos_notifications.a`, linked with `-framework UserNotifications` and `-framework Foundation`.
  - **Bundle safety check (`ad_notif_is_bundled_app`):** verifies `NSBundle.mainBundle.bundleURL.pathExtension` equals `"app"` (case-insensitive) AND `bundleIdentifier.length > 0`. All `UNUserNotificationCenter` calls are gated behind this check so unbundled binaries (`cargo run`, `cargo test`) never touch `UNUserNotificationCenter` and never raise an Objective-C exception.
  - **Delegate (`ADNotificationDelegate : NSObject <UNUserNotificationCenterDelegate>`):**
    - Installed once on `[UNUserNotificationCenter currentNotificationCenter]` during `ad_notif_create`.
    - `willPresentNotification:withCompletionHandler:`: if `notification.request.identifier` starts with `"test-"`, returns `UNNotificationPresentationOptionBanner | UNNotificationPresentationOptionSound` (so clicking **Send test** while Settings is focused displays a visible macOS banner); otherwise returns `0` (suppresses foreground banners).
    - `didReceiveNotificationResponse:withCompletionHandler:`: extracts `response.notification.request.content.userInfo[@"session_id"]`; if non-empty string, calls the Rust callback with `NOTIF_EVENT_CLICKED` + UTF-8 `session_id`, then invokes `completionHandler()`.
  - **Permission & delivery behavior:**
    - `ad_notif_refresh_permission`: queries `getNotificationSettingsWithCompletionHandler:` and maps `UNAuthorizationStatus` (`NotDetermined`, `Denied`, `Authorized`, `Provisional`, `Ephemeral` → `Authorized`) back via `NOTIF_EVENT_PERMISSION`.
    - `ad_notif_request_permission`: calls `requestAuthorizationWithOptions:(UNAuthorizationOptionAlert | UNAuthorizationOptionSound | UNAuthorizationOptionBadge)` and emits updated `NOTIF_EVENT_PERMISSION` on completion.
    - `ad_notif_deliver`:
      - Checks current authorization status asynchronously (`getNotificationSettingsWithCompletionHandler:`).
      - If `NotDetermined`: requests authorization once; if granted, immediately submits the `UNNotificationRequest` (so first-time users who keep default `enabled = true` get prompted cleanly and receive the notification if they allow).
      - If `Authorized` / `Provisional` / `Ephemeral`: submits `UNMutableNotificationContent` (`title`, `subtitle`, `body`, `sound = UNNotificationSound.defaultSound` when requested, `userInfo = @{ @"session_id": ... }` when present) with immediate trigger `nil`.
      - If `Denied`: emits `NOTIF_EVENT_PERMISSION(Denied)` (and for `test-*` identifiers also emits `NOTIF_EVENT_ERROR` explaining that notifications are blocked in macOS System Settings).
  - **Dev fallback (`!is_bundled_app()`):**
    - `permission_status()` returns `DesktopNotificationPermission::DevFallback`.
    - `deliver()` spawns a short-lived background thread invoking `osascript` with an argv-parameterized AppleScript (`on run argv ... display notification (item 3 of argv) with title (item 1 of argv) subtitle (item 2 of argv) ...`) so arbitrary text/quotes/newlines in titles or errors can never break or inject AppleScript. Appends `sound name "default"` when `payload.sound` is `true`.
    - `open_system_settings()` runs `open x-apple.systempreferences:com.apple.Notifications-Settings.extension` asynchronously (same in bundled and dev mode).
  - **Event channel:** Rust wrapper holds an `mpsc::Sender<DesktopNotificationAction>` inside the callback context (matching `macos_stt.rs`'s `CallbackState` lifetime/safety pattern; `ad_notif_destroy` clears delegate & detaches callback safely before freeing context).

### 5.4 Desktop App Integration (`crates/app`)

- **Pure state (`crates/app/src/notifications.rs`):**
  - `DesktopNotificationState`:
    - `settings: DesktopNotificationSettings`
    - `permission: DesktopNotificationPermission`
    - `last_error: Option<String>`
    - `last_notice: Option<String>`
  - Helper methods for applying settings patches, applying `DesktopNotificationAction`, computing UI status badge state (`Active`, `PermissionNeeded`, `Blocked`, `DevMode`, `Off`), and computing Settings sidebar dot color.
- **Initialization & Lifecycle (`crates/app/src/view.rs`):**
  - On `AgentDeskView::new`:
    - Load `DesktopNotificationSettings` from `SettingsStore` (falling back to `Default`).
    - Construct `DesktopNotificationService` (using the platform macOS backend) and keep the `Receiver<DesktopNotificationAction>`.
    - Spawn `notif_pump_task` (same pattern as `server_ui_pump_task`) waiting on `rx.recv()` off the UI thread and updating `AgentDeskView` via `this.update(cx, |view, cx| view.handle_desktop_notification_action(action, cx))`.
    - Register `cx.observe_window_activation(window, |this, window, cx| { if window.is_window_active() { this.desktop_notifications.refresh_permission(); } })` so returning from macOS System Settings refreshes the permission badge automatically.
    - Store main `AnyWindowHandle` (or `window.window_handle()`) so click callbacks can call `cx.activate(true)` and `window_handle.update(cx, |_, window, _| window.activate_window())` to unminimize/focus the window.
- **Focus check:**
  - At notification dispatch time: `let app_focused = cx.active_window().is_some();`.
  - Verified against `gpui-0.2.2/src/platform/mac/window.rs`: `MacWindow::active_window()` checks `[NSApp mainWindow]`, returning `None` when another application is frontmost or when Agent Desk windows are minimized/hidden, and `Some(...)` when any Agent Desk window (main or detached) is focused.
- **Event trigger points (`crates/server` + `crates/app`):**
  1. **Coding agent `TurnCompleted` (Done / Error) — race-free workflow suppression:**
     - **Normal mode (`self.server_handle.is_some()`):** inside `crates/server/src/runtime.rs` (`handle_acp_bridge_event`), capture the session's current streaming assistant text snippet before `guard.apply_acp_event(&event, now_ms)`. Right after `workflow_consumed` is computed (same gate used by `push_tx`), if `!workflow_consumed` and `cancelled == false`, emit a new `ServerUiEvent::AgentTurnNotify { session_id, error, summary }` over `ui_event_tx`.
     - Inside `AgentDeskView::handle_acp_event`, when `AcpEvent::TurnCompleted { cancelled: false, error: None, .. }` causes `effect.dispatch_next_queued.is_some()`, increment a per-session counter (`suppressed_queued_done: HashMap<String, usize>`) so the matching clean `ServerUiEvent::AgentTurnNotify` is consumed without firing a premature "Done" alert while the queued follow-up turn is starting.
     - Inside `AgentDeskView::handle_server_ui_event`, handle `ServerUiEvent::AgentTurnNotify { session_id, error, summary }`: if `error.is_none()` and `suppressed_queued_done` has a pending count for `session_id`, decrement and skip; otherwise look up `session_title` and `project_name` from `self.state.snapshot.sessions` (falling back to `synthetic_sessions`), build `DesktopNotificationEvent::AgentDone` or `AgentError`, pass through `plan_desktop_notification(&settings, &event, app_focused)`, and deliver if `Some(payload)`.
     - **Serverless fallback (`self.server_handle.is_none()`):** no `WorkflowEngine` is running when the embedded server is absent, so `AgentDeskView::handle_acp_event` triggers `DesktopNotificationEvent::AgentDone` / `AgentError` directly (still skipping `cancelled == true` and `effect.dispatch_next_queued.is_some()`).
     - *(Note: Automation-triggered standalone session runs—which do not go through `WorkflowEngine`—behave identically to Mobile Web Push and still notify on turn completion/error when unfocused.)*
  2. **ACP `PermissionRequested`** (inside `handle_acp_event`, right next to `captured_voice_perm`):
     - Resolve `root_id = perm.effective_session_id()`, look up `session_title` and `project_name`, extract `tool_name` and `command_preview` (`perm.summary`, trimmed if non-empty).
     - Plan and deliver `DesktopNotificationEvent::PermissionRequested`.
  3. **Hook / Antigravity LS `HookPermissionRequested`** (inside `handle_server_ui_event`, right next to voice permission handling):
     - Same `root_id`, session title/project lookup, plan and deliver `DesktopNotificationEvent::PermissionRequested`.
     - Deduplication: because `perm_id` is used in `identifier = "perm-{perm_id}"`, macOS replaces any duplicate request with the same permission ID rather than stacking duplicates.
- **Click-to-open-session (`handle_desktop_notification_action`):**
  - On `DesktopNotificationAction::Clicked { session_id }`:
    - Call `cx.activate(true)` and activate the main window (`main_window_handle.update(cx, |_, window, _| window.activate_window())`).
    - Close any open modal (`self.close_active_modal_without_focus(cx)`).
    - Select the session via `self.update_selection_and_notify(cx, move |state| state.select_session_from_spotlight(&session_id))` — which already switches `chat_view_mode` back to `Chat` if on Workflows/PRs/Extensions, clears incompatible sidebar filters if the session was hidden, and acknowledges unread completion.

### 5.5 Settings → Notifications UI Fix & Redesign (`crates/app/src/remote_access_view.rs` + `remote_access_state.rs`)

#### Root Cause & Fix of the Horizontal Overflow Bug
In `crates/app/src/remote_access_view.rs`:
- `#settings-scroll-body` (`pane`) uses `.overflow_y_scroll().overflow_x_hidden()` without `.flex().flex_col()`, and the descendant chain `#settings-tab-body` → `settings_section` → `settings_card` → footer wrapper → amber notice banner is missing `.min_w_0()` and `.w_full()`.
- As a result, the 154-character amber HTTPS warning string expands its `flex_row` banner to its unwrapped intrinsic width (~950px), stretching `settings_card` and `settings_row` past the right edge of the modal so both the **Open Remote Access & QR** button and the warning text get clipped.

**Fix:**
- Enforce `.w_full().min_w_0()` consistently across `pane` (add `.flex().flex_col()`), `content`, `#settings-tab-body`, `settings_section` (outer + header), `settings_card`, `settings_row` (outer + trailing control container with `.min_w_0()`), and all footer/notice banners.
- On notice banners with a leading icon, give the icon `.flex_shrink_0()` and the text container `.flex_1().min_w_0()` inside a `.w_full().min_w_0()` row so long text always wraps cleanly inside the card width.
- Verify no other Settings tabs regress from the shared `settings_section` / `settings_row` / `pane` fixes.

#### Redesigned `Settings → Notifications` Tab
- **Pane header (`SettingsTab::Notifications`):**
  - Title: `"Notifications"`
  - Description: `"macOS desktop alerts when Agent Desk is unfocused, plus Mobile Web Push readiness."`
- **Sidebar nav indicator (`render_settings_nav_meta`):**
  - Amber dot if desktop notifications are enabled but `permission == Denied`.
  - Green dot if desktop notifications are enabled (and not denied) OR embedded server is running for Mobile Web Push.
  - Muted border dot when both are off.
- **Section 1 — `Desktop (macOS)`:**
  - Trailing status pill: `Active` (green) / `Permission needed` (amber) / `Blocked in macOS` (red/amber) / `Dev mode` (amber) / `Off` (muted).
  - Card rows:
    1. **Desktop notifications** — master switch (`enabled`). Description: `"Send native macOS notifications when Agent Desk is not focused."`
    2. **Notification sound** — switch (`sound`), visually muted & non-interactive when master is off. Description: `"Play the default macOS alert sound with notifications."`
    3. **Agent completes a task** — switch (`notify_done`), muted when master is off. Description: `"Notify when a coding agent finishes its turn cleanly."`
    4. **Agent encounters an error** — switch (`notify_error`), muted when master is off. Description: `"Notify when a coding agent stops with an error."`
    5. **Approval needed** — switch (`notify_permission`), muted when master is off. Description: `"Notify when an agent pauses waiting for tool or command approval."`
    6. **Test & permissions** — row with buttons:
       - **Send test** (secondary/primary button; fires `DesktopNotificationEvent::Test`, shows inline notice/error feedback if delivery fails or permission is blocked).
       - Contextual button: **Allow notifications** when `permission == NotDetermined` (calls `request_permission()`), or **Open System Settings** when `permission == Denied` (opens macOS Notifications preferences).
  - Contextual card footer banner (wrapped, zero overflow):
    - Shown when `permission == Denied`: amber/red guidance explaining how to re-enable Agent Desk in **System Settings → Notifications**.
    - Shown when `permission == DevFallback`: subtle info banner explaining `cargo run` uses `osascript` fallback (banner only; install/run `Agent Desk.app` for native permissions and click-to-open-session).
    - Shown when `last_error` is `Some(...)`: concise error banner.
- **Section 2 — `Mobile (Web Push)`:**
  - Retains the existing Web Push card (status pill `Ready`/`Offline`, **Open Remote Access & QR** button, and HTTPS tunnel banner) with the fixed wrapping layout so nothing clips at any supported modal width.

---

## 6. Decisions Made (Builder Calls)

The following defaults were chosen to keep behavior predictable without extra prompts; the user may override any of them before implementation:
1. **Defaults on first run:** `enabled = true`, `sound = true`, all 3 event toggles (`notify_done`, `notify_error`, `notify_permission`) default to `true`.
2. **Permission prompt timing:** Rather than popping a cold macOS permission dialog at app launch, `UNUserNotificationCenter` requests authorization either when the user clicks **Allow notifications** / **Send test** in Settings, or on the first real notification delivery attempt while `enabled == true` and status is `NotDetermined`.
3. **Queued prompts suppression:** If a turn finishes cleanly (`error: None`) and `effect.dispatch_next_queued.is_some()` immediately starts the next queued prompt on the same session, suppress the intermediate "Done" notification until the queue actually finishes.
4. **Notification identifier strategy:** `done-{session_id}`, `err-{session_id}`, `perm-{perm_id}`, and `test-{timestamp_ms}` so stale alerts for the same session/permission replace cleanly instead of piling up.
5. **Subagent permissions:** Clicking a permission notification emitted by a subagent navigates to its root session (`PendingPermissionInfo::effective_session_id()`), matching existing desktop voice and inbox behavior.
6. **Workflow intermediate turn suppression:** To avoid spamming "Agent completed" banners on every intermediate step of a multi-step Workflow, `crates/server` emits `ServerUiEvent::AgentTurnNotify` only when `!workflow_consumed` (matching Mobile Web Push), with a direct `AcpEvent::TurnCompleted` fallback in `crates/app` when the embedded server is not running.

---

## 7. Left to the Builder

- Exact Objective-C symbol names and C-ABI struct/trampoline layout inside `macos_notifications.m` / `macos.rs` (following `macos_stt.m` / `macos_stt.rs` safety patterns).
- Exact copy refinements for subtitle/body truncation helpers and unit test fixture structure.
- Verifying visual layout of `Settings → Notifications` (plus neighboring Settings tabs) at both default and narrower window widths after fixing the `min_w_0` / flex chain.

---

## 8. Verification Plan

1. **Core unit tests (`crates/core`):**
   - `DesktopNotificationSettings` defaults, patch normalization, SQLite roundtrip, and corrupt-JSON fallback.
   - `plan_desktop_notification` matrix: unfocused vs focused, master off, each per-event toggle off, `Test` bypasses focus & master toggle, UTF-8 safe truncation, subtitle formatting with missing title/project, `perm_id` vs `session_id` identifiers.
   - Objective-C bridge compiles cleanly with `-Wall -Wextra -Werror` and `is_bundled_app()` returns `false` under `cargo test` without crashing.
2. **App unit tests (`crates/app`):**
   - `DesktopNotificationState` transitions (patch, permission updates, delivery errors, status pill & sidebar dot computation).
   - Event trigger helpers (clean Done suppressed when `dispatch_next_queued` is `Some`, cancelled turns suppressed, Error and Permission events fire when unfocused and skip when focused).
   - Click action selects target session even when hidden behind filters and switches back to `Chat` mode.
3. **Quality gate (`AGENTS.md`):**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `cargo build --bin agent-desk`
4. **Manual macOS verification:**
   - Open `Settings → Notifications`: confirm zero horizontal clipping at default and narrower window widths; verify Desktop + Mobile sections and **Send test**.
   - Test in both `cargo run` (`DevFallback` via `osascript`) and packaged `Agent Desk.app` (`UNUserNotificationCenter` permission prompt, unfocused Done/Error/Permission alert with sound, click notification → app activates and opens target session).
