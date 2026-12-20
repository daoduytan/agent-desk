# Design: Full-Width Top Bar, Sidebar-Linked Traffic Lights & Tools Dropdown

**Date:** 2026-12-20
**Scope:** Small UI/layout change in `crates/app` (plus `Cargo.toml` dep declarations for crates already in `Cargo.lock`). No changes to `crates/core`, `crates/server`, `web/`, or `../agent-manager`.

## 1. Intent & Why

The current `38px` top band sits only above the Sidebar (with separate `38px` drag spacers duplicated in the Inbox when collapsed and on full-width tool screens), leaving empty space beside the macOS traffic lights while **Settings (⚙️)** sits in a second `40px` brand header row below. Moving Settings and a tools dropdown into a single full-width `38px` top bar gives the window a unified native frame, reclaims vertical space in the Sidebar, keeps tools reachable even when the Sidebar is hidden, and ties traffic-light visibility directly to Sidebar visibility.

## 2. Goals, Non-Goals & Anti-Goals

**Goals:**
- A single `38px` full-window top bar sits above the column layout and remains visible whether the Sidebar is expanded or collapsed.
- The 3 native macOS traffic light buttons show only when the Sidebar is expanded and hide whenever the Sidebar is collapsed (synced both on startup from persisted `sidebar_collapsed` and on every toggle).
- The right side of the top bar contains a **Tools dropdown** (`Workflows`, `PR / MR`, `Extensions`) and the **Settings (⚙️)** button with its existing status dot (`SettingsIndicator`).
- `Workflows`, `PR / MR`, and `Extensions` remain visible in **both** the Sidebar and the top-bar dropdown.
- Remove the 3 duplicated `38px` drag bands (`sidebar_view.rs`, `inbox_view.rs`, `view.rs` `tool_drag_strip`).

**Non-Goals:**
- Changing standalone secondary session windows (`StandaloneSessionWindow` in `view.rs`), which keep their standard opaque titlebars.
- Removing or reorganizing `Workflows`, `PR / MR`, or `Extensions` inside the Sidebar.
- Changing any Settings modal tabs, tool screen bodies, or keyboard shortcut bindings (`⌘W`, `⌘M`, `⌘Q`, `⌘B`, `⌘K`).

**Anti-Goals:**
- Losing native macOS traffic-light behaviors (hover glyphs, green-button tiling menu, inactive-window dimming, fullscreen transitions) or breaking standard window shortcuts.
- Recreating the window or toggling `NSWindowStyleMask` flags on Sidebar collapse (flicker, lost focus/scroll/draft state, broken close/minimize menu items).

## 3. Constraints

- Keep `gpui = "0.2.2"` (no built-in API to dynamically show/hide native traffic lights).
- Keep dependency boundaries per `AGENTS.md`: `crates/app` only; declare new direct dependencies in root `[workspace.dependencies]` and reference via `workspace = true`.
- Keep pure UI state/models separated from `gpui::Render` so unit tests run without a GPU.
- Zero warnings under `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo build --bin agent-desk`.
- `raw-window-handle` (`0.6.2`) and `objc` (`0.2.7`) are already present in `Cargo.lock` as transitive dependencies of `gpui`.

## 4. Approaches Considered

| Approach | Summary | Tradeoff | Decision |
|---|---|---|---|
| **A. Native AppKit `standardWindowButton:` + `setHidden:`** | Keep `TitlebarOptions` intact and add a small `#[cfg(target_os = "macos")]` helper using `raw-window-handle` + `objc` to hide/show the 3 native `NSButton`s via `setHidden:`. | Small isolated `unsafe` helper (~25 lines), direct Cargo deps on already-locked crates. Preserves full native macOS behavior, window shortcuts, and fullscreen handling. | **Chosen by user** |
| **B. Permanently hidden native buttons + custom GPUI circles** | Turn off native controls and render 3 GPUI circles wired to `remove_window`, `minimize_window`, `toggle_fullscreen`. | Pure Rust/GPUI with zero `unsafe`, but loses native hover glyphs, macOS tiling popover on zoom, and inactive-window dimming. | Rejected |
| **C. Modify `NSWindowStyleMask` / recreate window** | Strip/restore window style mask flags or recreate the window on toggle. | Breaks standard menu/shortcuts, causes flicker, and risks losing GPUI view state. | Rejected earlier |

## 5. Design Details

