# Bottom Status Bar & Right Pane 2 Tab (`Diff` / `Files`) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a full-width 28px bottom status bar (`crates/app/src/bottom_bar.rs`), unify the existing `right_pane` with `Diff | Files` tabs, and remove duplicate controls from `top_bar.rs`, `sidebar_view.rs`, and `chat_view.rs`.

**Architecture:** Follow the existing `top_bar.rs` pattern: keep pure data structures and formatting helpers inside `bottom_bar.rs` (unit-tested without GPU) and keep `gpui::Render` thin. Reuse the existing `right_pane` split container and `diff_split_pct` resize logic inside `chat_view.rs:1585-1652` with a new `RightPaneTab::{Diff, Files}` enum and single-row tab header (~30px).

**Tech Stack:** Rust Edition 2024, GPUI, `agent-desk-app` (`crates/app` only — no changes to `crates/core`, `crates/server`, or `web/`).

**Spec:** [2026-12-25-bottom-bar-and-right-pane-tabs-design.md](../specs/2026-12-25-bottom-bar-and-right-pane-tabs-design.md)

## Global Constraints

- Only modify `crates/app`; **do not** modify `crates/core`, `crates/server`, or `web/`.
- No new external dependencies in `Cargo.toml`.
- Rust Edition 2024; use safe arithmetic (`saturating_*`), avoid `unwrap()`/`expect()` in production code.
- Keep pure model/state separated from `gpui::Render` so unit tests run without GPU.
- Bottom bar height: `28.0px`; `right_pane` tab bar height: `30.0px`.
- No duplicate controls across `top_bar.rs`, `sidebar_view.rs`, `chat_view.rs`, and `bottom_bar.rs`.
- Layout must stay usable at `WINDOW_MIN_WIDTH = 880.0` (`truncate()` + `flex_shrink_0()`).
- Verification gate before finishing: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`.

## Review Focus

1. **No active session or full-width tool screen (`Workflows`, `PullRequests`, `Extensions`, `Features`):** `project/branch/+add -del`, `Auto approve`, `context usage`, and `right_pane` toggle must hide cleanly while `toggle_sidebar`, `need you`, `theme`, and `version` remain visible.
2. **Narrow window (`880px`):** long project/branch names must truncate instead of overlapping the center `need you` / `Auto approve` group or right-side controls.
3. **`need you` count is `0` vs `> 0` vs `> 99`:** badge is hidden at `0`, shows `1 need you` / `N need you` for `1..=99`, and caps at `99+ need you` above `99`.
4. **Switching between `Diff` and `Files` tabs while `markdown_panel` has unsaved edits/comments:** switching to `Diff` must hide the markdown editor without discarding unsaved `dirty`/comment state, and switching back to `Files` restores it.
5. **Diff summary absent or zero (`total_additions == 0 && total_deletions == 0`):** omit the `+0 -0` counters so the bar stays uncluttered; show only non-zero or present diff counts cleanly.

---

### Task 1: Pure `RightPaneTab` enum & `BottomBarModel`

**Files:**
- Modify: `crates/app/src/shell_layout.rs` (add `RightPaneTab` enum)
- Create: `crates/app/src/bottom_bar.rs` (pure model, helpers, unit tests)
- Modify: `crates/app/src/main.rs` (declare `mod bottom_bar;`)

**Interfaces:**
- Produces:
  - `shell_layout::RightPaneTab`: `#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)] pub enum RightPaneTab { #[default] Diff, Files }`
  - `bottom_bar::BOTTOM_BAR_HEIGHT: f32 = 28.0`
  - `bottom_bar::RIGHT_PANE_TAB_BAR_HEIGHT: f32 = 30.0`
  - `bottom_bar::AutoApproveChipState { pub label: &'static str, pub enabled: bool, pub inherited: bool, pub pending: bool }`
  - `bottom_bar::BottomBarInput` (all fields public: `sidebar_collapsed: bool`, `show_session_controls: bool`, `project_label: Option<String>`, `branch_label: Option<String>`, `diff_stats: Option<(usize, usize)>`, `need_you_count: usize`, `auto_approve: Option<AutoApproveChipState>`, `context_usage: Option<SessionContextUsage>`, `theme_mode: ThemeMode`, `app_version: &'static str`, `update_available: bool`, `right_pane_open: bool`, `right_pane_available: bool`)
  - `bottom_bar::BottomBarModel` (computed labels + visibility flags)
  - `bottom_bar::format_need_you_label(count: usize) -> Option<String>`
  - `bottom_bar::theme_mode_label(mode: ThemeMode) -> &'static str`
  - `bottom_bar::format_version_label(version: &str) -> String`
  - `bottom_bar::build_bottom_bar_model(input: BottomBarInput) -> BottomBarModel`

