# Desktop Motion System Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build a shared, crisp, restrained macOS/Linear-style motion system for `agent-desk-app` using `gpui 0.2.2` built-in animations — with enter+exit Sidebar toggle, Sidebar section/group reveals, overlay/modal enters, Diff pane enter, screen switch fade, running status pulse, and `"Copied"` micro-feedback.

**Architecture:** Introduce one pure-math + transition-state module (`crates/app/src/motion.rs`) that owns all duration tokens, easing/interpolation helpers, `SidebarTransition` (with a `generation` guard for rapid `Cmd+B` toggles), and tiny reusable GPUI `with_animation` wrapper helpers. Wire `motion.rs` into the existing render sites across `view.rs`, `sidebar_view.rs`, `top_bar.rs`, `inbox_view.rs`, `text_select.rs`, `extensions_view.rs`, `chat_view.rs`, and `markdown_panel_view.rs` without altering persistence or overlay close/focus logic.

**Tech Stack:** Rust Edition 2024, `gpui 0.2.2` (`Animation`, `AnimationExt::with_animation`, `pulsating_between`, `ease_out_quint`), `std::time::Duration`.

**Spec:** [2026-12-21-desktop-motion-system-design.md](../specs/2026-12-21-desktop-motion-system-design.md)

## Global Constraints

