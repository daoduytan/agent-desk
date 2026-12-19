# Stage 3C Remote Access, QR Code, ngrok Tunnel & Live Server Settings Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver an App-First remote access experience inside the Desktop GPUI app (`agent-desk`): crisp Retina QR code, ngrok HTTPS tunnel management, live-applied server settings persisted in `~/.agent-desk/state.db`, one-click Antigravity Hooks install/uninstall, Mobile PWA ngrok header/tunnel sync, and optional GUI launch CLI overrides.

**Architecture:** `crates/core` owns pure QR matrix encoding (`qrcode 0.14`), `AccessUrlKind::Tunnel` and `node_id` slugging, `RemoteServerSettings` in `SettingsStore`, read-only hooks inspection, `NgrokTunnelManager` with injectable `TunnelBackend`, and live `node_id` setters on `WorkflowEngine`/`AutomationEngine`. `crates/server` wraps mutable runtime settings in `Arc<RwLock<LiveServerSettings>>`, wires `NgrokTunnelManager` lifecycle into `EmbeddedServerHandle` and WS `accessUrlsUpdated`, and exposes hot apply without interrupting active sessions/workflows/automations. `web/` sends `ngrok-skip-browser-warning: true` on every request and handles `tunnel` + `accessUrlsUpdated` + `nodeName`. `crates/app` adds pure `remote_access_state.rs`, GPUI `remote_access_view.rs` with `QrCodeElement`, sidebar/Spotlight entry points, and optional CLI launch flags in `main.rs`.

**Tech Stack:** Rust 2024, `qrcode = "0.14"` (`default-features = false`), `rusqlite`, `axum`/`tokio`, `gpui = "0.2.2"`, React 19 + TypeScript + Vite (`web/`).

**Spec:** `docs/superpowers/specs/2026-12-19-stage3c-remote-access-qr-tunnel-design.md`

## Global Constraints
- Only add `qrcode = { version = "0.14", default-features = false }` in root `Cargo.toml` `[workspace.dependencies]`, consumed ONLY by `crates/core/Cargo.toml`.
- Keep dependency boundaries strictly one-way (`core` has no `gpui`/`axum`/`tokio`/`reqwest`; `server` has no `gpui`; `app` has no `tokio`/`axum`/`qrcode` directly).
- Never write to `~/.agent-manager/hub.db`; persist all new settings in `~/.agent-desk/state.db`.
- Never auto-modify `~/.gemini/config/hooks.json` on app startup; only on explicit user action.
- Mandatory TDD (`RED -> GREEN -> REFACTOR`) for every task.
- All mock TCP servers in unit tests must use `set_nonblocking(true)` + bounded deadline and return data distinct from fallback values.
- No `unwrap()`/`expect()` in production code; use `saturating_*` / `checked_*` for counters/indices.

## Review Focus
1. **Stale async tunnel callbacks after rapid toggle/stop:** Generation guard in `NgrokTunnelManager` drops callbacks from superseded `start()` / `stop()` cycles so UI never flickers back to `Running` after stopping.
2. **Special characters in PIN embedded in QR URL:** `build_phone_access_url` must RFC 3986 percent-encode `+`, `&`, `=`, `#`, `%`, spaces and insert query before any `#fragment`.
3. **Orphan `ngrok` processes & pipe deadlocks:** Unix `process_group(0)` + continuous bounded stdout/stderr draining + `kill(-pid, SIGKILL)` + `wait()` in `stop()` and `Drop`.
4. **Live `allowed_roots` enforcement across both REST routes and workflows:** Every route and `ServerWorkflowRunner` reads from shared `Arc<RwLock<Option<Vec<PathBuf>>>>`; saving a non-existent root directory is rejected cleanly without mutating active settings.
5. **Focus restoration & PIN masking inside Desktop modal:** All 4 new `ComposerView` handles are registered in `capture_previous_focus` `modal_handles`; `show_pin` defaults to `false` so PIN stays masked until user reveals or generates one.

---

### Task 1: `crates/core` — `qrcode`, `qr.rs`, `network.rs`, `settings_store.rs`, `hooks.rs`
- [ ] Add `qrcode = { version = "0.14", default-features = false }` to root `Cargo.toml` and `crates/core/Cargo.toml`; expose `pub mod qr;` and `pub mod tunnel;` in `crates/core/src/lib.rs`.
- [ ] Write failing unit tests for `qr.rs` (empty error, matrix corners, `build_phone_access_url` encoding/fragments), `network.rs` (`AccessUrlKind::Tunnel`, `access_url_priority`, `merge_tunnel_endpoint`, `slugify_node_id`), `settings_store.rs` (`RemoteServerSettings` roundtrip, validation, `~/` expansion, dedupe, `generate_access_pin`), and `hooks.rs` (`inspect_antigravity_hooks` missing/other-key/default-port/custom-port/uninstalled).
- [ ] Run `cargo test -p agent-desk-core` to confirm RED.
- [ ] Implement minimal code in `qr.rs`, `network.rs`, `settings_store.rs`, `hooks.rs`.
- [ ] Run `cargo test -p agent-desk-core` to confirm GREEN and commit.

