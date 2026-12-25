# Session Item Lifecycle Status Picker & `None` Default Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add `None` (unset) as the default session lifecycle state across `core`, `server`, `app`, and `web`, and add a clickable lifecycle status picker plus a `Status` action in the session item menu on both GPUI desktop and Web PWA.

**Architecture:** Change `Session::lifecycle_state` from `SessionLifecycleState` to `Option<SessionLifecycleState>` (default `None`) so it matches the existing SQLite `session_lifecycle` bucket format and Go's `SessionLifecycleState | null` without a DB migration. Layer the clickable card icon (hidden when `None`, shown when `Some(_)`) and the session-item menu `Status` action (available even when `None`) onto the existing `set_session_lifecycle` backend and `setSessionLifecycle` web API.

**Tech Stack:** Rust (Edition 2024, Cargo workspace, GPUI, Axum, SQLite), TypeScript / React (Vite PWA in `web/`)

**Spec:** [2026-12-25-session-item-lifecycle-status-design.md](../specs/2026-12-25-session-item-lifecycle-status-design.md)

## Global Constraints

- Dependency boundaries: `crates/core` must not depend on `gpui` or `axum`/`hyper`; `crates/server` must not depend on `gpui`.
- No database schema migration: SQLite `session_lifecycle` already treats absent rows and `""` as `None`.
- Keep `SessionLifecycleState` as the 4 concrete states (`Active`, `OnHold`, `Complete`, `Dropped`); do not add a `None` enum variant.
- Do not change `SessionStatus` (runtime execution status).
- Child/sub-session rows remain static lifecycle icon only when set (no click trigger, matching Go `SessionThreadRow`).
- Verification gates must pass with 0 errors and 0 warnings: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`, and `web/` build (`npm run build`).
- Never hardcode `DEVELOPER_DIR` into `.cargo/config.toml` or source code.

## Review Focus

- Deserializing legacy session JSON missing `lifecycleState` or with `"lifecycleState": null` must produce `None` (never silently coerce to `Active`).
- Setting `"active"` explicitly must stay `Some(SessionLifecycleState::Active)` and be distinguishable from `None` (the card icon must be visible for `Active` when explicitly set).
- Clicking the lifecycle icon on a session item must stop propagation and never open/select the session.
- Selecting `Clear state` (`""`) on a session already in `None` must be a safe no-op or succeed cleanly without error.
- Sessions with `lifecycle_state == None` must not appear when a specific lifecycle filter chip (`Active`, `On Hold`, `Complete`, `Dropped`) is active, and must appear when no lifecycle filter is active.

---

### Task 1: `Option<SessionLifecycleState>` in `agent-desk-core`

**Files:**
- Modify: `crates/core/src/models.rs`
- Modify: `crates/core/src/metadata.rs`
- Modify: `crates/core/src/agent_store.rs`
- Modify: `crates/core/src/workspace.rs`
- Modify: `crates/core/src/hub_reader.rs`

**Interfaces:**
- Produces:
  - `Session::lifecycle_state: Option<SessionLifecycleState>` (with `#[serde(default)]`)
  - `set_session_lifecycle(store: &MetadataStore, session_id: &str, raw_state: &str) -> Result<Option<SessionLifecycleState>, MetadataError>`

- [ ] **Step 1: Update unit tests in `crates/core/src/models.rs` and `crates/core/src/metadata.rs` to expect `None` as default and `Ok(None)` when clearing**

Update assertions in `crates/core/src/models.rs` so missing/null `lifecycleState` deserializes to `None` while non-null `"on_hold"`, `"complete"`, `"dropped"`, `"active"` deserialize to `Some(...)`. Update `crates/core/src/metadata.rs` tests so:
- `set_session_lifecycle(&store, "s-agy", "")` returns `Ok(None)` and sets `s_agy.lifecycle_state` to `None`.
- `set_session_lifecycle(&store, "s-agy", "active")` persists `Some(SessionLifecycleState::Active)` distinctly from `None`.
- Synthetic session without override has `lifecycle_state == None`.

- [ ] **Step 2: Run core tests to verify they fail**

Run: `cargo test -p agent-desk-core models:: metadata::`
Expected: FAIL with type mismatch (`SessionLifecycleState` vs `Option<SessionLifecycleState>`).

- [ ] **Step 3: Change `Session::lifecycle_state` and `set_session_lifecycle` in `crates/core`**