- [ ] **Step 1: Add `RightPaneTab` to `crates/app/src/shell_layout.rs`**
  - Add `#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)] pub enum RightPaneTab { #[default] Diff, Files }`.

- [ ] **Step 2: Create `crates/app/src/bottom_bar.rs` with failing unit tests first**
  - Tests to write inside `#[cfg(test)] mod tests`:
    - `format_need_you_label_hides_zero_and_caps_above_99` (`0 -> None`, `1 -> Some("1 need you")`, `12 -> Some("12 need you")`, `150 -> Some("99+ need you")`)
    - `theme_mode_label_returns_dark_or_light` (`Dark -> "Dark"`, `Light -> "Light"`)
    - `format_version_label_prefixes_v` (`"1.2.3" -> "v1.2.3"`, `"v1.2.3" -> "v1.2.3"`)
    - `build_model_hides_session_controls_when_unavailable` (when `show_session_controls: false`, `project_label`, `branch_label`, `diff_stats`, `auto_approve`, `context_usage` are `None` and `right_pane_available` is `false`, while `need_you_label`, `theme_label`, `version_label` remain populated)
    - `build_model_omits_zero_diff_stats` (`Some((0, 0)) -> None`, `Some((12, 3)) -> Some((12, 3))`)

- [ ] **Step 3: Declare `mod bottom_bar;` in `crates/app/src/main.rs` and run tests to confirm failure (RED)**
  - Run: `cargo test -p agent-desk-app bottom_bar::tests`
  - Expected: FAIL (functions not implemented yet).

- [ ] **Step 4: Implement pure types & helper functions in `crates/app/src/bottom_bar.rs`**
  - Implement `format_need_you_label`, `theme_mode_label`, `format_version_label`, and `build_bottom_bar_model` cleanly with zero `unwrap()`.

- [ ] **Step 5: Run tests to verify GREEN**
  - Run: `cargo test -p agent-desk-app bottom_bar::tests`
  - Expected: PASS (all 5 tests pass).

- [ ] **Step 6: Commit Task 1**
  ```bash
  git add crates/app/src/shell_layout.rs crates/app/src/bottom_bar.rs crates/app/src/main.rs
  git commit -m "feat(app): add pure bottom bar model and RightPaneTab"
  ```

---

### Task 2: GPUI `render_bottom_bar` & Root Mount + Toggle Handlers

**Files:**
- Modify: `crates/app/src/bottom_bar.rs` (add `impl AgentDeskView` rendering & input builder)
- Modify: `crates/app/src/view.rs` (add `pub(crate) right_pane_tab: RightPaneTab` field, mount `self.render_bottom_bar(p, cx)` at the bottom of `root`, add `toggle_right_pane`, `select_right_pane_tab`, `open_need_you_item` methods)

**Interfaces:**
- Consumes: `bottom_bar::*`, `shell_layout::RightPaneTab`, `inbox_state::collect_needs_approval_items`, `context_usage::format_context_usage_badge`, `WorkspaceState::format_context_usage_breakdown`, `AgentDeskView::toggle_sidebar`, `AgentDeskView::toggle_auto_approve`, `AgentDeskView::toggle_theme_mode`, `AgentDeskView::open_settings_modal`, `AgentDeskView::handle_set_chat_view_mode`, `AgentDeskView::handle_toggle_files_panel`.
- Produces:
  - `AgentDeskView::render_bottom_bar(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div`
  - `AgentDeskView::toggle_right_pane(&mut self, cx: &mut Context<Self>)`
  - `AgentDeskView::select_right_pane_tab(&mut self, tab: RightPaneTab, cx: &mut Context<Self>)`
  - `AgentDeskView::open_need_you_item(&mut self, cx: &mut Context<Self>)`

