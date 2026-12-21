# Session Status Spinner UI Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace all session and subagent status text badges across Desktop GPUI (`crates/app`) and Web PWA (`web/`) with Go-style color-coded rotating spinners (`Running` green, `Waiting for subagent` accent, `Needs approval` amber), preserving the red `Error` badge and hiding `Idle` (keeping `Just now` for unread completed cards).

**Architecture:** Introduce one embedded 24×24 SVG spinner asset (`status-spinner.svg` with a 20%-alpha circular track and a 180° full-opacity arc) rotated smoothly on the GPU via GPUI `Svg::with_transformation(Transformation::rotate(...))` + `with_animation`, backed by pure Rust state-to-indicator resolvers in `ui_kit.rs` and motion helpers in `motion.rs`. Mirror the exact Go CSS `.status-spinner*` rules and a reusable `StatusSpinner.tsx` component in `web/`, then rebuild `web/dist/` so `agent-desk-server` embeds the updated PWA.

**Tech Stack:** Rust 2024, GPUI `0.2.2`, React 19 + TypeScript + Vite (`web/`).

**Spec:** `docs/superpowers/specs/2026-12-21-session-status-spinner-design.md`

## Global Constraints

- Only modify `crates/app` and `web/` (plus `docs/`); never modify `crates/core`, `crates/server`, or `../agent-manager`.
- All GPUI colors must come from `ThemeTokens` (`p.status_positive`, `p.accent_primary`, `p.accent_amber`, `p.status_negative_*`); all Web colors must come from CSS variables (`--status-positive`, `--accent-primary`, `--accent-amber`, `--status-negative-*`).
- Spinner geometry & timing match Go reference: `14px` default (`13px` compact), `2px`-equivalent ring stroke, `20%` alpha track + `180°` solid arc, `750ms` linear infinite rotation.
- Web spinners must include `role="status"`, `aria-label`, `title`, and `@media (prefers-reduced-motion: reduce)` fallback.
- Before completion, rebuild `web/dist/` and pass all 4 workspace gates with 0 errors and 0 warnings: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`.
- Work on a dedicated feature branch (e.g., `feat/session-status-spinner`), never directly on `main`.

## Review Focus

- **`WaitingPermission` priority over `waiting_subagents`:** A session in `WaitingPermission` with `waiting_subagents = true` must show `Spinner(Warn)` (amber), never `Spinner(Subagent)` — pinned in Task 2.
- **Stale `Idle` subagent with active permission:** A `SubagentInfo` whose `status == Idle` but `has_pending_permission == true` or `has_live_perm == true` must show `Spinner(Warn)` instead of `Hidden` — pinned in Task 2.
- **Non-finite / out-of-range animation deltas:** `spinner_rotation_radians(delta)` receiving `NaN`, negative, or `> 1.0` must clamp safely into `[0.0, TAU]` without producing `NaN` GPU transforms — pinned in Task 1.
- **GPUI animation `ElementId` collisions across simultaneous surfaces:** The same session rendered concurrently in Inbox, Chat Header, and a Split Secondary Pane must use distinct namespaced `ElementId`s so animations do not overwrite each other — pinned in Task 3.
- **Web composer attachment spinner compatibility:** Unifying `.status-spinner` in `web/src/styles.css` must preserve composer upload spinner sizing (`16px` inside `.composer-attachment-uploading`) and support `prefers-reduced-motion` — pinned in Task 4.

---

### Task 1: GPUI Spinner SVG Asset & Motion Tokens

**Files:**
- Create: `crates/app/assets/icons/status-spinner.svg`
- Modify: `crates/app/src/icons.rs`
- Modify: `crates/app/src/motion.rs`

**Interfaces:**
- Consumes: `gpui::Animation`, `crate::motion::clamp_unit`
- Produces:
  - `IconName::StatusSpinner` (`"icons/status-spinner.svg"`) in `crates/app/src/icons.rs`
  - `pub const SPINNER_MS: u64 = 750;` in `crates/app/src/motion.rs`
  - `pub fn spinner_rotation_radians(delta: f32) -> f32` in `crates/app/src/motion.rs`
  - `pub fn spinner_rotation_animation() -> Animation` in `crates/app/src/motion.rs`

- [ ] **Step 1: Write failing unit tests in `icons.rs` and `motion.rs`**

In `crates/app/src/icons.rs` (`#[cfg(test)] mod tests`):
```rust
#[test]
fn status_spinner_icon_is_present_and_has_track_and_arc() {
    let assets = AgentDeskAssets;
    assert!(IconName::ALL.contains(&IconName::StatusSpinner));
    let bytes = assets
        .load(IconName::StatusSpinner.asset_path())
        .expect("load")
        .expect("status-spinner.svg bytes");
    let svg = std::str::from_utf8(&bytes).expect("utf8");
    assert!(svg.contains("viewBox=\"0 0 24 24\""));
    assert!(svg.contains("stroke=\"currentColor\""));
    assert!(svg.contains("stroke-opacity=\"0.2\""));
    assert!(svg.contains("<circle"));
    assert!(svg.contains("<path"));
}
```

