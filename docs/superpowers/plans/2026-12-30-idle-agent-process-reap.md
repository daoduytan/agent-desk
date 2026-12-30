# Idle Coding Agent Subprocess Reaping & Manual Stop Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Release RAM held by idle coding agent subprocesses (`opencode`, Claude, Antigravity, Codex, etc.) via both a 15-minute idle auto-reaper and a safe manual Stop button in the System Metrics popover, while preserving lazy respawn on the next turn.

**Architecture:** Capture `child.id()` in `AcpTransport`, `AcpProcess`, and `CodexClient`. Add reversible `stop_idle_process` / `reap_idle_process` primitives to `AcpManager` and `CodexManager` that close the subprocess and clear subprocess-scoped caches without setting `state.closed = true`. Coordinate PID lookup, idle reaping, and PID-targeted stop through `AgentRuntime`; run a single 60-second periodic sweep in `crates/server/src/runtime.rs`; and surface a PID-matched Stop control in the desktop System Metrics popover.

**Tech Stack:** Rust Edition 2024, Cargo workspace (`agent-desk-core`, `agent-desk-server`, `agent-desk-app`), Tokio, GPUI.

**Spec:** [2026-12-30-idle-agent-process-reap-design.md](../specs/2026-12-30-idle-agent-process-reap-design.md)

## Global Constraints

