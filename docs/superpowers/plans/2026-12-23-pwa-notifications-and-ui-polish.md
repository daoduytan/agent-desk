# PWA Notifications & UI Polish Plan

Spec: [2026-12-23-pwa-notifications-and-ui-polish-design.md](../specs/2026-12-23-pwa-notifications-and-ui-polish-design.md)

## Tasks

1. **Server push payload enrichment & ACP completion deduplication (`crates/server`)**
   - Add `recent_acp_completions` tracking to `ServerLiveState` (`live.rs`).
   - Add `SessionPushKind` and `build_session_push_payload` with unit tests (`routes.rs`).
   - Update `handle_acp_bridge_event` & `push_payload_for_acp_event` to use rich session metadata and record `recent_acp_completions` (`runtime.rs`).

2. **External session status-transition detection in `LsPermissionManager` (`crates/server/src/ls_poller.rs`)**
   - Write TDD unit tests for:
     - First poll seeds baseline without push/resync.
     - `Running -> Idle` emits `Done` push, persists `session_completed_at`, emits `Resync`.
     - `Running -> Error` emits `Error` push and `Resync`.
     - `Running -> Idle` suppressed when session is in `recent_acp_completions` or `stopped_subagents`.
     - `Idle -> Running` clears `session_completed_at` and emits `Resync`.
   - Implement transition tracking in `LsPermissionManager::poll_once`.

3. **PWA notification library, ToastBanner, & SW cache busting (`web/`)**
   - Write TDD tests in `web/tests/notifications.test.ts` for `stripMarkdownPreview`, `toastFromVoiceEvent`, `toastDurationMs`, and `isRecentlyFinishedSession`.
   - Implement `web/src/lib/notifications.ts` and `web/src/components/ToastBanner.tsx`.
   - Wire global toast + `unreadCompletedIds` in `web/src/App.tsx`.
   - Stamp `/*__VITE_CACHE_VERSION__*/` in `web/vite.config.ts` and update `web/public/sw.js`.

4. **PWA UI/UX polish (`web/src/components/SessionInbox.tsx`, `web/src/styles.css`)**
   - Add `"Vừa xong"` filter chip, session summary preview, unread/completed highlight badge, and quick refresh button in `SessionInbox.tsx`.
   - Polish responsive `.app-shell` (`>= 960px`), `.top-nav-row`, `.session-card`, `.toast-banner`, and fix light-theme contrast variables in `web/src/styles.css`.

5. **Rebuild `web/dist` and run all verification gates**
   - Run all `web/tests/*.test.ts` + `npm run typecheck` + `npm run build`.
   - Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`.