In `crates/app/src/motion.rs` (`#[cfg(test)] mod tests`):
```rust
#[test]
fn spinner_rotation_radians_maps_unit_interval_and_clamps_invalid_deltas() {
    use std::f32::consts::{PI, TAU};
    assert_eq!(SPINNER_MS, 750);
    assert!((spinner_rotation_radians(0.0) - 0.0).abs() < 1e-6);
    assert!((spinner_rotation_radians(0.5) - PI).abs() < 1e-5);
    assert!((spinner_rotation_radians(1.0) - TAU).abs() < 1e-5);
    assert_eq!(spinner_rotation_radians(-0.25), 0.0);
    assert!((spinner_rotation_radians(2.5) - TAU).abs() < 1e-5);
    assert_eq!(spinner_rotation_radians(f32::NAN), 0.0);
}
```

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p agent-desk-app status_spinner_icon_is_present spinner_rotation_radians`
Expected: FAIL (compile error: `StatusSpinner`, `SPINNER_MS`, `spinner_rotation_radians` not defined).

- [ ] **Step 3: Create `status-spinner.svg` and implement `IconName::StatusSpinner` + motion helpers**

1. Create `crates/app/assets/icons/status-spinner.svg` with a `24x24` viewBox, `stroke-width="3.2"` (matches 2px ring at 14px), a full `<circle cx="12" cy="12" r="9" stroke="currentColor" stroke-width="3.2" stroke-opacity="0.2" />`, and a 180° top-right arc `<path d="M12 3a9 9 0 0 1 0 18" stroke="currentColor" stroke-width="3.2" stroke-linecap="round" />`.
2. Add `StatusSpinner` to `IconName`, bump `IconName::ALL` length to `70`, map `Self::StatusSpinner => "icons/status-spinner.svg"`, and include bytes in `icon_bytes`.
3. In `crates/app/src/motion.rs`, add `pub const SPINNER_MS: u64 = 750;`, `pub fn spinner_rotation_radians(delta: f32) -> f32` using `clamp_unit(delta) * std::f32::consts::TAU`, and `pub fn spinner_rotation_animation() -> Animation` using `Animation::new(Duration::from_millis(SPINNER_MS)).repeat()`.

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p agent-desk-app icons::tests motion::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app/assets/icons/status-spinner.svg crates/app/src/icons.rs crates/app/src/motion.rs
git commit -m "feat(app): add status spinner SVG asset and rotation motion token"
```

---

### Task 2: GPUI Pure Status Indicator Resolver & Spinner Widget

**Files:**
- Modify: `crates/app/src/ui_kit.rs`

**Interfaces:**
- Consumes:
  - `IconName::StatusSpinner` (`crates/app/src/icons.rs`)
  - `crate::motion::{spinner_rotation_animation, spinner_rotation_radians}` (`crates/app/src/motion.rs`)
  - `agent_desk_core::models::{SessionStatus, SubagentInfo}`
