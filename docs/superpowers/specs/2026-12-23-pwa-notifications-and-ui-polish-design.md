# PWA Notifications & UI Polish Design

**Date:** 2026-12-23  
**Branch:** `feat/pwa-notifications-and-ui-polish`  
**Goal:** Bring Mobile/Web PWA session notifications and UI polish to Go reference (`../agent-manager`) parity while keeping scope focused and clean.

---

## 1. Problems Diagnosed

1. **No foreground notification on PWA when a session completes:**
   - `crates/server/src/push.rs` intentionally suppresses OS Web Push while a subscribed PWA client reports foreground presence (`visible: true`), matching Go's design where in-app Toast handles foreground alerts.
   - `web/src/App.tsx` had no global in-app Toast system, so foreground completion/error/permission events had zero visible feedback.
2. **External Antigravity IDE sessions never emitted completion/error pushes or live resyncs:**
   - `crates/server/src/runtime.rs` only sent `done`/`error` pushes on `AcpEvent::TurnCompleted`.
   - `crates/server/src/ls_poller.rs` polled snapshots every 2s for permissions only, without detecting `Running | WaitingPermission -> Idle | Error` transitions, persisting `session_completed_at`, or broadcasting `WsServerMessage::Resync`.
3. **Generic push payload copy:**
   - `runtime.rs` sent generic `"✅ Agent đã hoàn tất"` / `"Phiên làm việc đã trả lời xong."` without project name, session title, or result summary.
4. **Hardcoded Service Worker cache version:**
   - `web/public/sw.js` hardcoded `CACHE_NAME = "agent-desk-shell-v1"`, allowing mobile browsers to serve stale cached assets across builds.
5. **PWA UI/UX gaps vs Go:**
   - `.app-shell` locked to `680px` even on tablets/desktops.
   - Light theme had hardcoded dark surface colors in child cards / collapse pills / active nav pills.
   - Session cards lacked summary previews, "Vừa xong" (recently finished) filter/highlight, and unread completion state.
   - Top inbox navigation bar needed cleaner visual balance and touch ergonomics.

---

## 2. Design

### 2.1 Backend (`crates/server`)

- **`live.rs`:** Add `recent_acp_completions: HashMap<String, i64>` to `ServerLiveState` (pruned after 15s) to deduplicate ACP `TurnCompleted` events against `LsPermissionManager::poll_once`.
- **`routes.rs`:** Add `SessionPushKind` (`Done`, `Error`) and `build_session_push_payload(...)` producing Go-parity rich payloads:
  - Done: `title = "✅ Hoàn tất • 📁 {project}"`, `body = "{title} — {summary}"` (or `{title}` / fallback), `tag = "done-{session_id}"`, `url = "/#/session/{session_id}"`, `kind = "done"`.
  - Error: `title = "❌ Lỗi • 📁 {project}"`, `body = "{title} — {error}"` (or `{error}`), `tag = "err-{session_id}"`, `url = "/#/session/{session_id}"`, `kind = "error"`.
- **`runtime.rs`:** Record `recent_acp_completions` on `TurnCompleted` and resolve session project/title/summary from `ServerLiveState` (`synthetic_sessions`, `streaming_turns` / `last_completed_outputs`) when constructing completion/error push payloads.
- **`ls_poller.rs`:**
  - Add `seen_statuses: Mutex<Option<HashMap<String, SessionStatus>>>` to `LsPermissionManager` and `status_transitions: usize` to `LsPollStats`.
  - First `poll_once` seeds `seen_statuses` silently (no startup spam).
  - Subsequent `poll_once` calls detect transitions:
    - `Running | WaitingPermission -> Idle` (excluding stopped sessions and `recent_acp_completions` within 15s): persist `session_completed_at`, send `Done` push payload, flag resync.
    - `Running | WaitingPermission -> Error` (excluding `recent_acp_completions`): send `Error` push payload, flag resync.
    - `Idle | Error -> Running | WaitingPermission`: clear `session_completed_at`, flag resync.
    - Any status transition triggers `emit_metadata_resync_parts(ws_tx, ui_event_tx)` so open PWAs update live and trigger in-app toasts.

### 2.2 PWA Notifications & Service Worker (`web/`)

- **`web/src/lib/notifications.ts`:** Pure, unit-tested helpers:
  - `ToastNotice` type (`id`, `kind`, `sessionId`, `subagentId?`, `projectName`, `title`, `message`).
  - `stripMarkdownPreview(text, maxLen)` stripping markdown formatting for clean 1–2 line previews.
  - `toastFromVoiceEvent(ev, sessions, permissions)` converting `VoiceEventTracker` outputs (`completed`, `error`, `permission`) into structured `ToastNotice` objects.
  - `toastDurationMs(kind)` (`done`: 6000ms, `warn`/`error`: 7500ms).
  - `isRecentlyFinishedSession(session, nowMs, unreadCompletedIds, windowMs)` (default 30 min window).
- **`web/src/components/ToastBanner.tsx`:** Floating frosted-glass toast banner (top-center on mobile with safe-area padding, top-right on desktop `>= 960px`), clickable to jump directly to the session/subagent, keyboard accessible, with close button.
- **`web/src/App.tsx`:**
  - Wire `voiceTrackerRef` events (from both realtime WS `AcpEvent` and `onSnapshotLoaded` after `Resync`) to global `toastNotice` state + gentle `navigator.vibrate?.([80, 40, 80])`.
  - Track `unreadCompletedIds` set: mark completed sessions unread unless currently open; clear when selecting a session.
- **`web/vite.config.ts` & `web/public/sw.js`:**
  - Inject build-unique cache version into `dist/sw.js` (`/*__VITE_CACHE_VERSION__*/`) on Vite build so `activate` prunes stale caches automatically.

### 2.3 PWA UI/UX Polish (`web/`)

- **Responsive Shell:** Expand `.app-shell` on wider viewports (`>= 960px` up to `980px`) with subtle border/shadow while keeping mobile edge-to-edge.
- **Inbox Header & Nav:** Add quick refresh icon button in header row; polish `.top-nav-row` pills with consistent spacing, crisp badges, and clean light/dark contrast.
- **Session Cards & "Vừa xong" Filter:**
  - Add `"Vừa xong"` quick filter chip in `SessionInbox.tsx`.
  - Render concise 1-line cleaned `session.summary` preview when distinct from title.
  - Show subtle emerald `"Vừa xong"` badge and soft completion border on unread/recently finished sessions.
  - Replace hardcoded dark hex colors (`#14171f`, `#27272a`, `#dbeafe`) with theme CSS variables so both dark and light themes stay crisp.

---

## 3. Verification

- Rust unit tests in `crates/server`: `build_session_push_payload`, `LsPermissionManager::poll_once` status transitions & deduplication, `runtime.rs` ACP rich push payloads.
- Web unit tests in `web/tests/notifications.test.ts` plus existing `web/tests/*.test.ts`.
- `npm run typecheck && npm run build` in `web/` (confirming `web/dist/sw.js` contains stamped cache version).
- Full Cargo gates: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`.