### Confirmed by user
- **Full-window top bar (`38px`):** spans the entire window width and **stays visible** even when the Sidebar is collapsed.
- **Traffic lights:** visible only while the Sidebar is expanded; hidden when the Sidebar is collapsed (Approach A).
- **Right side of top bar:** **Settings (⚙️)** button (moved up from the Sidebar header, keeping its `SettingsIndicator` dot) and a **Tools dropdown** containing `Workflows`, `PR / MR`, and `Extensions`.
- **Dual placement:** `Workflows`, `PR / MR`, and `Extensions` stay in the Sidebar **and** appear in the top-bar dropdown.

### Proposed defaults (please confirm during review)
- **Right cluster order:** `[Tools dropdown ▾]` `[Settings ⚙️]`, keeping global controls grouped at the far right.
- **Toggle Sidebar button:** move `PanelLeft` / `PanelLeftClose` into the left side of the top bar (immediately after the reserved traffic-light space when expanded, flush left when collapsed) and remove the duplicate button from `inbox_view.rs` (`inbox-toggle-sidebar-btn`) so the button never jumps between Inbox and full-width tool screens.
- **Sidebar brand header:** remove `render_sidebar_header` (`Agent Desk` + old Settings button) from `sidebar_view.rs` because clicking `Agent Desk` duplicates `All sessions`, reclaiming `40px` at the top of the Sidebar.
- **Tools dropdown indicator & active state:** reuse the same live status/count logic as the Sidebar tools rows (workflow checkpoint/active count, extension badge dot, open PR count capped at `99+`). Show an aggregate status dot on the trigger button (amber > green/accent > none) and per-item dot/count plus active checkmark inside the dropdown. Clicking the currently active tool toggles back to `Chat` (or keeps a clear `Back to Chat` feel — wait: see "Left to the builder").
- **Top-bar drag area:** the flexible spacer between the left controls and right controls carries `WindowControlArea::Drag`, keeping the top bar draggable across the full window while buttons remain clickable.
- **Overlay dismissal:** render the Tools dropdown as a root-level overlay (same pattern as `sidebar_popover` / `session_context_menu`) and close it on item click, outside click, Escape, Sidebar toggle, or opening any modal.

### Module & File Impact
- `Cargo.toml` / `crates/app/Cargo.toml`: add `raw-window-handle = "0.6"` and (macOS target) `objc = "0.2"` from `Cargo.lock`.
- `crates/app/src/macos_window.rs` *(new)*: `set_traffic_lights_hidden(window: &Window, hidden: bool)` using `HasWindowHandle` → `AppKitWindowHandle::ns_view` → `[ns_view window]` → `standardWindowButton:` (`Close`, `Miniaturize`, `Zoom`) → `setHidden:`. Null-check pointers and skip changes while fullscreen. Provide a no-op stub for non-macOS targets.
- `crates/app/src/top_bar.rs` *(or pure model in `view.rs` / `shell_layout.rs`)*: pure model helper for Tools dropdown items, aggregate indicator dot, and active state + unit tests.
- `crates/app/src/view.rs`:
  - Root `render` uses vertical flex: `render_top_bar` (`38px`, full width) above the columns row (`flex_1().min_h(px(0.0))`).
  - Sync traffic-light visibility in window init (matching persisted `sidebar_collapsed`) and inside `toggle_sidebar`.
  - Add `tools_dropdown_open: bool` (dismissed on outside click / Escape / modal open / selection) and render the dropdown popover at root overlay level.
  - Remove `tool_drag_strip` (`view.rs:16774-16815`).
- `crates/app/src/sidebar_view.rs`: remove `render_sidebar_titlebar_band` and `render_sidebar_header`; keep `Workflows`, `Extensions`, `Merge / Pull Request` rows in `render_sidebar_scroll`.
- `crates/app/src/inbox_view.rs`: remove the collapsed `TITLEBAR_BAND_HEIGHT` spacer and (if confirmed above) remove `inbox-toggle-sidebar-btn`.

## 6. Left to the Builder

- Exact spacing/alignment tweaks between the macOS traffic lights (`TRAFFIC_LIGHT_RESERVED_WIDTH`) and the Toggle Sidebar button inside the `38px` bar, plus checking whether `traffic_light_position` y-offset in `main.rs` needs a minor adjustment to sit vertically centered.
- Re-syncing traffic-light visibility if the user exits macOS fullscreen while `sidebar_collapsed` is true (e.g., syncing in `render` only when state/fullscreen changes, avoiding redundant AppKit calls per frame).
- Exact trigger label/icon styling for the Tools dropdown (e.g., compact icon + active tool name or `Tools` + chevron + aggregate dot) consistent with `ui_kit` and current `ThemeTokens`.
- Clicking an already-active tool item in the dropdown: returning to `Chat` vs keeping the screen open.
- Choosing whether to place the pure dropdown model in a small `top_bar.rs` module or alongside existing shell helpers in `shell_layout.rs`.