- Produces:
  - `pub enum StatusSpinnerTone { Running, Subagent, Warn }`
  - `pub enum SessionStatusIndicator { Spinner(StatusSpinnerTone), ErrorBadge, Hidden }`
  - `pub fn resolve_session_status_indicator(status: SessionStatus, waiting_subagents: bool) -> SessionStatusIndicator`
  - `pub fn resolve_subagent_status_indicator(sub: &SubagentInfo, has_live_perm: bool) -> SessionStatusIndicator`
  - `pub fn status_spinner_color(tone: StatusSpinnerTone, p: &ThemeTokens) -> Rgba`
  - `pub fn status_spinner(id: impl Into<ElementId>, tone: StatusSpinnerTone, size: Pixels, p: &ThemeTokens) -> AnyElement`
  - `pub fn session_status_indicator(id: impl Into<ElementId>, indicator: SessionStatusIndicator, spinner_size: Pixels, compact_error: bool, p: &ThemeTokens) -> Option<AnyElement>`

- [ ] **Step 1: Write failing unit tests in `crates/app/src/ui_kit.rs`**

Add unit tests covering all resolver branches and theme mappings:
```rust
#[test]
fn resolve_session_status_indicator_matches_go_semantics() {
    assert_eq!(
        resolve_session_status_indicator(SessionStatus::Running, false),
        SessionStatusIndicator::Spinner(StatusSpinnerTone::Running)
    );
    assert_eq!(
        resolve_session_status_indicator(SessionStatus::Running, true),
        SessionStatusIndicator::Spinner(StatusSpinnerTone::Subagent)
    );
    // WaitingPermission wins even when waiting_subagents is true.
    assert_eq!(
        resolve_session_status_indicator(SessionStatus::WaitingPermission, false),
        SessionStatusIndicator::Spinner(StatusSpinnerTone::Warn)
    );
    assert_eq!(
        resolve_session_status_indicator(SessionStatus::WaitingPermission, true),
        SessionStatusIndicator::Spinner(StatusSpinnerTone::Warn)
    );
    assert_eq!(
        resolve_session_status_indicator(SessionStatus::Error, false),
        SessionStatusIndicator::ErrorBadge
    );
    assert_eq!(
        resolve_session_status_indicator(SessionStatus::Idle, false),
        SessionStatusIndicator::Hidden
    );
    assert_eq!(
        resolve_session_status_indicator(SessionStatus::Idle, true),
        SessionStatusIndicator::Hidden
    );
}

#[test]
fn resolve_subagent_status_indicator_prioritizes_live_and_pending_permissions() {
    let base = SubagentInfo {
        id: "sub-1".into(),
        parent_id: "p-1".into(),
        name: "Worker".into(),
        role: String::new(),
        status: SessionStatus::Idle,
        summary: String::new(),
        activity: String::new(),
        has_pending_permission: false,
        updated_at_ms: 0,
        nesting_depth: 1,
    };
    assert_eq!(
        resolve_subagent_status_indicator(&base, false),
        SessionStatusIndicator::Hidden
    );
    assert_eq!(
        resolve_subagent_status_indicator(&base, true),
        SessionStatusIndicator::Spinner(StatusSpinnerTone::Warn)
    );
    let mut pending = base.clone();
    pending.has_pending_permission = true;
    assert_eq!(
        resolve_subagent_status_indicator(&pending, false),
        SessionStatusIndicator::Spinner(StatusSpinnerTone::Warn)
    );
    let mut running = base.clone();
    running.status = SessionStatus::Running;
    assert_eq!(
        resolve_subagent_status_indicator(&running, false),
        SessionStatusIndicator::Spinner(StatusSpinnerTone::Running)
    );
    let mut errored = base;
    errored.status = SessionStatus::Error;
    assert_eq!(
        resolve_subagent_status_indicator(&errored, false),
        SessionStatusIndicator::ErrorBadge
    );
}

#[test]
fn status_spinner_color_maps_distinct_theme_tokens_in_dark_and_light() {
    for mode in [ThemeMode::Dark, ThemeMode::Light] {
        let p = palette(ColorSchemeId::Default, mode);
        assert_eq!(status_spinner_color(StatusSpinnerTone::Running, p), p.status_positive);
        assert_eq!(status_spinner_color(StatusSpinnerTone::Subagent, p), p.accent_primary);
        assert_eq!(status_spinner_color(StatusSpinnerTone::Warn, p), p.accent_amber);
        assert_ne!(
            status_spinner_color(StatusSpinnerTone::Running, p),
            status_spinner_color(StatusSpinnerTone::Subagent, p)
        );
        assert_ne!(
            status_spinner_color(StatusSpinnerTone::Running, p),
            status_spinner_color(StatusSpinnerTone::Warn, p)
        );
    }
}
```

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p agent-desk-app ui_kit::tests`
Expected: FAIL (symbols not defined).

- [ ] **Step 3: Implement resolver types/functions and GPUI builders in `crates/app/src/ui_kit.rs`**

- Implement `StatusSpinnerTone`, `SessionStatusIndicator`, `resolve_session_status_indicator`, `resolve_subagent_status_indicator`, and `status_spinner_color`.
- Implement `status_spinner`: renders `icon(IconName::StatusSpinner, color, size).flex_shrink_0()` wrapped with `.with_animation(id, crate::motion::spinner_rotation_animation(), |el, delta| el.with_transformation(Transformation::rotate(radians(crate::motion::spinner_rotation_radians(delta)))))` returning `AnyElement`.
- Implement `session_status_indicator`:
  - `Spinner(tone)` -> `Some(status_spinner(id, tone, spinner_size, p))`
  - `ErrorBadge` -> `Some(div()...)` pill with `status_dot(p.status_negative, px(6.0))` + `"Error"`, styled with `p.status_negative_surface`, `p.status_negative_border`, `p.status_negative_ink` (`compact_error` tunes padding/font `px(5.0)/px(1.0)/px(9.5)` vs `px(6.0)/px(1.5)/px(10.5)`).
  - `Hidden` -> `None`.

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p agent-desk-app ui_kit::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/ui_kit.rs
git commit -m "feat(app): add pure session status indicator resolver and spinner widget"
```

