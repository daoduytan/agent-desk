# Session Item Lifecycle Status Picker & `None` Default — Design

**Date:** 2026-12-25  
**Scope:** `agent-desk-core`, `agent-desk-server`, `agent-desk-app` (GPUI desktop), `web/` (PWA)  
**Reference:** `../agent-manager` (`SessionCard.tsx`, `SessionLifecyclePicker.tsx`, `SessionThreadRow.tsx`, `sessionLifecycle.ts`)

---

## 1. Intent & Why

Users want to change a session's lifecycle state (`Active`, `On Hold`, `Complete`, `Dropped`, or `None`) directly from the session item in the session list—matching the UX in the Go reference app (`../agent-manager`)—and also via the session item's menu (`...` / right-click) so status can be set even when currently `None`.

Today, Rust defaults every unset session to `SessionLifecycleState::Active` and hides the static icon/tag when `Active`, preventing users from distinguishing an explicitly `Active` session from an unset session (`None`) and offering no quick status picker on session items.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- Support `None` (unset) as the default lifecycle state across `core`, `server`, `app`, and `web`, matching Go's `null` lifecycle state and reusing the existing SQLite `session_lifecycle` bucket format (no DB migration).
- On session items in **both** GPUI desktop (`crates/app`) and Web PWA (`web/`):
  - Hide the lifecycle icon/tag when `lifecycle_state` is `None`.
  - When `lifecycle_state` is set (`Active`, `On Hold`, `Complete`, `Dropped`), render a clickable icon before the session title that opens a popover with the 4 states plus **Clear state** (sets back to `None`). Clicking the icon stops propagation so it does not open the session.
- Add a **Status** action to the session item menu (`...` button / context menu) in both GPUI desktop and Web PWA so users can set, change, or clear status at any time—including when the session is `None`.
- Keep the chat header lifecycle picker in both GPUI desktop and Web PWA consistent with `None` (show unset label when `None`, allow clearing back to `None`).

### Non-Goals
- No database schema migration (SQLite `session_lifecycle` already stores absent / `""` as `None`).
- No change to `SessionStatus` (runtime execution status: `Idle`, `Running`, `WaitingPermission`, `Error`).
- No clickable lifecycle picker on child/sub-session rows (`SessionThreadRow` parity: static icon only when set, matching Go).

### Anti-Goals
- Silently defaulting missing/cleared lifecycle state back to `Active` in UI or metadata application.
- Triggering session open/navigation when clicking the lifecycle icon on a session item.

---

## 3. Constraints

- Respect workspace dependency boundaries (`core` has no `gpui`/`axum`; `server` has no `gpui`; `web/` is separate from Rust crates).
- Wire compatibility: `set_session_lifecycle` HTTP endpoint (`PUT /api/sessions/:id/lifecycle`) already accepts `state: ""` / omitted to clear back to `None`.
- Keep `SessionLifecycleState` focused on the 4 real states so filter chips, icons, and color helpers remain clean.

---

## 4. Approaches

1. **Option 1 (Selected): `Option<SessionLifecycleState>` on `Session`**
   - Keep `SessionLifecycleState` with its 4 variants (`Active`, `OnHold`, `Complete`, `Dropped`).
   - Change `Session::lifecycle_state` to `Option<SessionLifecycleState>` (default `None`, serializes as `null` when absent).
   - **Why chosen:** Matches `metadata.rs` (which already uses `HashMap<String, Option<SessionLifecycleState>>`), matches Go/TS (`SessionLifecycleState | null`), and leverages `rustc` to catch every read site at compile time.
   - **Tradeoff:** Requires updating all call sites in Rust reading `sess.lifecycle_state`.

2. **Option 2 (Rejected): Add `SessionLifecycleState::None` enum variant**
   - Keep `Session::lifecycle_state: SessionLifecycleState` with `#[default] None`.
   - **Why rejected:** Forces awkward `None` match arms everywhere concrete states are expected (filter chips, `lifecycle_meta_en`, `as_str()`) and diverges from `metadata.rs`.

---

## 5. Design Details

### 5.1 Core & Server (`crates/core`, `crates/server`)
- **`crates/core/src/models.rs`:**
  - Change `Session::lifecycle_state` from `SessionLifecycleState` to `Option<SessionLifecycleState>` with `#[serde(default)]` (deserializes missing or `null` to `None`).
  - Keep `SessionLifecycleState` deserialization for non-null strings (`"active"`, `"on_hold"`, `"complete"`, `"dropped"`); `Option<SessionLifecycleState>` handles `null`/missing cleanly.
  - Ensure `Dropped` styling checks use `sess.lifecycle_state == Some(SessionLifecycleState::Dropped)`.
- **`crates/core/src/metadata.rs`:**
  - Stop unwrapping `lifecycle_opt` to `SessionLifecycleState::Active` in override application; assign `sess.lifecycle_state = lifecycle_opt;`.
  - Update `set_session_lifecycle` to return `Result<Option<SessionLifecycleState>, MetadataError>`, mapping `""` to `(None, None)`.