- `crates/core/src/models.rs`: change `pub lifecycle_state: SessionLifecycleState` to `#[serde(default)] pub lifecycle_state: Option<SessionLifecycleState>`.
- `crates/core/src/metadata.rs`:
  - In override application (around line 215): assign `sess.lifecycle_state = lifecycle_opt;` instead of `lifecycle_opt.unwrap_or(SessionLifecycleState::Active)`.
  - In `set_session_lifecycle`: change return type to `Result<Option<SessionLifecycleState>, MetadataError>`, mapping `"" => (None, None)` and each valid state `"active" | "on_hold" | "complete" | "dropped"` to `(Some(s), Some(s))`.
- `crates/core/src/agent_store.rs`: initialize `lifecycle_state: None`.
- `crates/core/src/workspace.rs`: initialize `lifecycle_state: None` and apply `hub_data.session_lifecycles.get(&sess.id)` as `Some(lifecycle)`.

- [ ] **Step 4: Run core tests to verify they pass**

Run: `cargo test -p agent-desk-core`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/models.rs crates/core/src/metadata.rs crates/core/src/agent_store.rs crates/core/src/workspace.rs crates/core/src/hub_reader.rs
git commit -m "feat(core): support Option<SessionLifecycleState> defaulting to None"
```

---

### Task 2: Propagate `Option<SessionLifecycleState>` in `agent-desk-server`

**Files:**
- Modify: `crates/server/src/live.rs`
- Modify: `crates/server/src/routes.rs`

**Interfaces:**
- Consumes: `Session::lifecycle_state: Option<SessionLifecycleState>`, `set_session_lifecycle(...) -> Result<Option<SessionLifecycleState>, MetadataError>` from Task 1.
- Produces: `PUT /api/sessions/:id/lifecycle` returns `Session` with `lifecycleState: "active" | "on_hold" | "complete" | "dropped" | null`.

- [ ] **Step 1: Add/update tests in `crates/server/src/live.rs` and `crates/server/src/routes.rs`**

Update synthetic session assertions in `live.rs` to expect `None` by default, and update `routes.rs` tests to expect `Some(SessionLifecycleState::OnHold)` when overridden and assert clearing with `state: ""` sets `lifecycleState` to `null` (and `active` sets `"active"`).

- [ ] **Step 2: Run server tests to verify they fail**

Run: `cargo test -p agent-desk-server live:: routes::`
Expected: FAIL with type mismatch (`SessionLifecycleState` vs `Option<SessionLifecycleState>`).

- [ ] **Step 3: Update `crates/server/src/live.rs` and `crates/server/src/routes.rs`**

Initialize synthetic sessions with `lifecycle_state: None` in `live.rs`. Confirm `set_session_lifecycle_handler` in `routes.rs` forwards `body.state.unwrap_or_default()` (which is `""` when omitted or null) cleanly into `set_session_lifecycle`.

- [ ] **Step 4: Run server tests to verify they pass**

Run: `cargo test -p agent-desk-server`
Expected: PASS (use `BypassSandbox: true` with `NotificationTimeoutSeconds` if localhost TCP is blocked).

- [ ] **Step 5: Commit**

```bash
git add crates/server/src/live.rs crates/server/src/routes.rs
git commit -m "feat(server): preserve None lifecycle state in live sessions and API"
```

---

### Task 3: Adapt `agent-desk-app` helpers, filters & chat header to `Option<SessionLifecycleState>`

**Files:**
- Modify: `crates/app/src/view.rs`
- Modify: `crates/app/src/chat_view.rs`
- Modify: `crates/app/src/inbox_state.rs`
- Modify: `crates/app/src/menu_nav_view.rs`

**Interfaces:**
- Consumes: `Session::lifecycle_state: Option<SessionLifecycleState>`, `set_session_lifecycle(...) -> Result<Option<SessionLifecycleState>, MetadataError>`.
- Produces:
  - `pub fn lifecycle_label(state: Option<SessionLifecycleState>) -> &'static str` (`None => "State"`, `Some(s) => "Active" | "On Hold" | "Complete" | "Dropped"`)
  - `pub(crate) fn lifecycle_api_value(state: Option<SessionLifecycleState>) -> &'static str` (`None => ""`, `Some(s) => s.as_str()`)
  - Chat header `ActiveHeaderPopover::Lifecycle` includes **Clear state** (`""` -> `None`) when the session currently has `Some(_)`.