- Keep dependency direction one-way: `agent-desk-core` has no `gpui` or HTTP framework dependencies; `agent-desk-server` has no `gpui` dependency.
- Rust Edition `2024`, Cargo Workspace `resolver = "2"`, follow `AGENTS.md` TDD and verification gates (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`).
- Production code returns `Result<T, E>` cleanly; no `unwrap()`/`expect()` outside `#[cfg(test)]`.
- Never hold a manager state mutex while calling `proc.close()` or joining threads.
- Match subprocesses strictly by OS PID (`child.id()`), never by process name string (`"opencode"`).
- Default auto-reap threshold: `15 * 60` seconds idle, checked every `60` seconds.
- Manual Stop button is safe-only: disabled when the owning agent is busy (`!is_idle`).

## Review Focus

- **Re-entry race during `stop_idle_process` / `reap_idle_process`:** A turn starting concurrently must not see a stale `loaded_sessions` entry or have its brand-new `proc` closed; check idle state and take `proc` atomically under the mutex, then call `proc.close()` after dropping the lock.
- **Turn completion or error leaving `last_activity_at` unset/stale:** If `last_activity_at` is not refreshed when a turn finishes or fails, a long-running turn could be reaped immediately on completion; refresh `last_activity_at` on spawn, turn start, turn end (success/cancel/error), and permission add/resolve.
- **Subprocess with `initializing_proc` or `closing_sessions` in flight:** Reaping during handshake or `session/close` breaks in-flight RPC; treat `initializing_proc.is_some()`, `!closing_sessions.is_empty()`, and `!startup_cancels.is_empty()` as busy in `AcpManager`.
- **PID reuse or non-agent subprocess in System Metrics popover:** Helper processes (`caffeinate`, `cloudflared`, `git`) must never show a Stop button, and a PID no longer owned by any manager must return `Ok(false)` gracefully instead of killing anything.
- **Duplicate auto-reap sweeps:** Placing periodic sweeps in both `app` and `server` would double-poll; run the single sweep inside `crates/server/src/runtime.rs` tied to its shutdown receiver.

---

### Task 1: Expose subprocess `pid()` on `AcpTransport`, `AcpProcess`, and `CodexClient`

**Files:**
- Modify: `crates/core/src/acp/client.rs`
- Modify: `crates/core/src/codex/client.rs`
- Modify: existing `AcpTransport { ... }` literals in tests (`crates/core/src/acp/client.rs`, `crates/core/src/acp/manager.rs`, `crates/core/src/codex/manager.rs`, `crates/core/src/agent_runtime.rs`, `crates/core/src/handoff.rs`, `crates/server/src/pr_review_runner.rs`, `crates/server/src/workflow_bridge.rs`, `crates/server/tests/gitforge_api.rs`, `crates/server/tests/http_ws_api.rs`, `crates/app/src/state.rs`)

**Interfaces:**
- Consumes: `std::process::Child::id(&self) -> u32`
- Produces:
  - `pub pid: Option<u32>` on `AcpTransport`
  - `pub fn pid(&self) -> Option<u32>` on `AcpProcess`
  - `pub fn pid(&self) -> Option<u32>` on `CodexClient`

- [ ] **Step 1: Write failing tests for `pid()` propagation**

Add unit tests:
- `acp_process_exposes_transport_pid` in `crates/core/src/acp/client.rs` verifying `AcpProcess::pid()` returns `Some(4242)` when `transport.pid = Some(4242)` and `None` when `transport.pid = None`.
- `codex_client_exposes_transport_pid` in `crates/core/src/codex/client.rs` verifying `CodexClient::pid()` returns `Some(5151)` when `transport.pid = Some(5151)` and `None` when `transport.pid = None`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-core acp_process_exposes_transport_pid codex_client_exposes_transport_pid`
Expected: FAIL (missing `pid` field/method).

- [ ] **Step 3: Implement `pid` on `AcpTransport`, `AcpProcess`, and `CodexClient`**

- Add `pub pid: Option<u32>` to `AcpTransport` (and include `.field("pid", &self.pid)` in `Debug`).
- In `DefaultAcpStarter::start_with_env`, capture `let pid = Some(child.id());` before moving `child` into the `shutdown` closure and pass it into `AcpTransport`.
- Store `pid: Option<u32>` on `AcpProcess` inner state and expose `pub fn pid(&self) -> Option<u32>`.
- Store `pid: Option<u32>` on `CodexClient` inner state and expose `pub fn pid(&self) -> Option<u32>`.
- Set `pid: None` on the existing mock `AcpTransport { ... }` test literals.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p agent-desk-core acp_process_exposes_transport_pid codex_client_exposes_transport_pid`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/acp/client.rs crates/core/src/codex/client.rs crates/core/src/acp/manager.rs crates/core/src/codex/manager.rs crates/core/src/agent_runtime.rs crates/core/src/handoff.rs crates/server/src/pr_review_runner.rs crates/server/src/workflow_bridge.rs crates/server/tests/gitforge_api.rs crates/server/tests/http_ws_api.rs crates/app/src/state.rs
git commit -m "feat(core): expose subprocess pid on AcpProcess and CodexClient"
```

---

### Task 2: Add reversible idle stop and reaping to `AcpManager` and `CodexManager`

**Files:**
- Modify: `crates/core/src/acp/manager.rs`
- Modify: `crates/core/src/codex/manager.rs`

**Interfaces:**
- Consumes: `AcpProcess::pid(&self) -> Option<u32>`, `CodexClient::pid(&self) -> Option<u32>`
- Produces (on both `AcpManager` and `CodexManager`):
  - `pub fn process_pid(&self) -> Option<u32>`
  - `pub fn is_process_idle(&self) -> bool`
  - `pub fn stop_idle_process(&self) -> Result<bool, CoreError>`
  - `pub fn reap_idle_process(&self, max_idle: Duration) -> bool`

- [ ] **Step 1: Write failing tests for idle tracking, safe stop, reaping, and lazy respawn**

In `crates/core/src/acp/manager.rs`:
- `stop_idle_process_closes_idle_proc_and_respawns_on_next_turn`: starts a session, completes turn, calls `stop_idle_process()` → returns `Ok(true)`, `process_pid()` becomes `None`, subprocess shutdown callback fires once, then sending a new turn spawns a second subprocess and succeeds.
- `stop_idle_process_rejects_when_busy_and_keeps_proc_alive`: while a turn is active or a permission is pending, `stop_idle_process()` returns `Err(_)`, `is_process_idle()` is `false`, and the subprocess stays alive.
- `reap_idle_process_respects_timeout_and_idle_state`: does not reap before `max_idle` elapses; does not reap when busy; reaps once idle past `max_idle` and returns `true`; returns `false` when already stopped.
- `reap_idle_process_skips_when_closing_or_initializing`: verifies `closing_sessions` or `initializing_proc` prevents reaping.

In `crates/core/src/codex/manager.rs`:
- `stop_idle_process_closes_idle_codex_proc_and_respawns`: same lifecycle check (stop when idle → `Ok(true)`, clears `loaded_threads`, leaves `closed == false`, respawns cleanly on next turn).
- `stop_idle_process_and_reap_skip_when_codex_busy`: verifies active turn or pending permission prevents stop/reap.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-core stop_idle_process reap_idle_process`
Expected: FAIL (methods not defined).

- [ ] **Step 3: Implement idle tracking, `process_pid`, `is_process_idle`, `stop_idle_process`, and `reap_idle_process`**

- Add `last_activity_at: Option<Instant>` to `ManagerState` in both `acp/manager.rs` and `codex/manager.rs`.
- Update `last_activity_at = Some(Instant::now())` when storing `proc`, when inserting/removing `active_turns`, and when inserting/removing `pending_permissions`.
- Define a pure helper `is_state_idle(state: &ManagerState) -> bool` on each manager checking:
  - `AcpManager`: `state.proc.is_some() && state.initializing_proc.is_none() && state.active_turns.is_empty() && state.pending_permissions.is_empty() && state.closing_sessions.is_empty() && state.startup_cancels.is_empty()`.
  - `CodexManager`: `state.proc.is_some() && state.active_turns.is_empty() && state.pending_permissions.is_empty()`.
- `stop_idle_process(&self) -> Result<bool, CoreError>`:
  - If `state.closed || shutting_down` or `state.proc.is_none()`: return `Ok(false)`.
  - If `!is_state_idle(&state)`: return `Err(CoreError::Acp("agent subprocess is busy".to_string()))`.
  - Take `state.proc`, clear subprocess-scoped caches (`loaded_sessions`, `session_models`, `session_model_catalogs`, `session_projects` in ACP; `loaded_threads`, `session_projects` in Codex), clear `last_activity_at = None`, notify `closing_cv` (ACP), do **not** set `state.closed = true`, drop lock, then call `proc.close()`.
- `reap_idle_process(&self, max_idle: Duration) -> bool`:
  - Under lock, return `false` if `closed`, `shutting_down`, `!is_state_idle(&state)`, or `state.last_activity_at.is_none_or(|t| t.elapsed() < max_idle)`.
  - Perform the same take/clear/unlock/`proc.close()` sequence and return `true`.
- Note: in `AcpManager::shutdown()`, keep existing behavior (sets `state.closed = true`).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p agent-desk-core stop_idle_process reap_idle_process`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/acp/manager.rs crates/core/src/codex/manager.rs
git commit -m "feat(core): support reversible idle stop and reap in ACP and Codex managers"
```

---

### Task 3: Coordinate PID inspection, reaping, and stop in `AgentRuntime`

**Files:**
- Modify: `crates/core/src/agent_runtime.rs`

**Interfaces:**
- Consumes: `process_pid()`, `is_process_idle()`, `stop_idle_process()`, `reap_idle_process(Duration)` from Task 2
- Produces:
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub struct AgentProcessInfo { pub agent_type: String, pub pid: u32, pub is_idle: bool }`
  - `pub fn running_process_infos(&self) -> Vec<AgentProcessInfo>`
  - `pub fn stop_idle_process_by_pid(&self, pid: u32) -> Result<bool, CoreError>`
  - `pub fn reap_idle_processes(&self, max_idle: Duration) -> usize`

- [ ] **Step 1: Write failing tests in `crates/core/src/agent_runtime.rs`**

Add `runtime_running_process_infos_stop_by_pid_and_reap`:
- With two active managers holding distinct mock PIDs (e.g. `1001`, `1002`), `running_process_infos()` returns both entries with accurate `pid` and `is_idle`.
- `stop_idle_process_by_pid(9999)` returns `Ok(false)` without touching either manager.
- `stop_idle_process_by_pid(1001)` stops only manager `1001` and returns `Ok(true)`, leaving `1002` running.
- `reap_idle_processes(Duration::ZERO)` reaps the remaining idle manager and returns `1`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p agent-desk-core runtime_running_process_infos_stop_by_pid_and_reap`
Expected: FAIL (struct/methods not defined).

- [ ] **Step 3: Implement `AgentProcessInfo` and the three `AgentRuntime` methods**

Iterate over `self.managers()` (with each manager's agent type label) plus `self.inner.codex` (label `"codex"`). Match `pid` strictly by `process_pid() == Some(pid)`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p agent-desk-core runtime_running_process_infos_stop_by_pid_and_reap`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/agent_runtime.rs
git commit -m "feat(core): coordinate idle process inspection, reap, and stop in AgentRuntime"
```

---

### Task 4: Add periodic idle-agent auto-reap loop in `agent-desk-server`

**Files:**
- Modify: `crates/server/src/runtime.rs`

**Interfaces:**
- Consumes: `AgentRuntime::reap_idle_processes(Duration) -> usize`, existing `wait_for_shutdown` helper in `crates/server/src/runtime.rs`
- Produces:
  - `pub const IDLE_AGENT_REAP_TIMEOUT: Duration = Duration::from_secs(15 * 60);`
  - `pub const IDLE_AGENT_REAP_INTERVAL: Duration = Duration::from_secs(60);`

- [ ] **Step 1: Write failing test in `crates/server/src/runtime.rs`**

Add `idle_agent_reap_constants_and_helper_reap_idle_runtime` verifying:
- `IDLE_AGENT_REAP_TIMEOUT == Duration::from_secs(15 * 60)`
- `IDLE_AGENT_REAP_INTERVAL == Duration::from_secs(60)`
- The extracted sweep step invokes `acp.reap_idle_processes(max_idle)` on a blocking task and returns cleanly without panicking when `runtime` has no active subprocesses.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p agent-desk-server idle_agent_reap_constants_and_helper_reap_idle_runtime`
Expected: FAIL (constants/helper not defined).

- [ ] **Step 3: Spawn the single auto-reap loop in `crates/server/src/runtime.rs`**

Alongside the existing periodic `tokio::spawn` sweep in `runtime.rs` (near line 1844), spawn a loop that clones `shutdown_rx` and `acp`, sleeps `IDLE_AGENT_REAP_INTERVAL` inside `tokio::select! { _ = tokio::time::sleep(...) => {}, _ = wait_for_shutdown(&mut reap_shutdown_rx) => break }`, and calls `tokio::task::spawn_blocking(move || acp.reap_idle_processes(IDLE_AGENT_REAP_TIMEOUT)).await`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p agent-desk-server idle_agent_reap_constants_and_helper_reap_idle_runtime`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add crates/server/src/runtime.rs
git commit -m "feat(server): auto-reap idle coding agent subprocesses every 60s"
```

---

### Task 5: Add manual Stop control to the System Metrics popover

**Files:**
- Modify: `crates/app/src/system_metrics_state.rs`
- Modify: `crates/app/src/system_metrics_view.rs`
- Modify: `crates/app/src/view.rs` (add `handle_stop_idle_agent_process(pid: u32, cx: &mut Context<Self>)` and pass `agent_processes` snapshot into popover render / refresh)

**Interfaces:**
- Consumes: `AgentRuntime::running_process_infos() -> Vec<AgentProcessInfo>`, `AgentRuntime::stop_idle_process_by_pid(u32) -> Result<bool, CoreError>`
- Produces:
  - `pub enum ChildProcessActionState { None, Idle { agent_type: String }, Busy { agent_type: String } }` (in `system_metrics_state.rs`)
  - `pub fn resolve_child_action(pid: u32, agent_processes: &[AgentProcessInfo]) -> ChildProcessActionState`
  - `handle_stop_idle_agent_process(&mut self, pid: u32, cx: &mut Context<Self>)` on `AgentDeskView`

- [ ] **Step 1: Write failing tests in `crates/app/src/system_metrics_state.rs`**

Add `resolve_child_action_matches_exact_pid_and_idle_state`:
- PID not in `agent_processes` → `ChildProcessActionState::None` (e.g. `caffeinate`, `cloudflared`, `git`).
- PID matched with `is_idle: true` → `ChildProcessActionState::Idle { agent_type }`.
- PID matched with `is_idle: false` → `ChildProcessActionState::Busy { agent_type }`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p agent-desk-app resolve_child_action_matches_exact_pid_and_idle_state`
Expected: FAIL (type/function not defined).

- [ ] **Step 3: Implement `ChildProcessActionState`, popover Stop button, and click handler**

- In `crates/app/src/system_metrics_state.rs`: add `ChildProcessActionState` and `resolve_child_action`.
- In `crates/app/src/system_metrics_view.rs`:
  - Pass `&[AgentProcessInfo]` from `self.acp.running_process_infos()` into `render_child_process_row`.
  - For `ChildProcessActionState::None`: render row as before (no button).
  - For `ChildProcessActionState::Idle`: render compact `Stop` button matching existing negative/ghost theme tokens; clicking stops propagation and calls `this.handle_stop_idle_agent_process(pid, cx)`.
  - For `ChildProcessActionState::Busy`: render disabled `Busy` pill (non-clickable).
- In `crates/app/src/view.rs`: implement `handle_stop_idle_agent_process` calling `acp.stop_idle_process_by_pid(pid)` on `cx.background_executor()`, storing any `Err` in `view.state.load_error`, then triggering a System Metrics resample and `cx.notify()`.

- [ ] **Step 4: Run tests and full verification gate**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
Expected: 0 errors, 0 warnings, all tests pass, `agent-desk` builds cleanly.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/system_metrics_state.rs crates/app/src/system_metrics_view.rs crates/app/src/view.rs
git commit -m "feat(app): add safe Stop button for idle agent subprocesses in metrics popover"
```