---

### Task 3: Wire Spinner Indicator Across All Desktop GPUI Surfaces

**Files:**
- Modify: `crates/app/src/inbox_view.rs`
- Modify: `crates/app/src/chat_view.rs`
- Modify: `crates/app/src/desktop_ux_view.rs`

**Interfaces:**
- Consumes: `ui_kit::{resolve_session_status_indicator, resolve_subagent_status_indicator, session_status_indicator, SessionStatusIndicator}`
- Produces: Spinner-based status indicators across all 6 GPUI surfaces with unique namespaced `ElementId`s and zero dead-code/clippy warnings.

- [ ] **Step 1: Add pure `ElementId` namespace helper tests (if needed) or verify existing tests compile**

Write a small unit test in `crates/app/src/inbox_view.rs` (or `ui_kit.rs`) asserting that the indicator helper handles `Idle + is_unread` vs `Running + is_unread` cleanly if any helper is added; otherwise proceed directly to replacing the 6 render call sites while preserving all existing pure-logic tests (`status_badge_meta`, `inbox_status_badge_meta`, `subagent_status_badge_meta` in `view.rs`).

- [ ] **Step 2: Update `crates/app/src/inbox_view.rs`**

1. Parent session card (`render_session_card` around line 1884):
   - Compute `let indicator = ui_kit::resolve_session_status_indicator(effective_status, waiting_subagents);`
   - If `let Some(el) = ui_kit::session_status_indicator(ElementId::Name(format!("inbox-spin-{section_prefix}-{idx}-{}", sess.id).into()), indicator, px(14.0), false, p)`, append `el` to `meta_trailing`; else if `is_unread`, keep the `"Just now"` pill.
2. Child/sub-session card (`render_child_session_card` around line 2372):
   - Same pattern with `ElementId::Name(format!("inbox-sub-spin-{}", sess.id).into())`, `px(13.0)`, `compact_error = true`; keep `"Just now"` when `Hidden && is_unread`.
3. Remove unused `status_pill_colors` and unused `inbox_status_badge_meta` import/bindings in `inbox_view.rs`.

- [ ] **Step 3: Update `crates/app/src/chat_view.rs`**

