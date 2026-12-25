# Top Bar Centered Navigation Tabs Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the top bar's right-aligned `Features` pill, `Context usage` pill, and `…` dropdown with a centered segmented bar of 5 explicit tabs (`Chat`, `Features`, `Workflows`, `PR / MR`, `Extensions`), and remove the redundant `tools_dropdown_open` state.

**Architecture:** Refactor `crates/app/src/top_bar.rs` around a pure 5-tab model (`TopBarTabId`, `TopBarTabItem`, `TopBarNavInput`, `build_top_bar_nav_tabs`) where clicking any tab navigates directly to its view without toggling. Render the segmented bar between two `flex_1` `WindowControlArea::Drag` spacers, keeping only `Toggle Sidebar` on the left and `Settings` (with its status dot) on the right. Remove the now-dead `tools_dropdown_open` flag and dropdown overlay plumbing from `crates/app`.

**Tech Stack:** Rust (Edition 2024), GPUI, Cargo workspace (`agent-desk-app`).

**Spec:** [2026-12-25-top-bar-nav-tabs-design.md](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/docs/superpowers/specs/2026-12-25-top-bar-nav-tabs-design.md)

## Global Constraints

- Keep `agent_desk_core::context_usage` intact; only remove the `top-bar-context-usage-pill` UI from `crates/app/src/top_bar.rs`.
- Do not change `WINDOW_MIN_WIDTH` (`880px`) or `TITLEBAR_BAND_HEIGHT` (`38px`).
- Keep pure model logic separated from `gpui::Render` in `crates/app/src/top_bar.rs` so unit tests run without a GPU.
- Follow existing theme tokens and shortcut tooltips (`OpenFeatures`, `OpenWorkflows`, `OpenPullRequests`, `OpenExtensions`).
- Verification gate before completion:
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --bin agent-desk`

## Review Focus

- `Chat` tab stays highlighted for `ChatViewMode::Chat`, `ChatViewMode::Diff`, and `ChatViewMode::Subagent { .. }` so there is never a frame with zero active tabs.
- Clicking the already-active tool tab (e.g., clicking `Features` while on `Features`) stays on `Features` instead of toggling back to `Chat`.
- `PR / MR` badge hides `0` and caps counts above `99` at `99+`.
- `Features` and `Workflows` status dot priority remains `Amber` (waiting confirm/checkpoint) > `Muted` (offline) > `Positive` (active/running) > `None`.
- All 5 tabs + left/right controls fit cleanly inside `WINDOW_MIN_WIDTH = 880px` while leaving usable `WindowControlArea::Drag` space on both sides of the segmented bar.

---

### Task 1: Pure 5-tab top bar model and unit tests

**Files:**
- Modify: `crates/app/src/top_bar.rs`

**Interfaces:**
- Produces:
  - `pub enum TopBarTabId { Chat, Features, Workflows, PullRequests, Extensions }`
    - `pub fn view_mode(self) -> ChatViewMode`
    - `pub fn shortcut_action(self) -> Option<ShortcutActionId>`
  - `pub struct TopBarTabItem { pub id: TopBarTabId, pub label: &'static str, pub icon: IconName, pub active: bool, pub dot: ToolDotKind, pub count_label: Option<String> }`
  - `pub struct TopBarNavInput { pub chat_view_mode: ChatViewMode, pub features_offline: bool, pub active_feature_count: usize, pub has_waiting_feature_confirm: bool, pub has_running_feature: bool, pub workflows_offline: bool, pub active_workflow_runs: usize, pub has_waiting_checkpoint: bool, pub open_pr_count: usize }`
  - `pub fn build_top_bar_nav_tabs(input: TopBarNavInput) -> [TopBarTabItem; 5]`
  - `pub fn format_pr_badge(count: usize) -> Option<String>` (retained)
  - `pub enum ToolDotKind { None, Muted, Positive, Amber }` (retained)

- [ ] **Step 1: Write failing unit tests for `build_top_bar_nav_tabs` in `crates/app/src/top_bar.rs`**

Add unit tests covering:
- `build_nav_tabs_returns_five_tabs_in_order`: asserts order `[Chat, Features, Workflows, PullRequests, Extensions]`, labels `["Chat", "Features", "Workflows", "PR / MR", "Extensions"]`, icons (`MessageSquare`, `Layers`, `Workflow`, `GitPullRequest`, `Blocks`), `Chat` active when `ChatViewMode::Chat`, and all badges hidden when counts are zero.
- `chat_tab_stays_active_for_diff_and_subagent_modes`: asserts `active == true` only for `Chat` when `chat_view_mode` is `ChatViewMode::Diff` or `ChatViewMode::Subagent { parent_session_id: "p", subagent_id: "s" }`.
- `features_and_workflows_dots_prioritize_amber_over_offline_and_running`: asserts `Amber` beats `Muted` and `Positive`, `Muted` beats `None` when offline, and `Positive` shows when running/active.
- `pr_badge_hides_zero_and_caps_above_99`: asserts `0 -> None`, `1 -> Some("1")`, `99 -> Some("99")`, `150 -> Some("99+")`.
- `shortcut_action_maps_only_the_four_tool_tabs`: asserts `Chat -> None`, `Features -> Some(OpenFeatures)`, `Workflows -> Some(OpenWorkflows)`, `PullRequests -> Some(OpenPullRequests)`, `Extensions -> Some(OpenExtensions)`.

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cargo test -p agent-desk-app top_bar::tests`
Expected: FAIL because `TopBarTabId`, `TopBarTabItem`, `TopBarNavInput`, and `build_top_bar_nav_tabs` are not defined yet.

- [ ] **Step 3: Implement `TopBarTabId`, `TopBarTabItem`, `TopBarNavInput`, and `build_top_bar_nav_tabs` in `crates/app/src/top_bar.rs`**

- `Chat` is active when `!matches!(input.chat_view_mode, ChatViewMode::Features | ChatViewMode::Workflows | ChatViewMode::PullRequests | ChatViewMode::Extensions)`.
- `Features`, `Workflows`, `PullRequests`, and `Extensions` are active only on their exact `ChatViewMode` variant.
- Reuse existing `format_pr_badge` and `ToolDotKind` priority logic from `build_top_bar_tools_model`.
- Keep `build_top_bar_tools_model` only until Task 2 removes its callers, or update all callers in Task 2 so there is no dead code warning.

- [ ] **Step 4: Run top bar unit tests to verify they pass**

Run: `cargo test -p agent-desk-app top_bar::tests`
Expected: PASS

---

### Task 2: Render centered segmented bar, remove `Context usage` pill and `…` dropdown plumbing

**Files:**
- Modify: `crates/app/src/top_bar.rs`
- Modify: `crates/app/src/state.rs` (remove `tools_dropdown_open` field, init, and resets at lines ~1145, ~1306, ~2984, ~4784, ~5760)
- Modify: `crates/app/src/view.rs` (remove `tools_dropdown_open` parameter from `should_render_composer_popovers`, remove Escape dismissal branch at ~6366, remove backdrop clear at ~20805, remove `render_tools_dropdown_overlay` mount at ~21003, update `should_render_composer_popovers` unit test at ~24270)
- Modify: `crates/app/src/sidebar_view.rs` (remove `self.state.tools_dropdown_open = false;` at lines ~1156, ~1178)
- Modify: `crates/app/src/inbox_view.rs` (remove `self.state.tools_dropdown_open = false;` at lines ~276, ~2003)
- Modify: `crates/app/src/menu_nav_view.rs` (remove step 1 `Top-bar Tools dropdown` branch at lines ~453-475)

**Interfaces:**
- Consumes: `TopBarTabId`, `TopBarTabItem`, `TopBarNavInput`, `build_top_bar_nav_tabs` from Task 1.
- Updates: `should_render_composer_popovers` signature drops `tools_dropdown_open: bool`.

- [ ] **Step 1: Update `AgentDeskView::render_top_bar` and `activate_top_bar_tab` in `crates/app/src/top_bar.rs`**

- Replace `top_bar_tools_model` / `activate_top_bar_tool` / `render_tools_dropdown_overlay` / `ContextUsageTooltip` / `ToolMenuId` / `ToolMenuItem` / `TopBarToolsInput` / `TopBarToolsModel` / `resolve_tool_click` / `should_dismiss_tools_dropdown_on_escape` / `tool_row_trailing_order` with:
  - `pub(crate) fn top_bar_nav_tabs(&self) -> [TopBarTabItem; 5]`
  - `pub(crate) fn activate_top_bar_tab(&mut self, tab_id: TopBarTabId, window: &mut gpui::Window, cx: &mut Context<Self>)` — directly opens the destination view (`Chat` calls `self.handle_set_chat_view_mode(ChatViewMode::Chat, cx)`, `Features` calls `self.handle_open_features(None, window, cx)`, `Workflows` calls `self.handle_open_workflows(WorkflowTab::Runs, None, window, cx)`, `PullRequests` calls `self.open_pull_requests_view(true, cx)`, `Extensions` calls `self.open_extensions_view(self.state.extensions.active_tab, false, cx)`).
- Render `render_top_bar` as:
  1. `toggle_sidebar_btn` (left, after `TRAFFIC_LIGHT_RESERVED_WIDTH`)
  2. `div().flex_1().h_full().window_control_area(WindowControlArea::Drag)`
  3. Centered segmented pill container (`rounded(px(8.0))`, `bg(p.bg_card)`, `border_1()`, `border_color(p.border_hairline)`, `p(px(2.0))`, `flex()`, `items_center()`, `gap(px(2.0))`, `flex_shrink_0()`) containing the 5 tab buttons with compact height `px(22.0)`, `px(8.0)`, icon `px(13.0)`, text `px(11.5)`, optional status dot `px(6.0)`, optional `Menlo` `px(10.5)` count badge, and tooltip via `shortcut_tooltip(tab.label, action)` (or plain `tab.label` for `Chat`). Active tab uses `bg(p.bg_raised)` + `border_color(p.border_strong)` (or subtle `p.accent_primary`) + `FontWeight::SEMIBOLD` + `text_color(p.text_primary)`.
  4. `div().flex_1().h_full().window_control_area(WindowControlArea::Drag)`
  5. `settings_btn` (right, preserving `settings_indicator` dot and tooltip).
- Remove the `context_usage_pill` rendering and `tools_btn` rendering from `render_top_bar`.
- Remove obsolete tests for `tools_dropdown_open`, `resolve_tool_click`, `should_dismiss_tools_dropdown_on_escape`, and `tool_row_trailing_order`.

- [ ] **Step 2: Remove `tools_dropdown_open` references across `state.rs`, `view.rs`, `sidebar_view.rs`, `inbox_view.rs`, and `menu_nav_view.rs`**

- Cleanly remove each reference listed in Files above, including updating `should_render_composer_popovers` and its unit test in `crates/app/src/view.rs`.
- Keep all other overlay/modal close behavior untouched.

- [ ] **Step 3: Run full verification gate**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
*(If `xcode-select` points to CommandLineTools, prefix with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`.)*
Expected: 0 errors, 0 warnings, all tests pass, binary builds cleanly.

- [ ] **Step 4: Commit changes**

```bash
git add crates/app/src/top_bar.rs crates/app/src/state.rs crates/app/src/view.rs crates/app/src/sidebar_view.rs crates/app/src/inbox_view.rs crates/app/src/menu_nav_view.rs docs/superpowers/specs/2026-12-25-top-bar-nav-tabs-design.md docs/superpowers/plans/2026-12-25-top-bar-nav-tabs.md
git commit -m "feat(app): replace top bar dropdown with centered navigation tabs"
```

*(Note: verify branch state before committing; follow `AGENTS.md` branch convention if currently on `main`.)*