- Scope is `crates/app` only; do **not** modify `crates/core`, `crates/server`, `web/`, or `Cargo.toml` (no new dependencies).
- Keep pure math and state logic decoupled from `gpui::Render` so unit tests run fast without GPU.
- Use `saturating_add` for generation counters; handle `NaN`, negative, and `> 1.0` deltas safely without panicking.
- `ShellLayout.sidebar_collapsed` persistence runs immediately on `toggle_sidebar()`, independent of animation completion.
- Use **fast, crisp, restrained** timings (no `bounce`): `MICRO_MS = 110`, `OVERLAY_MS = 140`, `MODAL_MS = 160`, `LAYOUT_MS = 190`, `PULSE_MS = 1400`.
- Do not add animations to long scrolling lists (session rows, chat messages, diff lines) or overlays that re-render on a polling timer.
- Gate checks before finishing every batch/branch:
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  cargo build --bin agent-desk
  ```

## Review Focus

1. **Rapid `Cmd+B` toggles mid-animation:** Clicking/pressing `Cmd+B` twice within `190ms` must reverse cleanly using the incremented `generation` so the older timer never clears the newer transition to `Idle` or hides the sidebar prematurely.
2. **Column resize drag while Sidebar is open or animating:** Dragging `column-resize-sidebar` must immediately reflect pointer width without animation lag, and `column-resize-sidebar` must not render out of sync during `Opening`/`Closing` phases.
3. **NaN / out-of-range deltas and zero/negative widths:** `lerp`, `ease_out_quint_f32`, `sidebar_anim_width`, and `sidebar_content_opacity` must clamp cleanly and never produce negative widths or `NaN` opacities.
4. **Overlay lifecycle preservation:** Click-outside dismissal, `Esc`, and focus traps on Tools dropdown, `sidebar_popover`, `session_context_menu`, `header_popover`, `chat_selection_popover`, `ext_modal`, and `ActiveModal` dialogs must behave identically to before.
5. **Diff split drag & narrow windows:** Dragging the Diff split handle must remain instantaneous (no enter animation re-triggering on drag), and toggling Diff below `DIFF_SPLIT_MIN_CONTAINER_WIDTH` must not crash or animate zero-width panes.

---

### File Structure

- **Create:** `crates/app/src/motion.rs` — Duration tokens, offset constants, pure interpolation functions, `SidebarTransition`/`SidebarTransitionPhase`, GPUI animation helper functions, and unit tests.
- **Modify:** `crates/app/src/main.rs` — Declare `mod motion;`.
- **Modify:** `crates/app/src/view.rs` — Hold `sidebar_transition: SidebarTransition` on `AgentDeskView`; update `toggle_sidebar()` with generation-guarded timer; wrap Sidebar column in enter+exit animated container; animate main screen switch (`ChatViewMode`) and `ActiveModal` cards where safe.
- **Modify:** `crates/app/src/sidebar_view.rs` — Animate collapsible section/project group content reveal and chevron state transition; apply overlay enter animation to `render_sidebar_popover`.
- **Modify:** `crates/app/src/top_bar.rs` — Apply overlay enter animation to `render_tools_dropdown_overlay`.
- **Modify:** `crates/app/src/inbox_view.rs` — Apply overlay enter animation to `render_session_context_menu`; apply subtle repeating pulse to running-session status dot.
- **Modify:** `crates/app/src/text_select.rs` — Apply overlay enter animation to `render_chat_selection_popover`.
- **Modify:** `crates/app/src/extensions_view.rs` — Apply modal enter animation to `render_ext_modal`.
- **Modify:** `crates/app/src/chat_view.rs` — Apply pane enter animation to the right Git Diff split pane (skipped while dragging split handle); apply micro enter feedback to `"Copied"` indicator.
- **Modify:** `crates/app/src/markdown_panel_view.rs` — Apply micro enter feedback to `"Copied"` indicator if rendered independently.

---

### Task 1: Foundation Module `crates/app/src/motion.rs`

**Files:**
- Create: `crates/app/src/motion.rs`
- Modify: `crates/app/src/main.rs` (add `mod motion;`)

**Interfaces:**
- Produces:
  - Constants: `MICRO_MS: u64 = 110`, `OVERLAY_MS: u64 = 140`, `MODAL_MS: u64 = 160`, `LAYOUT_MS: u64 = 190`, `PULSE_MS: u64 = 1400`, `OVERLAY_OFFSET_Y: f32 = 4.0`, `MODAL_OFFSET_Y: f32 = 8.0`, `PANEL_OFFSET: f32 = 6.0`, `MICRO_OFFSET_Y: f32 = 2.0`.
  - Pure functions:
    - `pub fn clamp_unit(t: f32) -> f32`
    - `pub fn lerp(from: f32, to: f32, t: f32) -> f32`
    - `pub fn ease_out_quint_f32(t: f32) -> f32`
    - `pub fn fade_opacity(delta: f32) -> f32`
    - `pub fn slide_offset_px(delta: f32, distance_px: f32) -> f32`
    - `pub fn sidebar_anim_width(from_w: f32, to_w: f32, delta: f32) -> f32`
    - `pub fn sidebar_content_opacity(from_w: f32, to_w: f32, target_w: f32, delta: f32) -> f32`
  - Sidebar transition state:
    - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum SidebarTransitionPhase { Idle, Opening, Closing }`
    - `#[derive(Debug, Clone, Copy, PartialEq)] pub struct SidebarTransition { pub phase: SidebarTransitionPhase, pub generation: u64, pub from_width: f32, pub to_width: f32 }`
    - `impl SidebarTransition`: `pub fn start_open(&mut self, target_width: f32) -> u64`, `pub fn start_close(&mut self, current_width: f32) -> u64`, `pub fn finish_if_current(&mut self, generation: u64) -> bool`, `pub fn is_animating(&self) -> bool`
    - `pub fn should_render_sidebar(collapsed: bool, transition: &SidebarTransition) -> bool`
    - `pub fn sidebar_animation_id(generation: u64) -> ElementId`
  - GPUI builders:
    - `pub fn layout_animation() -> Animation`
    - `pub fn overlay_animation() -> Animation`
    - `pub fn modal_animation() -> Animation`
    - `pub fn micro_animation() -> Animation`
    - `pub fn running_pulse_animation() -> Animation`
    - `pub fn with_overlay_enter<E: Styled + 'static>(el: E, id: impl Into<ElementId>) -> AnimationElement<E>`
    - `pub fn with_modal_enter<E: Styled + 'static>(el: E, id: impl Into<ElementId>) -> AnimationElement<E>`
    - `pub fn with_panel_enter<E: Styled + 'static>(el: E, id: impl Into<ElementId>) -> AnimationElement<E>`
    - `pub fn with_micro_enter<E: Styled + 'static>(el: E, id: impl Into<ElementId>) -> AnimationElement<E>`