- [ ] **Step 1: Update unit tests in `crates/app/src/view.rs` and `crates/app/src/inbox_state.rs`**

- `view.rs`: assert `lifecycle_label(None) == "State"` and `lifecycle_label(Some(...))` returns the 4 English labels; assert `lifecycle_api_value(None) == ""`.
- `inbox_state.rs`: update test fixture `lifecycle_state: None`, and add test confirming a `None` session is excluded when `state.toggle_lifecycle(SessionLifecycleState::Active)` is active and included when no lifecycle filter is set.

- [ ] **Step 2: Run app unit tests to verify they fail**

Run: `cargo test -p agent-desk-app inbox_state:: lifecycle_label`
Expected: FAIL with type mismatch.

- [ ] **Step 3: Update helpers, filters, `menu_nav_view.rs`, and `chat_view.rs`**

- `crates/app/src/view.rs`: update `lifecycle_label` and `lifecycle_api_value` signatures to take `Option<SessionLifecycleState>`. In `ActiveHeaderPopover::Lifecycle`, match `sess.lifecycle_state == Some(lc)` and add a **Clear state** row when `sess.lifecycle_state.is_some()` that submits `""`.
- `crates/app/src/chat_view.rs`: pass `sess.lifecycle_state` (now `Option<SessionLifecycleState>`) into `lifecycle_label(...)`.
- `crates/app/src/inbox_state.rs`: ensure lifecycle filter checks `sess.lifecycle_state == Some(lc)`.
- `crates/app/src/menu_nav_view.rs`: align keyboard nav items for `ActiveHeaderPopover::Lifecycle` with the clear option when present.

- [ ] **Step 4: Run app tests to verify they pass**

Run: `cargo test -p agent-desk-app`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/view.rs crates/app/src/chat_view.rs crates/app/src/inbox_state.rs crates/app/src/menu_nav_view.rs
git commit -m "feat(app): adapt lifecycle helpers, filters, and header popover to None"
```

---

### Task 4: GPUI desktop session item clickable lifecycle icon & `Status` menu action

**Files:**
- Modify: `crates/app/src/inbox_state.rs`
- Modify: `crates/app/src/inbox_view.rs`
- Modify: `crates/app/src/view.rs`

**Interfaces:**
- Consumes: `lifecycle_api_value(Option<SessionLifecycleState>)`, `set_session_lifecycle` action in `view.rs`.
- Produces:
  - `SessionMenuAction::Status` inside `SessionMenuAction` and `build_session_context_menu_items`.
  - Session-item lifecycle popover state in `AgentDeskView` (or `SessionLifecyclePopoverState { session_id, anchor, show_clear }`).

- [ ] **Step 1: Write failing unit tests in `crates/app/src/inbox_state.rs`**

Add a test verifying `build_session_context_menu_items` includes `SessionMenuAction::Status` for a session (both when `lifecycle_state` is `None` and when `Some(_)`).

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p agent-desk-app inbox_state::`
Expected: FAIL because `SessionMenuAction::Status` does not exist yet.

- [ ] **Step 3: Implement `SessionMenuAction::Status`, clickable card icon, and lifecycle popover in `crates/app`**

- `crates/app/src/inbox_state.rs`: add `SessionMenuAction::Status` variant and include it in `build_session_context_menu_items` with label `"Status"` and icon `IconName::CircleDot`.
- `crates/app/src/view.rs`:
  - Add popover state for the session-item lifecycle picker (`session_id`, `anchor: Point<Pixels>`).
  - Add helper method `open_session_lifecycle_popover(&mut self, session_id: String, anchor: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>)` and `close_session_lifecycle_popover`.
  - Render the popover overlay with the 4 `SessionLifecycleState` options (checkmark on current) plus a divider and **Clear state** when `sess.lifecycle_state.is_some()`. Selecting an option calls the existing `set_session_lifecycle` persistence flow (`""` for Clear state) and closes the popover.
- `crates/app/src/inbox_view.rs`:
  - Root session cards: when `let Some(lc) = sess.lifecycle_state`, wrap the icon in a clickable `div().id(...)` button with `cx.stop_propagation()` that calls `this.open_session_lifecycle_popover(sid, event.position(), window, cx)`. When `None`, render no lifecycle icon.
  - Child/sub-session rows: render the static icon only when `let Some(lc) = sess.lifecycle_state` (no click handler).
  - Handle `SessionMenuAction::Status` by capturing the menu anchor position, closing the context menu, and calling `open_session_lifecycle_popover`.

