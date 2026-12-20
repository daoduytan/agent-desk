# Full-Width Top Bar, Sidebar-Linked Traffic Lights & Tools Dropdown Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the 3 duplicated `38px` drag strips with one always-visible full-width `38px` top bar that hides/shows the 3 native macOS traffic lights with the Sidebar, moves Toggle Sidebar and Settings (⚙️) onto the top bar, removes the redundant Sidebar brand header row, and adds a right-side Tools dropdown (`Workflows`, `PR / MR`, `Extensions`) while keeping those 3 items in the Sidebar.

**Architecture:** Add two focused modules in `crates/app`: `macos_window.rs` isolates the tiny `#[cfg(target_os = "macos")]` AppKit `standardWindowButton:` / `setHidden:` bridge plus pure fullscreen-aware sync state, and `top_bar.rs` holds the pure Tools dropdown model and click/indicator logic so unit tests run without a GPU. Wire both into `AgentDeskView::render` as a vertical shell (`top_bar` above the existing columns row), render the dropdown as a root-level overlay, and delete the old duplicate strips in `sidebar_view.rs`, `inbox_view.rs`, and `view.rs`.

**Tech Stack:** Rust 2024, `gpui = "0.2.2"`, `raw-window-handle = "0.6"` (locked `0.6.2`), `objc = "0.2"` (locked `0.2.7`, macOS target only).

**Spec:** [docs/superpowers/specs/2026-12-20-full-width-titlebar-and-tools-dropdown-design.md](../specs/2026-12-20-full-width-titlebar-and-tools-dropdown-design.md)

## Global Constraints