- [ ] **Step 1: Write `crates/app/src/motion.rs` with pure helpers, `SidebarTransition`, GPUI builders, and failing-first style unit tests**
  Include unit tests verifying:
  - `lerp` and `clamp_unit` on `0.0`, `0.5`, `1.0`, `-0.5`, `2.0`, `f32::NAN`.
  - `ease_out_quint_f32` monotonically increasing from `0.0` to `1.0` and strictly front-loaded (`ease_out_quint_f32(0.5) > 0.5`).
  - `sidebar_anim_width` returns non-negative interpolated widths (including with negative input or `NaN` delta).
  - `sidebar_content_opacity` stays in `[0.0, 1.0]` and reaches `1.0` when fully open and `0.0` when fully closed.
  - `SidebarTransition`:
    - `start_open` sets `Opening`, `from_width = 0.0`, `to_width = target_width`, increments `generation`.
    - `start_close` sets `Closing`, `from_width = current_width`, `to_width = 0.0`, increments `generation`.
    - Rapid toggle: calling `start_close` then `start_open` before timer fires, then calling `finish_if_current(stale_gen)` returns `false` and keeps `Opening`; calling `finish_if_current(latest_gen)` returns `true` and sets `Idle`.
    - `should_render_sidebar`: returns `true` when `!collapsed`, `true` when `collapsed && phase == Closing`, `false` when `collapsed && phase == Idle`.

- [ ] **Step 2: Register `mod motion;` in `crates/app/src/main.rs`**
  Add `mod motion;` alphabetically right after `mod markdown_panel_view;`.

- [ ] **Step 3: Run unit tests for `motion`**
  Run: `cargo test -p agent-desk-app motion::tests`
  Expected: All `motion::tests` pass (0 errors, 0 warnings).

- [ ] **Step 4: Commit Task 1**
  Commit message: `feat(app): add shared motion module and sidebar transition state`

---

### Task 2: Sidebar Toggle (Enter & Exit) + Collapsible Section/Group Reveal

**Files:**
- Modify: `crates/app/src/view.rs` (`AgentDeskView` struct, constructor, `toggle_sidebar`, Column 1 render block ~lines 17525–17600)
- Modify: `crates/app/src/sidebar_view.rs` (section header chevron/content reveal, project group content reveal)

**Interfaces:**
- Consumes: `crate::motion::{LAYOUT_MS, SidebarTransition, SidebarTransitionPhase, layout_animation, should_render_sidebar, sidebar_anim_width, sidebar_animation_id, sidebar_content_opacity, with_overlay_enter}`

- [ ] **Step 1: Add `sidebar_transition: SidebarTransition` field to `AgentDeskView`**
  Initialize to `SidebarTransition::default()` (`Idle`, `generation: 0`, widths `0.0`).

- [ ] **Step 2: Update `toggle_sidebar()` in `crates/app/src/view.rs`**
  - Keep existing `self.state.toggle_sidebar()`, `shell_layout.sidebar_collapsed = ...`, `self.persist_shell_layout()`, `self.close_sidebar_popover(cx)`, `self.close_inbox_overlays(cx)`.
  - Compute target sidebar width via `self.state.shell_layout.effective_widths(last_window_w).0` (fallback to `self.state.shell_layout.sidebar_width` if window width not cached).
  - If `self.state.sidebar_collapsed` is now `true`, call `let gen = self.sidebar_transition.start_close(sidebar_w);` else `let gen = self.sidebar_transition.start_open(sidebar_w);`.
  - Spawn `cx.background_executor().timer(Duration::from_millis(motion::LAYOUT_MS))`; when ready, call `if view.sidebar_transition.finish_if_current(gen) { cx.notify(); }`.
  - Call `cx.notify()` immediately.