- **`crates/core/src/agent_store.rs`, `crates/core/src/workspace.rs`, `crates/server/src/live.rs`:**
  - Initialize new/synthetic sessions with `lifecycle_state: None`.
  - Apply `hub_data.session_lifecycles` directly as `Some(lifecycle)`.
- **`crates/server/src/routes.rs`:**
  - `PUT /api/sessions/:id/lifecycle` already passes `body.state.unwrap_or_default()` into `set_session_lifecycle`, so `""` or omitted/null clears to `None` and returns the updated `Session` with `lifecycleState: null`.

### 5.2 Desktop GPUI (`crates/app`)
- **State (`crates/app/src/inbox_state.rs`, `crates/app/src/view.rs`):**
  - Add `SessionMenuAction::Status` to the session context menu actions.
  - Track the open session-item lifecycle popover target (`session_id`, anchor position, `source`), or reuse a shared lifecycle popover helper between session items and chat header.
  - Update `lifecycle_label` / `lifecycle_api_value` helpers to accept `Option<SessionLifecycleState>` (`None` -> `"None"` / `""` for clearing; chat header pill shows `"State"` or `"None"` when unset).
- **Session Item (`crates/app/src/inbox_view.rs`):**
  - Root session cards: when `sess.lifecycle_state` is `Some(lc)`, render the lifecycle icon inside a clickable button container right before the title. Clicking stops propagation and opens the lifecycle popover anchored to that icon with the 4 states (`Active`, `On Hold`, `Complete`, `Dropped`) plus **Clear state** (sets `""` -> `None`).
  - When `sess.lifecycle_state` is `None`, hide the lifecycle icon on the session item.
  - Child/sub-session rows: render the static icon only when `Some(lc)` (no click trigger, matching Go).
- **Session Item Menu (`inbox_view.rs` / `menu_nav_view.rs`):**
  - Add a **Status** item to the session item menu (`...` button / right-click). Selecting it opens the lifecycle picker popover anchored to the menu position/session so users can set, change, or clear status even when `None`.
- **Chat Header (`crates/app/src/chat_view.rs`, `crates/app/src/view.rs`):**
  - Show unset pill when `lifecycle_state` is `None`.
  - In `ActiveHeaderPopover::Lifecycle`, include the 4 states plus **Clear state** when currently `Some(_)`.
- **Filter behavior (`crates/app/src/inbox_state.rs`):**
  - Existing lifecycle filter chips remain the 4 concrete states (`Active`, `On Hold`, `Complete`, `Dropped`). A session with `None` does not match any specific lifecycle filter chip; it shows when no lifecycle filter is active.

### 5.3 Web PWA (`web/`)
- **Types (`web/src/types.ts`):**
  - Update `Session::lifecycleState` to `SessionLifecycleState | null`.
  - Update `getLifecycleLabel(state)` to return `"Chưa đặt"` (or empty/neutral label for unset button) when `null`/`undefined`.
- **Session Item (`web/src/components/SessionInbox.tsx`):**
  - Add a compact lifecycle picker component (`SessionLifecyclePicker` pattern from Go, `variant="card-icon"`):
    - Hidden when `session.lifecycleState` is `null`.
    - When non-null, renders the clickable icon before the session title. Clicking stops propagation and opens a popover with the 4 states plus **Clear state** (`""`).
  - Add a **Status** action in the session item's `...` / context menu that opens the same lifecycle picker options (4 states + **Clear state** when set).
- **Session Detail (`web/src/components/SessionDetail.tsx`):**
  - Keep existing clear button (`handleSelectLifecycle("")`) and ensure it cleanly reflects `lifecycleState === null`.

---

## 6. Left to the Builder

- Exact popover positioning/clamping logic in GPUI (reuse existing context menu / header popover clamping helpers).
- Exact icon/color tokens for the `None`/unset chat header pill and **Clear state** row in GPUI and `web/src/styles.css`.
- Whether the `Status` action in the session menu replaces the menu with the lifecycle picker options in-place or opens the lifecycle popover at the same anchor.

---

## 7. Verification Criteria

- Unit tests in `crates/core` confirm:
  - Missing/null JSON deserializes `Session::lifecycle_state` to `None`.
  - `set_session_lifecycle(store, id, "")` returns `Ok(None)` and clears persisted state.
  - `set_session_lifecycle(store, id, "active")` persists `Some(SessionLifecycleState::Active)` distinctly from `None`.
- Unit tests in `crates/server` confirm `PUT /api/sessions/:id/lifecycle` handles `"active"` / `"on_hold"` / `"complete"` / `"dropped"` / `""`.
- Unit tests in `crates/app` confirm:
  - `SessionMenuAction::Status` exists in the session menu model.
  - Lifecycle filter chips exclude `None` sessions when filtering by a specific state.
  - `lifecycle_api_value` / `lifecycle_label` handle `None` cleanly.
- All required gates pass with 0 errors and 0 warnings:
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --bin agent-desk`
  - Web frontend typecheck/build (`npm run build` / `tsc` in `web/`).