- Edit only `Cargo.toml`, `crates/app/Cargo.toml`, and `crates/app/src/`; no changes to `crates/core`, `crates/server`, `web/`, or `../agent-manager`.
- Declare `raw-window-handle = "0.6"` and `objc = "0.2"` in root `[workspace.dependencies]` and reference via `workspace = true` in `crates/app/Cargo.toml` (`objc` under `[target.'cfg(target_os = "macos")'.dependencies]`); zero new crate downloads.
- Keep pure UI state/models separated from `gpui::Render` so unit tests run fast without GPU.
- Keep `Workflows`, `Extensions`, and `Merge / Pull Request` rows in the Sidebar **and** show them in the top-bar Tools dropdown.
- Leave `StandaloneSessionWindow` (`crates/app/src/view.rs:10408`) untouched.
- Pass all 4 `AGENTS.md` verification gates with zero errors and zero warnings: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` (prefix with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if `xcode-select` points to CommandLineTools; use `BypassSandbox: true` only when the sandbox blocks `/var/db/xcode_select_link` or localhost sockets).
- Commit using Conventional Commits (`feat:`, `refactor:`, etc.) on a feature branch before merging to `main` (check with user before creating/merging branches if uncommitted work exists).

## Review Focus

1. **Persisted `sidebar_collapsed = true` at launch:** traffic lights must hide on the very first rendered frame, not only after clicking toggle — pinned by `TrafficLightSyncState::next_hidden_update` test in Task 1.
2. **Fullscreen mode while `sidebar_collapsed = true`:** macOS owns traffic-light visibility in fullscreen, so hiding is skipped while fullscreen and re-applied as soon as the window returns to windowed mode — pinned by `should_hide_traffic_lights` + `TrafficLightSyncState` tests in Task 1.
3. **Redundant per-frame AppKit calls:** repeated `render` calls with unchanged state must return `None` from `next_hidden_update` so Objective-C `msg_send!` is skipped — pinned by Task 1 unit test.
4. **Conflicting tool status & large PR count (`> 99`):** aggregate dot must prioritize `Amber` (waiting checkpoint) over `Muted` (offline) / `Positive` (active), and PR count must cap at `"99+"` while `0` hides the badge — pinned by Task 2 unit tests.
5. **Dropdown dismissal precedence:** Escape must dismiss `tools_dropdown_open` before closing any modal, opening Settings must close `tools_dropdown_open`, and the dropdown overlay must never render while `active_modal != ActiveModal::None` — pinned in Task 3.

---

### Task 1: Native macOS traffic-light visibility helper

**Files:**
- Modify: `Cargo.toml:13-33`
- Modify: `crates/app/Cargo.toml:9-15`
- Create: `crates/app/src/macos_window.rs`
- Modify: `crates/app/src/main.rs:1-38` (register `mod macos_window;`)

**Interfaces:**
- Produces:
  - `pub fn should_hide_traffic_lights(sidebar_collapsed: bool, is_fullscreen: bool) -> bool`
  - `pub struct TrafficLightSyncState` (derives `Debug, Default, Clone, Copy, PartialEq, Eq`)
  - `impl TrafficLightSyncState { pub fn next_hidden_update(&mut self, sidebar_collapsed: bool, is_fullscreen: bool) -> Option<bool> }`
  - `pub fn set_traffic_lights_hidden(window: &gpui::Window, hidden: bool)` (real AppKit impl on macOS; no-op stub on other targets)

- [ ] **Step 1: Add locked workspace dependencies**

In root `Cargo.toml` under `[workspace.dependencies]`, add:
```toml
objc = "0.2"
raw-window-handle = "0.6"
```
In `crates/app/Cargo.toml`, add `raw-window-handle.workspace = true` under `[dependencies]` and:
```toml
[target.'cfg(target_os = "macos")'.dependencies]
objc.workspace = true
```

- [ ] **Step 2: Write the failing unit tests in `crates/app/src/macos_window.rs`**

Add `mod macos_window;` in `crates/app/src/main.rs` and write the tests:
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_hide_traffic_lights_respects_fullscreen() {
        assert!(!should_hide_traffic_lights(false, false));
        assert!(should_hide_traffic_lights(true, false));
        assert!(!should_hide_traffic_lights(false, true));
        assert!(!should_hide_traffic_lights(true, true));
    }

    #[test]
    fn traffic_light_sync_state_updates_only_on_change_and_resyncs_after_fullscreen() {
        let mut sync = TrafficLightSyncState::default();

        // First frame with persisted sidebar_collapsed = true hides immediately.
        assert_eq!(sync.next_hidden_update(true, false), Some(true));
        // Repeated frames with unchanged state do not trigger AppKit calls.
        assert_eq!(sync.next_hidden_update(true, false), None);

        // Entering fullscreen defers to AppKit (no hidden override call).
        assert_eq!(sync.next_hidden_update(true, true), None);
        // Exiting fullscreen while still collapsed re-applies hidden = true.
        assert_eq!(sync.next_hidden_update(true, false), Some(true));
        assert_eq!(sync.next_hidden_update(true, false), None);

        // Expanding sidebar shows the buttons again.
        assert_eq!(sync.next_hidden_update(false, false), Some(false));
        assert_eq!(sync.next_hidden_update(false, false), None);
    }
}
```

- [ ] **Step 3: Run tests to verify they fail**

Run: `cargo test -p agent-desk-app macos_window::tests`
Expected: FAIL because `should_hide_traffic_lights` and `TrafficLightSyncState` are not yet defined.

- [ ] **Step 4: Implement `macos_window.rs`**

- `should_hide_traffic_lights(sidebar_collapsed: bool, is_fullscreen: bool) -> bool`: returns `sidebar_collapsed && !is_fullscreen`.
- `TrafficLightSyncState`: holds `last_hidden: Option<bool>`. In `next_hidden_update(sidebar_collapsed, is_fullscreen)`:
  - When `is_fullscreen` is `true`, set `self.last_hidden = None;` and return `None` so exiting fullscreen always re-syncs.
  - Otherwise compute `desired = should_hide_traffic_lights(sidebar_collapsed, false)`; if `self.last_hidden == Some(desired)` return `None`, else set `self.last_hidden = Some(desired)` and return `Some(desired)`.