- [ ] **Step 4: Run app tests and verify build**

Run: `cargo test -p agent-desk-app && cargo build --bin agent-desk`
Expected: PASS and build succeeds with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/inbox_state.rs crates/app/src/inbox_view.rs crates/app/src/view.rs
git commit -m "feat(app): add clickable lifecycle picker and Status menu action on session items"
```

---

### Task 5: Web PWA `SessionLifecycleState | null`, clickable card icon & `...` menu `Status` action

**Files:**
- Modify: `web/src/types.ts`
- Modify: `web/src/components/SessionInbox.tsx`
- Modify: `web/src/components/SessionDetail.tsx`
- Modify: `web/src/styles.css`

**Interfaces:**
- Consumes: `setSessionLifecycle(sessionId: string, state: SessionLifecycleState | "")` (existing API client), `PUT /api/sessions/:id/lifecycle`.
- Produces: `Session.lifecycleState: SessionLifecycleState | null`, clickable card icon popover, and session item `...` menu with `Status` submenu/picker.

- [ ] **Step 1: Update `web/src/types.ts` and `web/src/components/SessionDetail.tsx`**

- `web/src/types.ts`: change `Session.lifecycleState` to `SessionLifecycleState | null`. Update `getLifecycleLabel` so `null`/`undefined` returns `"Chưa đặt"` instead of `LIFECYCLE_LABELS.active`.
- `web/src/components/SessionDetail.tsx`: ensure the lifecycle pill and clear button handle `session.lifecycleState === null` cleanly (show unset state when `null`, clear button sends `""`).

- [ ] **Step 2: Add clickable lifecycle icon popover & `...` menu `Status` action in `web/src/components/SessionInbox.tsx` and styles in `web/src/styles.css`**

- On root session cards (not `opts.isChild`):
  - When `session.lifecycleState` is non-null, render a clickable icon button right before the title that stops event propagation (`e.stopPropagation()`) and opens a compact popover with the 4 `SESSION_LIFECYCLE_ORDER` options plus **Bỏ trạng thái (None)** (`""`).
  - When `session.lifecycleState` is `null`, hide the icon before the title and do not render a `lifecycle-tag` badge.
  - Add a compact `...` menu button on the session card header (`session-card-top-right`) that stops propagation and opens a small dropdown containing a **Trạng thái (Status)** action (opening the same 4 states + Clear state when set).
- On child rows (`opts.isChild`): show the static lifecycle tag/icon only when non-null (no click picker).
- Close any open popover/menu on outside click, `Escape`, or after selecting a state.
- Update `lifecycle-tag` display condition from `session.lifecycleState !== "active"` to `Boolean(session.lifecycleState)` so explicitly set `"active"` shows its icon/indicator consistently with Go.
- Add clean minimal styles for the card icon button, menu button, and lifecycle popover in `web/src/styles.css`.

- [ ] **Step 3: Build Web PWA and run full workspace verification gates**

Run:
```bash
cd web && npm run build
```
Then at repo root:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
Expected: All pass with 0 errors and 0 warnings.

- [ ] **Step 4: Commit**

```bash
git add web/src/types.ts web/src/components/SessionInbox.tsx web/src/components/SessionDetail.tsx web/src/styles.css
git commit -m "feat(web): support None lifecycle state and session item status picker"
```

---

## Self-Review Check
- Spec coverage: Every requirement from `2026-12-25-session-item-lifecycle-status-design.md` maps to Tasks 1–5 (`Option<SessionLifecycleState>` default `None`, no DB migration, clickable card icon hidden when `None`, `Status` action in session item menu, static icon on child rows, chat header clear, both GPUI desktop and Web PWA).
- Type consistency: `Session::lifecycle_state: Option<SessionLifecycleState>`, `set_session_lifecycle(...) -> Result<Option<SessionLifecycleState>, MetadataError>`, `SessionMenuAction::Status`, and `Session.lifecycleState: SessionLifecycleState | null` are used consistently across all tasks.
- Verification gates: Full `fmt`, `clippy`, `test`, `build`, and `web` build are included in Task 5.