1. Main chat header (`active_session` branch around line 3264):
   - Compute `waiting_subagents = self.state.effective_waiting_subagents(sess)` and `indicator = ui_kit::resolve_session_status_indicator(effective_status, waiting_subagents)`.
   - Render `if let Some(el) = ui_kit::session_status_indicator(ElementId::Name(format!("chat-hdr-spin-{}", sess.id).into()), indicator, px(14.0), false, p)` into `header_right`.
2. Subagent view header (`ChatViewMode::Subagent` branch around line 3164):
   - Compute `indicator` from `sub_info` + `has_live_perm` (using `resolve_subagent_status_indicator` when `Some(sub)`, or `if has_live_perm { Spinner(Warn) } else { Hidden }`).
   - Render `if let Some(el) = ui_kit::session_status_indicator(ElementId::Name(format!("sub-hdr-spin-{subagent_id}").into()), indicator, px(14.0), false, p)` into `header_right`.
3. Subagent row (`render_subagent_row` around line 2476 & 2553):
   - Compute `indicator = ui_kit::resolve_subagent_status_indicator(sub, false)` (`sub.has_pending_permission` is already checked inside the resolver).
   - Render `if let Some(el) = ui_kit::session_status_indicator(ElementId::Name(format!("{id_prefix}-sub-row-spin-{}", sub.id).into()), indicator, px(13.0), true, p)` in `right`.
4. Keep `status_pill_colors` only if still used by the subagent summary header count pill (around line 2338), and clean up any unused imports (`status_badge_meta`, `subagent_status_badge_meta`).

- [ ] **Step 4: Update `crates/app/src/desktop_ux_view.rs`**

1. Split secondary session pane header (`render_secondary_session_pane` around line 2002 & 2044):
   - Compute `indicator` from `sess_opt` using `effective_session_status(s)` and `effective_waiting_subagents(s)`.
   - Replace the status badge pill with `ui_kit::session_status_indicator(ElementId::Name(format!("split-spin-{pane_id}-{session_id}").into()), indicator, px(13.0), true, p)`.
2. Split subagent pane header (`render_subagent_split_pane` around line 2350 & 2520):
   - Compute `indicator` from `sub_info` + `has_perm`.
   - Replace the status badge pill with `ui_kit::session_status_indicator(ElementId::Name(format!("sub-split-spin-{pane_id}-{subagent_id}").into()), indicator, px(13.0), true, p)`.
3. Clean up unused imports (`status_badge_meta`, `subagent_status_badge_meta`) in `desktop_ux_view.rs`.

- [ ] **Step 5: Run Rust checks on `crates/app`**

Run: `cargo clippy -p agent-desk-app --all-targets -- -D warnings && cargo test -p agent-desk-app`
Expected: 0 warnings, all tests PASS.

- [ ] **Step 6: Commit**

```bash
git add crates/app/src/inbox_view.rs crates/app/src/chat_view.rs crates/app/src/desktop_ux_view.rs
git commit -m "feat(app): replace session and subagent status badges with spinner indicator"
```

---

### Task 4: Web PWA StatusSpinner Component, CSS & Full Verification

**Files:**
- Create: `web/src/components/StatusSpinner.tsx`
- Modify: `web/src/styles.css`
- Modify: `web/src/components/SessionInbox.tsx`
- Modify: `web/src/components/SessionDetail.tsx`
- Modify: `web/src/components/SubagentDetail.tsx`
- Rebuild: `web/dist/` (generated by `npm run build` in `web/`)

**Interfaces:**
- Produces:
  - `StatusSpinner({ status, waitingSubagents = false, size = "md" }: StatusSpinnerProps)` in `web/src/components/StatusSpinner.tsx`
  - Unified `.status-spinner`, `.status-spinner-run`, `.status-spinner-subagent`, `.status-spinner-warn`, `.status-spinner--sm`, `@keyframes session-status-spin`, and `@media (prefers-reduced-motion: reduce)` in `web/src/styles.css`.

- [ ] **Step 1: Unify Go-style `.status-spinner*` CSS in `web/src/styles.css`**