- `set_traffic_lights_hidden(window: &gpui::Window, hidden: bool)`:
  - Under `#[cfg(target_os = "macos")]`: call `raw_window_handle::HasWindowHandle::window_handle(window)`; match `RawWindowHandle::AppKit(handle)`; cast `handle.ns_view.as_ptr()` to `*mut objc::runtime::Object`; verify non-null; send `[ns_view window]` and verify non-null; for each `NSWindowButton` value `0` (Close), `1` (Miniaturize), `2` (Zoom), send `standardWindowButton:` (`isize`), verify non-null, and send `setHidden:` with `if hidden { objc::runtime::YES } else { objc::runtime::NO }`. Note: `#[allow(unexpected_cfgs)]` only if `msg_send!` triggers it under Rust 2024/clippy.
  - Under `#[cfg(not(target_os = "macos"))]`: no-op accepting `_window: &gpui::Window, _hidden: bool`.

- [ ] **Step 5: Run tests to verify they pass**

Run: `cargo test -p agent-desk-app macos_window::tests`
Expected: PASS (2 tests passed).

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml crates/app/Cargo.toml crates/app/src/main.rs crates/app/src/macos_window.rs
git commit -m "feat(app): add native macOS traffic-light visibility helper"
```

---

### Task 2: Pure top-bar Tools dropdown model

**Files:**
- Create: `crates/app/src/top_bar.rs`
- Modify: `crates/app/src/main.rs:1-38` (register `mod top_bar;`)

**Interfaces:**
- Consumes: `crate::icons::IconName`, `crate::state::ChatViewMode`
- Produces:
  - `pub enum ToolMenuId { Workflows, PullRequests, Extensions }`
  - `pub enum ToolDotKind { None, Muted, Positive, Amber }`
  - `pub struct ToolMenuItem { pub id: ToolMenuId, pub label: &'static str, pub icon: IconName, pub active: bool, pub dot: ToolDotKind, pub count_label: Option<String> }`
  - `pub struct TopBarToolsInput { pub chat_view_mode: ChatViewMode, pub workflows_offline: bool, pub active_workflow_runs: usize, pub has_waiting_checkpoint: bool, pub open_pr_count: usize }`
  - `pub struct TopBarToolsModel { pub trigger_label: &'static str, pub trigger_icon: IconName, pub trigger_active: bool, pub aggregate_dot: ToolDotKind, pub items: [ToolMenuItem; 3] }`
  - `pub fn format_pr_badge(count: usize) -> Option<String>`
  - `pub fn build_top_bar_tools_model(input: TopBarToolsInput) -> TopBarToolsModel`
  - `pub fn resolve_tool_click(current: ChatViewMode, target: ToolMenuId) -> ChatViewMode`

- [ ] **Step 1: Write the failing unit tests in `crates/app/src/top_bar.rs`**

Add `mod top_bar;` in `crates/app/src/main.rs` and write tests:
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_pr_badge_hides_zero_and_caps_at_99_plus() {
        assert_eq!(format_pr_badge(0), None);
        assert_eq!(format_pr_badge(1), Some("1".to_string()));
        assert_eq!(format_pr_badge(99), Some("99".to_string()));
        assert_eq!(format_pr_badge(100), Some("99+".to_string()));
    }

    #[test]
    fn build_model_defaults_to_idle_tools_trigger_and_three_items() {
        let model = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::Chat,
            workflows_offline: false,
            active_workflow_runs: 0,
            has_waiting_checkpoint: false,
            open_pr_count: 0,
        });
        assert_eq!(model.trigger_label, "Tools");
        assert_eq!(model.trigger_icon, IconName::Layers);
        assert!(!model.trigger_active);
        assert_eq!(model.aggregate_dot, ToolDotKind::None);
        assert_eq!(model.items.len(), 3);
        assert_eq!(model.items[0].id, ToolMenuId::Workflows);
        assert_eq!(model.items[1].id, ToolMenuId::PullRequests);
        assert_eq!(model.items[2].id, ToolMenuId::Extensions);
        assert!(model.items.iter().all(|item| !item.active));
        assert!(model.items.iter().all(|item| item.count_label.is_none()));
    }

    #[test]
    fn build_model_prioritizes_waiting_checkpoint_over_offline_and_active() {
        let waiting = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::Workflows,
            workflows_offline: true,
            active_workflow_runs: 2,
            has_waiting_checkpoint: true,
            open_pr_count: 150,
        });
        assert_eq!(waiting.trigger_label, "Workflows");
        assert_eq!(waiting.trigger_icon, IconName::Workflow);
        assert!(waiting.trigger_active);
        assert_eq!(waiting.aggregate_dot, ToolDotKind::Amber);
        assert_eq!(waiting.items[0].dot, ToolDotKind::Amber);
        assert_eq!(waiting.items[0].count_label.as_deref(), Some("2"));
        assert!(waiting.items[0].active);
        assert_eq!(waiting.items[1].count_label.as_deref(), Some("99+"));

        let offline = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::Chat,
            workflows_offline: true,
            active_workflow_runs: 0,
            has_waiting_checkpoint: false,
            open_pr_count: 0,
        });
        assert_eq!(offline.aggregate_dot, ToolDotKind::Muted);
        assert_eq!(offline.items[0].dot, ToolDotKind::Muted);

        let running = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::PullRequests,
            workflows_offline: false,
            active_workflow_runs: 3,
            has_waiting_checkpoint: false,
            open_pr_count: 4,
        });
        assert_eq!(running.trigger_label, "PR / MR");
        assert_eq!(running.trigger_icon, IconName::GitPullRequest);
        assert!(running.trigger_active);
        assert_eq!(running.aggregate_dot, ToolDotKind::Positive);
        assert_eq!(running.items[0].dot, ToolDotKind::Positive);
        assert_eq!(running.items[1].count_label.as_deref(), Some("4"));
        assert!(running.items[1].active);
    }

    #[test]
    fn resolve_tool_click_toggles_active_tool_back_to_chat() {
        assert_eq!(
            resolve_tool_click(ChatViewMode::Chat, ToolMenuId::Workflows),
            ChatViewMode::Workflows
        );
        assert_eq!(
            resolve_tool_click(ChatViewMode::Workflows, ToolMenuId::Workflows),
            ChatViewMode::Chat
        );
        assert_eq!(
            resolve_tool_click(ChatViewMode::Workflows, ToolMenuId::Extensions),
            ChatViewMode::Extensions
        );
        assert_eq!(
            resolve_tool_click(ChatViewMode::Extensions, ToolMenuId::Extensions),
            ChatViewMode::Chat
        );
        assert_eq!(
            resolve_tool_click(ChatViewMode::PullRequests, ToolMenuId::PullRequests),
            ChatViewMode::Chat
        );
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-app top_bar::tests`
Expected: FAIL because `top_bar` items are not defined.

- [ ] **Step 3: Implement `crates/app/src/top_bar.rs`**

- `format_pr_badge(count)`: returns `None` for `0`, `Some("99+".to_string())` for `count > 99`, else `Some(count.to_string())`.
- Workflow item:
  - Label `"Workflows"`, icon `IconName::Workflow`, active when `input.chat_view_mode == ChatViewMode::Workflows`.
  - Dot: `Amber` if `input.has_waiting_checkpoint`, else `Muted` if `input.workflows_offline`, else `Positive` if `input.active_workflow_runs > 0`, else `None`.
  - `count_label`: `(input.active_workflow_runs > 0).then(|| input.active_workflow_runs.to_string())`.
- PullRequests item:
  - Label `"PR / MR"`, icon `IconName::GitPullRequest`, active when `input.chat_view_mode == ChatViewMode::PullRequests`, dot `None`, `count_label: format_pr_badge(input.open_pr_count)`.
- Extensions item:
  - Label `"Extensions"`, icon `IconName::Blocks`, active when `input.chat_view_mode == ChatViewMode::Extensions`, dot `None`, `count_label: None` (matching current `sidebar_view.rs`).
- Trigger: when `Workflows` / `PullRequests` / `Extensions` is active, mirror its label & icon with `trigger_active = true`; otherwise `("Tools", IconName::Layers, false)`.
- `aggregate_dot`: matches the workflow dot (`Amber` > `Muted` > `Positive` > `None`) since Workflows is the only tool with a live attention dot today.
- `resolve_tool_click`: maps `ToolMenuId` to its `ChatViewMode`; returns `ChatViewMode::Chat` if already on that mode.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p agent-desk-app top_bar::tests`
Expected: PASS (4 tests passed).

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/main.rs crates/app/src/top_bar.rs
git commit -m "feat(app): add pure top-bar tools dropdown model"
```

---

### Task 3: Render full-window top bar, Tools dropdown overlay, and sync traffic lights

**Files:**
- Modify: `crates/app/src/view.rs` (`AgentDeskView` fields around line 1690, `AgentDeskView::new` init around line 2645, `toggle_sidebar` line 3333, `on_root_key_down` Escape block lines 5055–5070, `Render::render` lines 16665–16895)
- Modify: `crates/app/src/remote_access_view.rs:145-160` (close `tools_dropdown_open` in `open_settings_modal`)
- Modify: `crates/app/src/top_bar.rs` (optional small `impl AgentDeskView` render methods to keep `view.rs` concise — recommended)

**Interfaces:**
- Consumes:
  - `crate::macos_window::{TrafficLightSyncState, set_traffic_lights_hidden}`
  - `crate::top_bar::{ToolDotKind, ToolMenuId, TopBarToolsInput, build_top_bar_tools_model, resolve_tool_click}`
  - `crate::sidebar_view::{SettingsIndicator, settings_indicator}`
  - `crate::shell_layout::{TITLEBAR_BAND_HEIGHT, TRAFFIC_LIGHT_RESERVED_WIDTH}`
  - `crate::ui_kit::{icon_button, menu_item_row, status_dot}`

- [ ] **Step 1: Add state fields to `AgentDeskView` and initialize them**

In `crates/app/src/view.rs`:
- Add `pub(crate) tools_dropdown_open: bool,` and `pub(crate) traffic_light_sync: crate::macos_window::TrafficLightSyncState,` to `AgentDeskView`.
- Initialize both to `false` and `Default::default()` in `AgentDeskView::new`.
- Add helper `pub(crate) fn sync_traffic_lights(&mut self, window: &Window)`: calls `self.traffic_light_sync.next_hidden_update(self.state.sidebar_collapsed, window.is_fullscreen())` and, on `Some(hidden)`, calls `crate::macos_window::set_traffic_lights_hidden(window, hidden)`.

- [ ] **Step 2: Wire dismissal rules & Sidebar toggle**

- In `AgentDeskView::toggle_sidebar` (`view.rs:3333`): also set `self.tools_dropdown_open = false;`.
- In `on_root_key_down` Escape block (`view.rs:5055`, right next to `composer_plus_menu_open`): if `self.tools_dropdown_open`, set it to `false`, call `cx.notify(); cx.stop_propagation(); return;` (runs before modals).
- In root `on_mouse_down` (`view.rs:16695`): also reset `this.tools_dropdown_open = false` when true.
- In `open_settings_modal` (`remote_access_view.rs:145`): set `self.tools_dropdown_open = false;`.

- [ ] **Step 3: Implement `render_top_bar` and `render_tools_dropdown_overlay` (in `top_bar.rs`)**

- `render_top_bar(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div`:
  - Full width, `h(px(TITLEBAR_BAND_HEIGHT))`, `flex_shrink_0()`, `bg(p.bg_deep)`, `border_b_1().border_color(p.border_hairline)`, horizontal flex row, `items_center()`, `pr(px(10.0))`.
  - Left side:
    - If `!self.state.sidebar_collapsed`: `pl(px(TRAFFIC_LIGHT_RESERVED_WIDTH))` reserved for the 3 visible macOS traffic lights.
    - Else: `pl(px(10.0))` (flush left because traffic lights are hidden).
    - Toggle Sidebar button (`"top-bar-toggle-sidebar-btn"`, `IconName::PanelLeft` when collapsed else `IconName::PanelLeftClose`, `px(26.0)` box, `px(15.0)` icon) calling `this.toggle_sidebar(cx)`.
  - Middle spacer: `div().flex_1().h_full().window_control_area(WindowControlArea::Drag)`.
  - Right cluster (`flex().items_center().gap(px(6.0)).flex_shrink_0()`):
    - Tools dropdown trigger (`"top-bar-tools-btn"`): compact pill/button (`h(px(26.0))`, `px(8.0)`, `rounded(px(6.0))`) showing `model.trigger_icon`, `model.trigger_label`, optional 6px `status_dot` when `model.aggregate_dot != ToolDotKind::None` (`Amber` → `p.accent_amber`, `Positive` → `p.status_positive`, `Muted` → `p.text_muted`), and `IconName::ChevronDown`. Highlights with active/hover styling when `model.trigger_active || self.tools_dropdown_open`. `on_click` toggles `this.tools_dropdown_open = !this.tools_dropdown_open`.
    - Settings button (`"top-bar-settings-btn"`): `ui_kit::icon_button` (`IconName::Settings`, `px(26.0)`, `px(15.0)`, `self.state.active_modal == ActiveModal::Settings`) wrapped with optional top-right `6px` `status_dot` driven by `settings_indicator(...)` (exact same logic as old `render_sidebar_header`). `on_click` calls `this.open_settings_modal(SettingsTab::General, window, cx)`.
- `render_tools_dropdown_overlay(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div`:
  - Full-window absolute transparent backdrop (`id("top-bar-tools-backdrop")`) whose `on_click` sets `this.tools_dropdown_open = false; cx.notify();`.
  - Menu panel positioned `top(px(TITLEBAR_BAND_HEIGHT + 4.0))`, `right(px(10.0))`, `w(px(210.0))`, `p(px(4.0))`, `rounded(px(8.0))`, `bg(p.bg_card)`, `border_1().border_color(p.border_strong)`, `shadow_lg()`, stopping mouse-down propagation so clicking inside doesn't close prematurely before item `on_click`.
  - Renders each item in `model.items` using `ui_kit::menu_item_row` (leading `item.icon`, `item.label`, `selected: item.active`, `checked: item.active`) plus trailing dot and/or monospace `count_label` when present.
  - On click: close dropdown (`this.tools_dropdown_open = false;`), compute `target = resolve_tool_click(this.state.chat_view_mode, item.id)`:
    - If `target == ChatViewMode::Chat`: `this.handle_set_chat_view_mode(ChatViewMode::Chat, cx);`
    - Else `ToolMenuId::Workflows` → `this.handle_open_workflows(WorkflowTab::Runs, None, window, cx);`
    - Else `ToolMenuId::PullRequests` → `this.open_pull_requests_view(true, cx);`
    - Else `ToolMenuId::Extensions` → `this.open_extensions_view(this.state.extensions.active_tab, false, cx);`

- [ ] **Step 4: Switch root `AgentDeskView::render` to vertical shell and remove `tool_drag_strip`**

In `crates/app/src/view.rs` `Render::render`:
- Call `self.sync_traffic_lights(window);` near the top of `render` (safe/cheap because `TrafficLightSyncState` skips redundant AppKit calls).
- Change `root` from `flex_row()` to `flex_col()`.
- Append `self.render_top_bar(p, cx)` as the first child of `root`.
- Create `let mut columns = div().flex().flex_row().flex_1().min_h(px(0.0)).w_full();` and move Column 1, resize handle, Column 2, resize handle, and Column 3 into `columns`, then `root = root.child(columns);`.
- Remove `tool_drag_strip` (`view.rs:16774-16815`) and simplify `col3_wrapped` to wrap `col3` only with `voice_strip` when present.
- Inside the existing `if self.state.active_modal == ActiveModal::None { ... }` overlay block, add:
  ```rust
  if self.tools_dropdown_open {
      root = root.child(self.render_tools_dropdown_overlay(p, cx));
  }
  ```

- [ ] **Step 5: Verify compilation and tests**

Run: `cargo test -p agent-desk-app top_bar::tests` and `cargo check -p agent-desk-app`
Expected: PASS / clean compile.

- [ ] **Step 6: Commit**

```bash
git add crates/app/src/top_bar.rs crates/app/src/view.rs crates/app/src/remote_access_view.rs
git commit -m "feat(app): render full-width top bar and tools dropdown overlay"
```

---

### Task 4: Remove duplicate titlebar strips & Sidebar brand row, run full gates

**Files:**
- Modify: `crates/app/src/sidebar_view.rs` (remove `render_sidebar_titlebar_band` and `render_sidebar_header`; remove unused imports; keep `Workflows`, `Extensions`, `Merge / Pull Request` rows and `pub fn settings_indicator`)
- Modify: `crates/app/src/inbox_view.rs` (remove collapsed `TITLEBAR_BAND_HEIGHT` spacer lines 448–458 and `inbox-toggle-sidebar-btn` lines 477–491 and its child slot; remove unused imports)

- [ ] **Step 1: Update `crates/app/src/sidebar_view.rs`**

- In `render_sidebar` (`sidebar_view.rs:997-1017`), remove `.child(self.render_sidebar_titlebar_band(p))` and `.child(self.render_sidebar_header(cx, p))`. Add `.pt(px(8.0))` on the sidebar scroll wrapper (or keep subtle breathing room at top).
- Delete `render_sidebar_titlebar_band` and `render_sidebar_header`.
- Confirm `Workflows`, `Extensions`, and `Merge / Pull Request` remain intact in `render_sidebar_scroll`.
- Clean up any now-unused imports (`WindowControlArea`, `TITLEBAR_BAND_HEIGHT`, `ServerRuntimeStatus`, `TunnelState`, `SettingsTab`, `SettingsIndicator` if unused inside `sidebar_view.rs` — **do not** delete `pub fn settings_indicator` or `pub enum SettingsIndicator` or its unit test!).

- [ ] **Step 2: Update `crates/app/src/inbox_view.rs`**

- Remove the `if self.state.sidebar_collapsed { col = col.child(...TITLEBAR_BAND_HEIGHT...); }` block (lines 448–458).
- In `render_inbox_header` (lines 470–575), remove `sidebar_btn` (`inbox-toggle-sidebar-btn`) and the unused `collapsed` local variable so `title_wrap` sits flush on the left (`px(12.0)`).
- Remove unused imports (`TITLEBAR_BAND_HEIGHT`, `TRAFFIC_LIGHT_RESERVED_WIDTH`, `WindowControlArea`).

- [ ] **Step 3: Check `main.rs` traffic-light vertical position**

Verify `traffic_light_position: Some(point(px(14.0), px(2.0)))` sits inside the `38px` full-width top bar without clipping (adjust y only if visibly off when running `agent-desk`).

- [ ] **Step 4: Run all 4 `AGENTS.md` verification gates**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
*(Add `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if `xcode-select` points to CommandLineTools, and `BypassSandbox: true` if sandbox blocks `/var/db/xcode_select_link` or localhost sockets.)*
Expected: all 4 commands exit 0 with 0 errors and 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/sidebar_view.rs crates/app/src/inbox_view.rs
git commit -m "refactor(app): remove duplicate titlebar strips and sidebar brand row"
```

---

## Self-Review Check

- **Spec coverage:** Full-width always-visible `38px` top bar (Task 3), traffic lights hidden/shown via AppKit `standardWindowButton:` + `setHidden:` synced at startup + toggle + fullscreen exit (Tasks 1 & 3), Settings (⚙️) with `SettingsIndicator` moved to top bar right (Task 3), Tools dropdown with `Workflows`, `PR / MR`, `Extensions` + aggregate/per-item indicators (Tasks 2 & 3), dual placement kept in Sidebar (Task 4), Toggle Sidebar moved to top bar left & removed from Inbox (Tasks 3 & 4), Sidebar brand header removed (Task 4), 3 duplicate `38px` strips removed (Tasks 3 & 4), `StandaloneSessionWindow` untouched.
- **Step scan:** Every test step lists exact assertions; every code step lists exact signatures, file paths, and behavior; no TBD placeholders.
- **Type consistency:** `ToolMenuId`, `ToolDotKind`, `TopBarToolsInput`, `TopBarToolsModel`, `TrafficLightSyncState`, `should_hide_traffic_lights`, `set_traffic_lights_hidden`, `format_pr_badge`, `build_top_bar_tools_model`, `resolve_tool_click` match across Tasks 1–3.
- **Review Focus:** All 5 edge cases are explicitly covered by unit tests (Tasks 1–2) or dismissal wiring (Task 3).
- **Proportion:** Concise, actionable, no bloated code transcripts.