- [ ] **Step 3: Wrap Column 1 Sidebar rendering in `crates/app/src/view.rs`**
  - Compute `render_sidebar = motion::should_render_sidebar(self.state.sidebar_collapsed, &self.sidebar_transition);`.
  - When `render_sidebar` is `true`:
    - If `self.sidebar_transition.is_animating() && self.column_drag.is_none()`:
      - Wrap the fixed-width inner sidebar (`self.render_sidebar(inner_w, now_ms, cx)`) inside a `div().h_full().overflow_hidden().with_animation(motion::sidebar_animation_id(self.sidebar_transition.generation), motion::layout_animation(), move |el, delta| ...)`.
      - Set `.w(px(motion::sidebar_anim_width(from_w, to_w, delta)))` and `.opacity(motion::sidebar_content_opacity(from_w, to_w, target_w, delta))`.
      - While `Opening`, use `to_w` as `inner_w`; while `Closing`, use `from_w` as `inner_w` so text/items never reflow mid-slide.
    - Else render `self.render_sidebar(sidebar_w, now_ms, cx)` directly so column resize drag has zero lag.
  - Render `column-resize-sidebar` only when `!self.state.sidebar_collapsed && !self.sidebar_transition.is_animating()`.
  - Ensure `inbox_w` / `chat_w` match the settled target layout cleanly without causing flicker; while animating, `flex_1` on chat column naturally fills remaining space.

- [ ] **Step 4: Add subtle reveal & chevron transition in `crates/app/src/sidebar_view.rs`**
  - When a Sidebar section (`Projects`, `Status`, `Labels`) or project group body is rendered in its expanded state, wrap the body container with `motion::with_overlay_enter` using a stable per-section / per-project `ElementId` (so toggling open fades in cleanly).
  - Verify whether `gpui 0.2.2` `svg()` supports `with_transformation(Transformation::rotate(...))`. If supported, rotate the chevron cleanly; otherwise keep `ChevronRight`/`ChevronDown` swap without introducing visual artifacts.

- [ ] **Step 5: Run verification checks**
  Run:
  ```bash
  cargo test -p agent-desk-app
  cargo clippy -p agent-desk-app --all-targets -- -D warnings
  ```
  Expected: PASS with 0 warnings.

- [ ] **Step 6: Commit Task 2**
  Commit message: `feat(app): animate sidebar toggle enter/exit and section reveals`

---

### Task 3: Overlays, Menus & Modals Enter Animations

**Files:**
- Modify: `crates/app/src/top_bar.rs` (`render_tools_dropdown_overlay`)
- Modify: `crates/app/src/sidebar_view.rs` (`render_sidebar_popover`)
- Modify: `crates/app/src/inbox_view.rs` (`render_session_context_menu`)
- Modify: `crates/app/src/view.rs` (`render_header_popover`, and `ActiveModal` dialog cards where not driven by a high-frequency polling rebuild)
- Modify: `crates/app/src/text_select.rs` (`render_chat_selection_popover`)
- Modify: `crates/app/src/extensions_view.rs` (`render_ext_modal`)

**Interfaces:**
- Consumes: `crate::motion::{with_overlay_enter, with_modal_enter}`

- [ ] **Step 1: Wrap dropdown & popover cards (not full-screen backdrop) with `motion::with_overlay_enter`**
  - `top_bar.rs`: Tools dropdown panel inside `render_tools_dropdown_overlay`.
  - `sidebar_view.rs`: Project `…` menu panel inside `render_sidebar_popover`.
  - `inbox_view.rs`: Context menu panel inside `render_session_context_menu`.
  - `view.rs`: Header popover panel inside `render_header_popover`.
  - `text_select.rs`: Selection popover panel inside `render_chat_selection_popover`.
  - Give each card a unique `ElementId` (e.g. `"anim-tools-dropdown"`, `"anim-sidebar-popover"`, etc.) and ensure the outer backdrop/click-outside handler remains untouched.