- [ ] **Step 1: Add `right_pane_tab: RightPaneTab` to `AgentDeskView` in `crates/app/src/view.rs`**
  - Initialize to `RightPaneTab::Diff`.
  - Implement:
    - `select_right_pane_tab(&mut self, tab: RightPaneTab, cx)`:
      - Sets `self.right_pane_tab = tab`.
      - When `RightPaneTab::Diff`: leaves `markdown_panel` state intact (do NOT call `close()` so unsaved edits/comments survive), switches `self.handle_set_chat_view_mode(ChatViewMode::Diff, cx)` only when not in `Diff`.
      - When `RightPaneTab::Files`: ensures `markdown_panel` is open for the active session (calling `self.handle_toggle_files_panel(cx)` if not currently open for that session).
    - `toggle_right_pane(&mut self, cx)`:
      - If currently open (either `ChatViewMode::Diff` or `markdown_panel` open for active session): sets `ChatViewMode::Chat` and hides/closes the pane cleanly (preserving tab in `self.right_pane_tab`). Wait: per Review Focus #4, track `self.right_pane_open: bool` or close `markdown_panel` only when no unsaved edits — even cleaner: add `pub(crate) right_pane_tab: RightPaneTab` and `pub(crate) right_pane_files_visible: bool` so switching tabs to `Diff` simply hides the Files UI without destroying `markdown_panel` draft/comment state!
    - `open_need_you_item(&mut self, cx)`:
      - Calls `collect_needs_approval_items(&self.state)`; if non-empty, navigates/selects the first pending session/workflow item (and ensures we exit full-width tool screens if needed).

- [ ] **Step 2: Implement `render_bottom_bar` in `crates/app/src/bottom_bar.rs`**
  - 3 flex groups (`justify_between`, `items_center`, `h(px(BOTTOM_BAR_HEIGHT))`, `border_t_1()`, `border_color(p.border_hairline)`, `bg(p.bg_deep)`):
    - **Left (`min_w(0)`):** `bottom-bar-toggle-sidebar-btn` | divider | project dot + truncated name | git icon + truncated branch | `+N` (`p.diff_add_ink`) `-M` (`p.diff_del_ink`) (clicking project/branch/stats calls `select_right_pane_tab(RightPaneTab::Diff, cx)`).
    - **Center (`flex_shrink_0`):** optional `bottom-bar-need-you-btn` (`AlertTriangle` + amber text) | optional `bottom-bar-auto-approve-btn` (`ShieldCheck` + label, calls `toggle_auto_approve(AutoApproveScope::Session, ...)`).
    - **Right (`flex_shrink_0`):** optional `bottom-bar-context-usage-pill` (with `ContextUsageTooltip` showing `format_context_usage_breakdown`) | `bottom-bar-theme-btn` (Sun/Moon icon + `Dark`/`Light`) | `bottom-bar-version-btn` (`vX.Y.Z` + dot if `update_available`, opens `SettingsTab::General`) | optional `bottom-bar-toggle-right-pane-btn` (`PanelRight` / `PanelRightClose`).

- [ ] **Step 3: Mount `root = root.child(self.render_bottom_bar(p, cx));` right after `root = root.child(columns);` in `crates/app/src/view.rs:21016`**

- [ ] **Step 4: Build and test**
  - Run: `cargo test -p agent-desk-app bottom_bar::tests`
  - Expected: PASS.

- [ ] **Step 5: Commit Task 2**
  ```bash
  git add crates/app/src/bottom_bar.rs crates/app/src/view.rs
  git commit -m "feat(app): render full-width bottom status bar"
  ```

---

### Task 3: Unified `Diff | Files` Tab Header in `right_pane`

**Files:**
- Modify: `crates/app/src/chat_view.rs:885-980, 1585-1660` (add `render_right_pane_tab_bar`, wire `right_pane_tab` & `right_pane_files_visible`)