1. Add the Go-parity `.status-spinner` block right beside `.status-pill` / `.status-dot` (lines ~295):
   - `@keyframes session-status-spin { to { transform: rotate(360deg); } }`
   - `.status-spinner` (`14px × 14px`, `border-radius: 999px`, `border: 2px solid color-mix(in srgb, var(--spinner-color) 20%, transparent)`, `border-top-color: var(--spinner-color)`, `border-right-color: var(--spinner-color)`, `animation: session-status-spin 0.75s linear infinite`)
   - `.status-spinner--sm` (`12px × 12px`)
   - `.status-spinner-run` (`--spinner-color: var(--status-positive)`), `.status-spinner-subagent` (`--spinner-color: var(--accent-primary)`), `.status-spinner-warn` (`--spinner-color: var(--accent-amber)`)
   - `@media (prefers-reduced-motion: reduce)` pulsing solid ring fallback (`animation: pulse 1.8s ease-in-out infinite; border-color: var(--spinner-color);`)
2. Replace the old duplicate `.status-spinner.status-spinner-run` + `@keyframes composer-attachment-spin` block near line 4546 with a clean sizing override `.composer-attachment-uploading .status-spinner { width: 16px; height: 16px; }`.

- [ ] **Step 2: Create `web/src/components/StatusSpinner.tsx`**

Implement `StatusSpinnerProps` (`status: SessionStatus`, `waitingSubagents?: boolean`, `size?: "sm" | "md"`) and `StatusSpinner`:
- `waiting_permission` → `<span className="status-spinner status-spinner-warn..." role="status" aria-label="Cần duyệt" title="Cần duyệt" data-status="waiting_permission" />`
- `running` + `waitingSubagents` → `<span className="status-spinner status-spinner-subagent..." role="status" aria-label="Chờ subagent" title="Chờ subagent" data-status="waiting_subagent" />`
- `running` → `<span className="status-spinner status-spinner-run..." role="status" aria-label="Đang chạy" title="Đang chạy" data-status="running" />`
- `error` → `<span className="status-pill status-pill--error" role="status"><span className="status-dot" />Lỗi</span>`
- `idle` → `null`

- [ ] **Step 3: Wire `<StatusSpinner>` into `SessionInbox.tsx`, `SessionDetail.tsx`, and `SubagentDetail.tsx`**

1. `web/src/components/SessionInbox.tsx`: Replace the `<span className="status-pill ...">` block (~line 649) with `<StatusSpinner status={st} waitingSubagents={isWaitingSubagent} />`. Remove unused `statusLabel` helper if no longer referenced.
2. `web/src/components/SessionDetail.tsx`: Derive `headerStatus: SessionStatus` (`pendingPermissions.length > 0 ? "waiting_permission" : isRunning ? "running" : session.status`), render `<StatusSpinner status={headerStatus} waitingSubagents={Boolean(session.waitingSubagents)} size="sm" />` cleanly in the header title/subtitle area instead of the static text status label (`Cần duyệt` / `Đang chạy` / `Chờ subagent` / `Sẵn sàng` / `Lỗi`), omitting the separator `·` when no status indicator is rendered.
3. `web/src/components/SubagentDetail.tsx`: Replace `<span className="status-pill status-pill--${effectiveStatus}">` (~line 498) with `<StatusSpinner status={effectiveStatus} />` and remove unused `statusLabelText` / `subagentStatusLabel` import if no longer referenced.

- [ ] **Step 4: Typecheck and build Web PWA**

Run: `cd web && npm run typecheck && npm run build`
Expected: `tsc --noEmit` exits 0, `vite build` succeeds and updates `web/dist/`.

- [ ] **Step 5: Run full Rust workspace verification gates**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
Expected: 0 errors, 0 warnings, all workspace tests pass, `agent-desk` binary builds cleanly with updated embedded `web/dist/`.

- [ ] **Step 6: Commit Web PWA changes**

```bash
git add web/src/styles.css web/src/components/StatusSpinner.tsx web/src/components/SessionInbox.tsx web/src/components/SessionDetail.tsx web/src/components/SubagentDetail.tsx web/dist
git commit -m "feat(web): replace session and subagent status badges with Go-style spinner"
```