- [ ] **Step 2: Wrap modal dialog cards with `motion::with_modal_enter`**
  - `extensions_view.rs`: modal card inside `render_ext_modal`.
  - `view.rs`: primary `ActiveModal` cards (Spotlight, Settings, Project Manager, Shortcuts, Group/Label managers) — wrap only the inner card `div`, leaving the overlay backdrop and `Esc`/click-outside handlers untouched.

- [ ] **Step 3: Run verification checks**
  Run:
  ```bash
  cargo test -p agent-desk-app
  cargo clippy -p agent-desk-app --all-targets -- -D warnings
  ```
  Expected: PASS with 0 warnings.

- [ ] **Step 4: Commit Task 3**
  Commit message: `feat(app): add enter animations to overlays, menus, and modals`

---

### Task 4: Diff Pane Enter, Screen Switch Fade & Micro-Feedback

**Files:**
- Modify: `crates/app/src/chat_view.rs` (Git Diff right split pane enter, `"Copied"` feedback badge)
- Modify: `crates/app/src/markdown_panel_view.rs` (`"Copied"` feedback badge if present)
- Modify: `crates/app/src/view.rs` (`col3` wrapper keyed by `ChatViewMode`)
- Modify: `crates/app/src/inbox_view.rs` (running session status dot pulse)

**Interfaces:**
- Consumes: `crate::motion::{with_panel_enter, with_micro_enter, running_pulse_animation}`

- [ ] **Step 1: Animate Git Diff right split pane enter in `crates/app/src/chat_view.rs`**
  - At the `diff_split_widths` render site (~line 989), wrap the right Diff pane container with `motion::with_panel_enter` **only when `self.diff_split_drag.is_none()`** so dragging the split handle stays instantaneous.

- [ ] **Step 2: Fade on `ChatViewMode` switch in `crates/app/src/view.rs`**
  - Key the `ElementId` of `col3_wrapped` by the current top-level mode (`chat`, `workflows`, `pull-requests`, `extensions`) and wrap with `motion::with_panel_enter` (fade `0.0 -> 1.0`, tiny offset) so switching tools feels crisp without re-triggering on every message update inside the same mode.

- [ ] **Step 3: Add repeating subtle pulse to running session status dot in `crates/app/src/inbox_view.rs`**
  - Where a session row displays the `SessionStatus::Running` indicator dot, attach `motion::running_pulse_animation()` modulating opacity between `0.45` and `1.0` over `PULSE_MS = 1400`.
  - Keep non-running statuses static.

- [ ] **Step 4: Add micro enter feedback to `"Copied"` indicator in `chat_view.rs` (and `markdown_panel_view.rs`)**
  - Wrap the rendered `"Copied"` badge/icon when `is_copied` is `true` with `motion::with_micro_enter`.

- [ ] **Step 5: Run full workspace gate checks**
  Run:
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  cargo build --bin agent-desk
  ```
  Expected: All 4 commands succeed with **0 errors, 0 warnings**.

- [ ] **Step 6: Commit Task 4**
  Commit message: `feat(app): animate diff split pane, mode switches, and micro feedback`

---

## Self-Review Checklist

- **Spec coverage:** Foundation (`motion.rs`) → Task 1; Sidebar toggle enter/exit + `generation` guard + sections/groups/chevron → Task 2; Overlays/menus/modals → Task 3; Diff split pane, `ChatViewMode` fade, running pulse, `"Copied"` feedback → Task 4. Every section in the spec maps to a task.
- **Type consistency:** Every function name and signature in Tasks 2–4 matches the `Interfaces` block in Task 1 verbatim.
- **Review focus:** Rapid `Cmd+B` toggle, resize drag lag, NaN/out-of-range deltas, overlay lifecycle preservation, and Diff split drag are all explicitly tested or guarded.
- **No scope creep:** Zero changes to `Cargo.toml`, `crates/core`, `crates/server`, or `web/`; no exit animations on overlays; no list-row animations.