### Task 2: `crates/core` — `tunnel.rs` & live `node_id` on Workflow/Automation engines
- [ ] Write failing unit tests for `tunnel.rs` (`parse_ngrok_json_log_line`, `parse_ngrok_api_tunnels_json`, `format_ngrok_error_hint`, mock TCP `query_ngrok_api_tunnels` with nonblocking deadline, `NgrokTunnelManager` state transitions & generation guard) and `set_node_id` tests in `workflow/engine.rs` and `automation/engine.rs`.
- [ ] Run `cargo test -p agent-desk-core` to confirm RED.
- [ ] Implement `tunnel.rs` (`TunnelState`, `TunnelBackend`, `NgrokTunnelManager`, `NgrokProcessBackend` with Unix `process_group(0)` + bounded pipe draining + startup API poller + SIGKILL cleanup) and `RwLock<String>` `node_id` with `set_node_id` in both engines.
- [ ] Run `cargo test -p agent-desk-core` to confirm GREEN and commit.

### Task 3: `crates/server` — `LiveServerSettings`, tunnel lifecycle, WS `accessUrlsUpdated`, tests
- [ ] Write failing integration tests in `crates/server/tests/http_ws_api.rs` covering live PIN enable/change/disable, live `nodeName` + `port_restart_required`, live `allowed_roots` enforcement, and fake-backend tunnel lifecycle emitting `ServerUiEvent` + WS `accessUrlsUpdated`.
- [ ] Run `cargo test -p agent-desk-server` to confirm RED.
- [ ] Update `crates/server/src/lib.rs` (`ServerConfig` fields + env + `resolve_server_config_with_precedence` + `LiveServerSettings` + `AppliedServerSettings`), `live.rs` (`WsServerMessage::AccessUrlsUpdated`), `routes.rs` & `workflow_bridge.rs` (dynamic auth, dynamic `allowed_roots`, `nodeName`), and `runtime.rs` (`NgrokTunnelManager`, `base_access_urls` re-merge, `apply_live_settings`, `start_tunnel`/`stop_tunnel`/`tunnel_state`/`live_settings`, clean shutdown, auto-start when `discover_network && auto_start_tunnel`).
- [ ] Run `cargo test -p agent-desk-server` to confirm GREEN and commit.

### Task 4: `web/` — `ngrok-skip-browser-warning`, tunnel kind, WS `accessUrlsUpdated`, `nodeName`
- [ ] Update `web/src/api.ts`, `web/src/types.ts`, `web/src/App.tsx`, and `web/src/components/SettingsSheet.tsx`.
- [ ] Run `cd web && npx tsc --noEmit && npm run build` and verify clean `web/dist/`.
- [ ] Run `cargo test -p agent-desk-server --test http_ws_api` to confirm embedded bundle still passes and commit.

### Task 5: `crates/app` — `remote_access_state.rs`, `remote_access_view.rs`, sidebar/Spotlight/CLI overrides
- [ ] Write failing unit tests in `crates/app/src/remote_access_state.rs` (priority selection, QR URL/token encoding, unprotected tunnel warning, form validation, hooks port mismatch) and `crates/app/src/main.rs` (`parse_cli_command` with `[up]`, `--port`, `--token`, `--roots`, `--name`, `--tunnel`, `=` syntax, `-psn_*`, duplicate/invalid flags, precedence check).
- [ ] Run `cargo test -p agent-desk-app` to confirm RED.
- [ ] Implement `remote_access_state.rs`, `remote_access_view.rs` (`QrCodeElement` + 2-tab `ActiveModal::RemoteAccess`), wire `state.rs`, `view.rs` (sidebar footer button + Tunnel badge, Spotlight action, focus handles, `ServerUiEvent` handlers), and `main.rs` (`GuiLaunchOverrides` + precedence resolution).
- [ ] Run `cargo test -p agent-desk-app` to confirm GREEN and commit.

### Task 6: Full 4-Gate Verification & Finalize Stage 3 Roadmap
- [ ] Run `cd web && npx tsc --noEmit && npm run build`.
- [ ] Run `cargo fmt --all -- --check`.
- [ ] Run `cargo clippy --workspace --all-targets -- -D warnings`.
- [ ] Run `cargo test --workspace`.
- [ ] Run `cargo build --bin agent-desk`.
- [ ] Mark all checkboxes `[x]` in this plan and mark **Chặng 3** complete in `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`.
- [ ] Confirm clean `git status` and commit final doc update.