**Interfaces:**
- Consumes: `shell_layout::RightPaneTab`, `bottom_bar::RIGHT_PANE_TAB_BAR_HEIGHT`, `AgentDeskView::select_right_pane_tab`, `AgentDeskView::toggle_right_pane`.
- Produces:
  - `AgentDeskView::render_right_pane_tab_bar(&self, session_id: &str, p: &'static ThemeTokens, cx: &mut Context<Self>) -> Div`

- [ ] **Step 1: Add `render_right_pane_tab_bar` in `crates/app/src/chat_view.rs`**
  - Single row (`h(px(RIGHT_PANE_TAB_BAR_HEIGHT))`, `border_b_1()`, `border_color(p.border_hairline)`, `bg(p.bg_card)`, `flex_row`, `items_center`, `justify_between`):
    - Left:
      - Tab `Diff` (`right-pane-tab-diff`): `FileDiff` icon + `"Diff"` + optional changed file count badge.
      - Tab `Files` (`right-pane-tab-files`): `Book` icon + `"Files"` + amber dot when `self.markdown_panel.has_dirty_or_comments_for_session(session_id)`.
      - Active tab uses `p.text_primary`, bottom accent indicator (`border_b_2().border_color(p.accent_primary)`), inactive uses `p.text_secondary`.
    - Right: close icon button (`right-pane-close-btn`, `IconName::X`, calls `this.toggle_right_pane(cx)`).

- [ ] **Step 2: Mount `render_right_pane_tab_bar` at the top of `right_pane` in `crates/app/src/chat_view.rs:1613-1630`**
  - When `self.right_pane_tab == RightPaneTab::Files` and `is_markdown_panel_open`: render `render_right_pane_tab_bar` + `render_markdown_panel(p, cx)`.
  - Otherwise: render `render_right_pane_tab_bar` + `render_diff_split_header(sid, p, cx)` (without duplicating the close button) + `render_diff_body(p, cx)`.
  - Update `is_markdown_panel_open` visibility check to respect `self.right_pane_tab == RightPaneTab::Files && self.right_pane_files_visible`.

- [ ] **Step 3: Compile & run `chat_view` tests**
  - Run: `cargo test -p agent-desk-app chat_view::tests`
  - Expected: PASS.

- [ ] **Step 4: Commit Task 3**
  ```bash
  git add crates/app/src/chat_view.rs
  git commit -m "feat(app): add Diff and Files tabs to right pane header"
  ```

---

### Task 4: Remove Duplicate Controls & Run Full Verification Gates

**Files:**
- Modify: `crates/app/src/top_bar.rs:296-325, 467-512` (remove `toggle_sidebar_btn` and `context_usage_pill`; keep `Features`, `Tools`, `Settings`, and window drag region)
- Modify: `crates/app/src/sidebar_view.rs:1504` (remove `.child(self.render_sidebar_footer(cx, p))` and dead `render_sidebar_footer` helper while keeping `footer_node_label` if still tested/referenced)
- Modify: `crates/app/src/chat_view.rs:1553, 1578, 2200-2485` (remove `render_chat_bottom_bar` calls and helper)

- [ ] **Step 1: Remove `toggle_sidebar_btn` and `context_usage_pill` from `crates/app/src/top_bar.rs`**
  - Clean up unused `ContextUsageTooltip` in `top_bar.rs` (moved to `bottom_bar.rs`).
- [ ] **Step 2: Remove `render_sidebar_footer` call and dead method from `crates/app/src/sidebar_view.rs`**
  - Note: keep `settings_indicator` (still used in `top_bar.rs`).
- [ ] **Step 3: Remove `render_chat_bottom_bar` calls and dead method from `crates/app/src/chat_view.rs`**
- [ ] **Step 4: Run full workspace verification gates**
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  cargo build --bin agent-desk
  ```
  *(On macOS, prepend `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if `xcode-select` points to CommandLineTools.)*
  - Expected: 0 errors, 0 warnings, all tests pass, binary builds cleanly.
- [ ] **Step 5: Commit Task 4**
  ```bash
  git add crates/app/src/top_bar.rs crates/app/src/sidebar_view.rs crates/app/src/chat_view.rs
  git commit -m "refactor(app): remove duplicate controls moved to bottom bar"
  ```
