# UI Part 2 — Session Inbox & SessionCard (Column 2) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Rebuild Column 2 (Session Inbox & `SessionCard`/`SubSessionItem`) in `agent-desk-app` to match the Go `agent-manager` look and UX in English on `ThemeTokens`, adding the Filter Popover, Active Filter Pills, Needs Approval section, Session Context Menu, `Recently finished` sorting, `Show more` pagination, and removing the Light-mode exception for Column 2.

**Architecture:** Isolate pure state, sorting, pagination, header/menu/approval models into `crates/app/src/inbox_state.rs` (plus minimal filter/unread/pagination fields on `WorkspaceState` in `state.rs`), and isolate all Column 2 GPUI rendering and root-overlay popovers into `crates/app/src/inbox_view.rs`. Reuse Part 1's `ThemeTokens`, `icons::icon`, `ui_kit`, `sidebar_view::ProjectAppearance`, and `lifecycle_meta_en` with zero new crate dependencies.

**Tech Stack:** Rust 2024, `gpui 0.2.2`, `serde`/`serde_json` (already in `crates/app`), Lucide-derived 24×24 stroke-1.5 SVG icons embedded via `include_bytes!`.

**Spec:** `docs/superpowers/specs/2026-12-20-ui-part2-session-inbox-design.md`

## Global Constraints

- Only modify files inside `crates/app/` (and roadmap docs if noted); keep `crates/core`, `crates/server`, `web/`, and `Cargo.toml` untouched.
- Zero new crate dependencies; keep `gpui = "0.2.2"`.
- Zero hardcoded hex colors in `inbox_state.rs` and `inbox_view.rs` (all colors come from `ThemeTokens` or `theme::label_color_tokens`).
- Keep `~/.agent-manager/hub.db` 100% read-only; no new `state.db` keys in Part 2 (`unread_completed_session_ids` is in-memory only).
- All Column 2 visible copy and updated status/lifecycle/relative-time helpers are in English matching Go (`All sessions`, `Running sessions`, `Recently finished`, `Needs approval`, `Pinned`, `Active`, `Recent`, `Show more (N remaining)`, `Just now`, `5m`, `2h`, `3d`).
- Keep Column 3 on `LEGACY_CONTENT_BG` (`0x09090b`) in Light mode with explicit `.text_color(rgb(0xf4f4f5))` on `col3_wrapped` so unmigrated Column 3 content stays readable until Part 3.
- Every cargo/git command on macOS should use `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if `xcode-select` points to CommandLineTools, and `NotificationTimeoutSeconds` (60–120s) for test suites.
- Before final completion, all 4 `AGENTS.md` gates must pass with 0 errors and 0 warnings: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`.

## Review Focus

1. **Delete guard in right-click Session Context Menu:** A session that is `Running`, `WaitingPermission`, has queued prompts, or has an active workflow run must have `Delete session` disabled with `IconName::Lock` and a blocker reason so right-click cannot bypass `confirm_delete_session` checks. (Pinned in Task 3)
2. **Thread-safe `Show more` pagination:** `visible_recent_count` (default `20`, step `+20`) must slice by **root threads** without splitting parent–child groups, compute `ShowMore { remaining }` accurately in both partitioned `Recent` and flat `Recently finished` modes, and reset to `20` whenever any filter changes. (Pinned in Task 3)
3. **`Recently finished` thread sorting & unread dot lifecycle:** A thread's `Recently finished` sort key must take the max `last_completed_at_ms` across parent and children; completing a turn in the background marks the session unread while completing on the already-open active session does not; selecting the session clears unread immediately. (Pinned in Task 3)
4. **Light-mode contrast boundary across Columns 1–3:** `content_surfaces(ThemeMode::Light, p)` switches Column 2 to `p.bg_session_list`/`p.border_hairline` while preserving dark `LEGACY_CONTENT_BG` for Column 3; all 8 `label_color_tokens` provide distinct Dark and Light `bg`/`border`/`ink`/`dot` tokens with `slate` fallback. (Pinned in Task 2)
5. **Popover exclusivity & `Escape` precedence:** Opening `session_context_menu`, `inbox_filter_open`, or `sidebar_popover` dismisses the other two so overlays never stack, and `Escape` dismisses in strict order (`session_context_menu` → `inbox_filter_open` → `sidebar_popover` → `resolve_root_escape_action`). (Pinned in Task 7)

---

### Task 1: Branch Setup & 10 Part 2 SVG Icons

**Files:**
- Create: `crates/app/assets/icons/{panel-left,panel-left-close,sliders,pin,pencil,columns-2,rows-2,lock,arrow-right,git-branch-plus}.svg`
- Modify: `crates/app/src/icons.rs`

**Interfaces:**
- Consumes: Existing `AgentDeskAssets`, `IconName`, `icon()` in `crates/app/src/icons.rs`; SVG geometry from `../agent-manager/web/src/components/Icon.tsx`.
- Produces: 10 new `IconName` variants (`PanelLeft`, `PanelLeftClose`, `Sliders`, `Pin`, `Pencil`, `Columns2`, `Rows2`, `Lock`, `ArrowRight`, `GitBranchPlus`) included in `IconName::ALL` (`[Self; 59]`), `asset_path`, and `icon_bytes`.

- [ ] **Step 1: Create feature branch from Part 1 HEAD**

Run: `git checkout -b feat/ui-part2-session-inbox`
Expected: Switched to a new branch `feat/ui-part2-session-inbox` off `feat/ui-part1-design-system-sidebar`.

- [ ] **Step 2: Write the failing test in `crates/app/src/icons.rs`**

```rust
#[test]
fn part2_inbox_icons_present_and_loadable() {
    let assets = AgentDeskAssets;
    let required = [
        IconName::PanelLeft,
        IconName::PanelLeftClose,
        IconName::Sliders,
        IconName::Pin,
        IconName::Pencil,
        IconName::Columns2,
        IconName::Rows2,
        IconName::Lock,
        IconName::ArrowRight,
        IconName::GitBranchPlus,
    ];
    for name in required {
        assert!(IconName::ALL.contains(&name));
        let bytes = assets
            .load(name.asset_path())
            .expect("load")
            .expect("asset bytes");
        let svg = std::str::from_utf8(&bytes).expect("utf8");
        assert!(svg.contains("stroke=\"currentColor\""));
    }
}
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cargo test -p agent-desk-app icons::tests::part2_inbox_icons_present_and_loadable`
Expected: FAIL to compile — missing `IconName` variants.

- [ ] **Step 4: Add the 10 SVG files and wire them into `crates/app/src/icons.rs`**

Port exact 24×24 `stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"` SVG markup from `../agent-manager/web/src/components/Icon.tsx` into `crates/app/assets/icons/*.svg` matching the format of `folder.svg`. Add the 10 variants to `IconName`, `IconName::ALL` (`[Self; 59]`), `asset_path`, and `icon_bytes`.

- [ ] **Step 5: Run icon tests to verify pass**

Run: `cargo test -p agent-desk-app icons::tests`
Expected: PASS (all 3 icon tests pass).

- [ ] **Step 6: Commit**

```bash
git add crates/app/assets/icons/ crates/app/src/icons.rs
git commit -m "feat(app): add Part 2 inbox Lucide SVG icons"
```

---

### Task 2: `LabelColorTokens` (8 Colors × Dark/Light) & Remove Column 2 Light-Mode Exception

**Files:**
- Modify: `crates/app/src/theme.rs`

**Interfaces:**
- Consumes: `ThemeMode`, `ThemeTokens`, `ContentSurfaces`, `content_surfaces` in `crates/app/src/theme.rs`.
- Produces:
  - `pub struct LabelColorTokens { pub bg: Rgba, pub border: Rgba, pub ink: Rgba, pub dot: Rgba }`
  - `pub fn label_color_tokens(color: &str, mode: ThemeMode) -> LabelColorTokens`
  - Updated `content_surfaces(mode: ThemeMode, p: &'static ThemeTokens) -> ContentSurfaces` where `ThemeMode::Light` uses `root_bg: p.bg_deep`, `col2_bg: p.bg_session_list`, `col2_border: p.border_hairline`, and keeps `col3_bg: rgb(LEGACY_CONTENT_BG)`.

- [ ] **Step 1: Write failing tests in `crates/app/src/theme.rs`**

```rust
#[test]
fn label_color_tokens_cover_eight_colors_dark_and_light_with_slate_fallback() {
    let names = ["blue", "red", "purple", "amber", "green", "teal", "pink", "slate"];
    for name in names {
        let dark = label_color_tokens(name, ThemeMode::Dark);
        let light = label_color_tokens(name, ThemeMode::Light);
        assert_ne!(dark.bg, light.bg, "{name} bg must differ between dark/light");
        assert_ne!(dark.ink, light.ink, "{name} ink must differ between dark/light");
        assert_ne!(dark.dot, light.dot, "{name} dot must differ between dark/light");
    }
    assert_eq!(label_color_tokens(" Blue ", ThemeMode::Dark), label_color_tokens("blue", ThemeMode::Dark));
    assert_eq!(label_color_tokens("unknown", ThemeMode::Light), label_color_tokens("slate", ThemeMode::Light));
    assert_eq!(label_color_tokens("", ThemeMode::Dark), label_color_tokens("slate", ThemeMode::Dark));
}

#[test]
fn content_surfaces_light_mode_uses_theme_for_col2_and_legacy_dark_for_col3() {
    let p = palette(ColorSchemeId::Default, ThemeMode::Light);
    let s = content_surfaces(ThemeMode::Light, p);
    assert_eq!(s.root_bg, p.bg_deep);
    assert_eq!(s.col2_bg, p.bg_session_list);
    assert_eq!(s.col2_border, p.border_hairline);
    assert_eq!(s.col3_bg, rgb(0x09090b));
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-app theme::tests`
Expected: FAIL — `label_color_tokens` undefined and existing Light-mode `content_surfaces` assertions mismatch.

- [ ] **Step 3: Implement `LabelColorTokens`, `label_color_tokens`, and update `content_surfaces` in `crates/app/src/theme.rs`**

Port exact RGBA values for all 8 colors (`blue`, `red`, `purple`, `amber`, `green`, `teal`, `pink`, `slate`) in both Dark and Light polarity from `../agent-manager/web/src/styles.css:22147-22258` (fallback to `slate` for unknown/empty strings; trim + lowercase). Update `content_surfaces` for `ThemeMode::Light` (`root_bg: p.bg_deep`, `col2_bg: p.bg_session_list`, `col2_border: p.border_hairline`, `col3_bg: rgb(LEGACY_CONTENT_BG)`), removing now-unused `LEGACY_INBOX_BG` / `LEGACY_INBOX_BORDER` constants and updating the older Part 1 `content_surfaces` test expectation to match.

- [ ] **Step 4: Run theme tests to verify pass**

Run: `cargo test -p agent-desk-app theme::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/theme.rs
git commit -m "feat(app): add Dark/Light label_color_tokens and enable Light mode for Column 2"
```

---

### Task 3: Pure Inbox State (`inbox_state.rs`) & `WorkspaceState` Filter / Unread / Pagination Extensions (`state.rs`)

**Files:**
- Create: `crates/app/src/inbox_state.rs`
- Modify: `crates/app/src/state.rs`
- Modify: `crates/app/src/main.rs` (add `mod inbox_state;`)

**Interfaces:**
- Consumes: `WorkspaceState`, `Session`, `AgentType`, `SessionLifecycleState`, `SessionStatus`, `SessionStatusFilter`, `WorkflowRunStatus`, `IconName`, `ProjectAppearance` (`sidebar_view`), `is_recently_finished_session`.
- Produces in `crates/app/src/inbox_state.rs`:
  - `pub const DEFAULT_VISIBLE_RECENT_THREADS: usize = 20;`
  - `pub const VISIBLE_RECENT_STEP: usize = 20;`
  - `pub const INTEGRATED_AGENT_FILTER_ORDER: [AgentType; 6]` (`Antigravity`, `OpenCode`, `Codex`, `Cline`, `Cursor`, `Devin`)
  - `pub enum SessionMenuSource { Button, Context }`
  - `pub struct SessionContextMenuState { pub session_id: String, pub position: Point<Pixels>, pub source: SessionMenuSource }`
  - `pub enum InboxHeaderLeading { None, ProjectIcon { icon: IconName, color: Option<String> }, ProjectDot { color: String }, StatusDot { active: bool, is_finished: bool } }`
  - `pub struct InboxHeaderModel { pub title: String, pub tooltip: String, pub leading: InboxHeaderLeading }`
  - `pub enum ActiveFilterPill { Status(SessionStatusFilter), Project(String), Group { id: String, name: String }, Agent(AgentType), Lifecycle(SessionLifecycleState), Label { id: String, name: String, color: String } }`
  - `pub enum InboxApprovalItem { WorkflowCheckpoint { run_id: String, template_name: String, step_label: String, session_id: Option<String> }, Permission { perm_id: String, session_id: String, parent_session_id: Option<String>, subagent_id: Option<String>, title: String, subtitle: String } }`
  - `pub enum SessionMenuAction { Open, CreateSubSession, DetachFromParent, SplitRight, SplitDown, TogglePin, Rename, MoveProject, AttachParent, DeleteSession }`
  - `pub enum SessionMenuItem { Action { action: SessionMenuAction, icon: IconName, label: &'static str, danger: bool, disabled: bool, locked_reason: Option<&'static str> }, Divider }`
  - `pub fn build_inbox_header_model(state: &WorkspaceState, now_ms: i64) -> InboxHeaderModel`
  - `pub fn active_filter_pills(state: &WorkspaceState) -> Vec<ActiveFilterPill>`
  - `pub fn active_filter_count(state: &WorkspaceState) -> usize`
  - `pub fn collect_needs_approval_items(state: &WorkspaceState) -> Vec<InboxApprovalItem>`
  - `pub fn session_delete_blocker(state: &WorkspaceState, session_id: &str) -> Option<&'static str>`
  - `pub fn build_session_context_menu_items(state: &WorkspaceState, session_id: &str) -> Vec<SessionMenuItem>`
  - `pub fn session_menu_height_px(items: &[SessionMenuItem]) -> f32`
  - `pub fn strip_markdown_summary(raw: &str) -> String`
- Produces in `crates/app/src/state.rs`:
  - `WorkspaceState` fields: `pub selected_agent: Option<AgentType>`, `pub unread_completed_session_ids: HashSet<String>`, `pub visible_recent_count: usize`
  - `InboxRow::ShowMore { remaining: usize }`
  - `WorkspaceState` methods: `set_agent_filter`, `load_more_inbox_sessions`, `reset_visible_recent_count`, `acknowledge_completed_session`, `is_session_unread_completed`, `has_unread_recently_finished`, `filtered_sessions_without_status`, `build_inbox_rows_at`
  - English `format_relative_time`: `"Just now"`, `"{m}m"`, `"{h}h"`, `"{d}d"`.

- [ ] **Step 1: Write failing tests in `crates/app/src/inbox_state.rs` and `crates/app/src/state.rs`**

Cover all 3 Review Focus areas owned by this task plus core behavior:
- `agent_filter_combines_with_project_status_and_clears`: setting `selected_agent = Some(AgentType::Codex)` filters sessions, updates `has_active_filters()`, resets `visible_recent_count`, and clears on `clear_filters()`.
- `show_more_pagination_slices_by_root_thread_without_splitting_children`: 22 recent root threads (with one expanded parent having 2 children) renders 20 root threads + children + `InboxRow::ShowMore { remaining: 2 }`; calling `load_more_inbox_sessions()` shows all 22 with no `ShowMore` row; changing a filter resets `visible_recent_count` back to `20`.
- `recently_finished_sorts_by_latest_completed_at_across_thread_and_paginates`: in `finished_only` mode, `build_inbox_rows_at(now)` emits a flat list (no `"Pinned"`/`"Active"`/`"Recent"` headers) ordered by max `last_completed_at_ms` across parent/children, honoring `visible_recent_count` + `ShowMore`.
- `unread_completed_marks_background_turn_skips_active_and_clears_on_select`: `AcpEvent::TurnCompleted` (non-cancelled, no error) adds background session to `unread_completed_session_ids`, sets `last_completed_at_ms` on synthetic session, skips currently active chat session, and `select_session` clears it.
- `session_delete_blocker_blocks_running_waiting_queued_and_active_workflow`: verifies `DeleteSession` item in `build_session_context_menu_items` has `disabled: true` and `locked_reason.is_some()` for active/queued/workflow-locked sessions and `disabled: false` for idle unlocked sessions.
- `inbox_header_model_and_active_filter_pills_reflect_scope`: checks dynamic titles (`All sessions`, `Running sessions`, `Recently finished`, project name, group name), `active_filter_count`, and pill removal items.
- `collect_needs_approval_items_includes_checkpoints_and_permissions`: verifies both `WaitingCheckpoint` runs and `pending_permissions` appear.
- `format_relative_time_uses_concise_english_units`: `"Just now"`, `"5m"`, `"2h"`, `"3d"`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-app inbox_state`
Expected: FAIL — `inbox_state` module/functions and new `WorkspaceState` fields do not exist yet.

- [ ] **Step 3: Implement `crates/app/src/inbox_state.rs` and update `crates/app/src/state.rs` + `crates/app/src/main.rs`**

Key details pinned by spec:
- Section headers in `build_inbox_rows_at`: `"Pinned"`, `"Active"`, `"Recent"` (replacing `"Đã ghim"`, `"Đang hoạt động"`, `"Gần đây"`).
- `filtered_sessions_at` applies `selected_agent` after `selected_label_id`. `filtered_sessions_without_status` applies all active filters except `only_active`/`finished_only` so the Filter Popover displays accurate `All / Running / Finished` counts.
- `apply_acp_event` (`TurnCompleted` with `!cancelled && !has_error`): update synthetic session's `last_completed_at_ms = Some(now_ms)`; if `!self.is_active_chat_session(&session_id)`, insert into `unread_completed_session_ids`. Also in `replace_snapshot_with_meta`, capture pre-replace statuses (`Running | WaitingPermission`) and mark sessions that transitioned to `Idle` with `is_recently_finished_session(..., now_ms)` (when not currently active chat session) as unread.
- `select_session` removes `session_id` from `unread_completed_session_ids`.
- `reconcile_removed_entities` prunes `unread_completed_session_ids` to existing session IDs.
- Update any existing `state.rs` tests asserting `"Vừa xong"` / `"p"` / `"g"` / `"ngày"` or `"Đã ghim"` / `"Đang hoạt động"` / `"Gần đây"` to the new English strings.
- Update the match arm in `crates/app/src/view.rs` (`render_inbox` list closure) temporarily for `InboxRow::ShowMore` so the crate compiles cleanly after Task 3.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p agent-desk-app inbox_state && cargo test -p agent-desk-app state::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/main.rs crates/app/src/inbox_state.rs crates/app/src/state.rs crates/app/src/view.rs
git commit -m "feat(app): add inbox_state pure models, agent filter, unread completed, and pagination"
```

---

### Task 4: English Status/Lifecycle Helpers & Shared Split/Rename Entrypoints (`view.rs` & `desktop_ux_view.rs`)

**Files:**
- Modify: `crates/app/src/desktop_ux_view.rs`
- Modify: `crates/app/src/view.rs`

**Interfaces:**
- Consumes: `SplitDirection`, `SplitLeafTarget`, `SessionStatus`, `SessionLifecycleState`, `SubagentInfo`.
- Produces:
  - `AgentDeskView::handle_open_session_in_split(&mut self, session_id: String, direction: SplitDirection, cx: &mut Context<Self>)` in `desktop_ux_view.rs` (`handle_open_session_in_right_split` delegates to `SplitDirection::Column`).
  - `AgentDeskView::open_session_and_start_rename(&mut self, session_id: String, window: &mut Window, cx: &mut Context<Self>)` in `view.rs`.
  - Updated English strings for `status_badge_meta` (`"Running"`, `"Approval"`, `"Ready"`, `"Error"`), `inbox_status_badge_meta` (`"Subagents"`), `inbox_active_subagents_summary` (`"Working: ..."`), `lifecycle_label` (`"Active"`, `"On Hold"`, `"Complete"`, `"Dropped"`), and `project_auto_approve_label` (`"Auto-Approve: On"` / `"Auto-Approve: Off"` or `"{clean}: Auto-Approve On"`).
  - Visibility promoted to `pub(crate)` on existing `AgentDeskView` fields/methods consumed by `inbox_view.rs` (`inbox_list`, `inbox_rows`, `labels_by_id`, `groups_by_id`, `auto_approve_pending`, `mutate_session_pin`, `mutate_session_parent`, `open_move_project_modal`, `open_attach_parent_modal`, `open_delete_session_modal`, `handle_begin_new_session_draft`, `handle_begin_sub_session_draft`, `toggle_auto_approve`, `update_selection_and_notify`).

- [ ] **Step 1: Update/add failing unit tests in `crates/app/src/view.rs`**

Update `status_badge_meta_returns_*`, `lifecycle_label_returns_*`, `inbox_status_badge_meta_*`, `inbox_active_subagents_summary_*`, and `project_auto_approve_label_*` tests to assert the exact English strings (`"Running"`, `"Approval"`, `"Ready"`, `"Error"`, `"Subagents"`, `"Working: ..."`, `"Active"`, `"On Hold"`, `"Complete"`, `"Dropped"`, `"Auto-Approve: On"` / `"Auto-Approve: Off"`).

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-app view::tests::lifecycle_label`
Expected: FAIL — still returning Vietnamese strings.

- [ ] **Step 3: Implement helper updates in `crates/app/src/view.rs` and `crates/app/src/desktop_ux_view.rs`**

Update the helper return strings, add `handle_open_session_in_split` (`SplitDirection::Column` / `Row`), add `open_session_and_start_rename`, and promote the listed `AgentDeskView` fields/methods to `pub(crate)`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p agent-desk-app`
Expected: PASS (0 failures across all `agent-desk-app` tests).

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/view.rs crates/app/src/desktop_ux_view.rs
git commit -m "feat(app): switch inbox status/lifecycle helpers to English and expose split/rename hooks"
```

---

### Task 5: `inbox_view.rs` — Header, Filter Popover, Active Filter Pills & Needs Approval

**Files:**
- Create: `crates/app/src/inbox_view.rs`
- Modify: `crates/app/src/main.rs` (add `mod inbox_view;`)

**Interfaces:**
- Consumes: `inbox_state::{build_inbox_header_model, active_filter_pills, active_filter_count, collect_needs_approval_items, INTEGRATED_AGENT_FILTER_ORDER}`, `theme::{ThemeTokens, ContentSurfaces, label_color_tokens}`, `icons::{IconName, icon}`, `ui_kit::{icon_button, status_dot, popover_menu_bg, clamp_menu_position}`, `sidebar_view::lifecycle_meta_en`.
- Produces on `AgentDeskView` (in `inbox_view.rs`):
  - `pub(crate) fn render_inbox(&self, now_ms: i64, inbox_width: f32, p: &ThemeTokens, surfaces: &ContentSurfaces, cx: &mut Context<Self>) -> Div`
  - `pub(crate) fn render_inbox_filter_popover(&self, now_ms: i64, window: &Window, cx: &mut Context<Self>) -> Stateful<Div>`
  - `pub(crate) fn toggle_inbox_filter_popover(&mut self, anchor: Point<Pixels>, cx: &mut Context<Self>)`
  - `pub(crate) fn close_inbox_filter_popover(&mut self, cx: &mut Context<Self>)`
  - `pub(crate) fn handle_show_more_sessions(&mut self, cx: &mut Context<Self>)`
  - `pub(crate) fn handle_open_approval_item(&mut self, item: InboxApprovalItem, window: &mut Window, cx: &mut Context<Self>)`

- [ ] **Step 1: Add pure layout/helper unit tests in `crates/app/src/inbox_view.rs` (or `inbox_state.rs`)**

Add test `inbox_filter_popover_height_and_badge_text`: verify active filter badge formatting (`1..=99`, `"99+"` cap) and empty-state copy selection (`"No sessions yet"` vs `"No matching sessions found"`).

- [ ] **Step 2: Implement Inbox shell, header, active filter pills, project auto-approve bar, Needs approval section, and Filter Popover in `crates/app/src/inbox_view.rs`**

Follow Go's `SessionInboxPane.tsx` layout metrics on `ThemeTokens`:
- **Column container:** `bg(surfaces.col2_bg)`, `border_r_1().border_color(surfaces.col2_border)`, `text_color(p.text_primary)`. When `sidebar_collapsed`, include the `TITLEBAR_BAND_HEIGHT` drag band (`bg(p.bg_deep)`, `pl(px(TRAFFIC_LIGHT_RESERVED_WIDTH))`).
- **Header (`min_h(52px)`, `px(12)`, `border_b_1().border_color(surfaces.col2_border)`):**
  - Left: `icon_button("inbox-toggle-sidebar-btn", if collapsed { PanelLeft } else { PanelLeftClose }, px(30.0), px(16.0), collapsed, p)` + leading project icon/dot or status dot + truncated `title` (`14px`, `FontWeight::SEMIBOLD`, `p.text_primary`).
  - Right: `Sliders` filter button (with active count pill in `p.accent_primary` / `p.chip_active_count`, captures click position for popover anchor) + `Plus` button (`New session`).
- **Active filter pills bar (shown when `active_filter_count > 0`):** compact wrapped pills with `IconName::X` clear buttons for each `ActiveFilterPill` (colored via `label_color_tokens` for labels/projects and `lifecycle_meta_en` for lifecycles) + `Clear filters` ghost button.
- **Project Auto-Approve bar (shown when `selected_project.is_some()`):** single sleek row with `ShieldCheck` icon, `Project Auto-Approve` label, and clickable `On`/`Off` status pill using `status_positive_*` tokens.
- **`Needs approval` section (shown above `gpui::list` when `!approval_items.is_empty()`):** header with amber `status_dot`, `"Needs approval"`, count badge; compact clickable cards (`bg_card`, `accent_amber_border`) for each checkpoint/permission opening the linked session/subagent/workflow on click.
- **Filter Popover (`render_inbox_filter_popover`):** root overlay backdrop (`inset_0`, click closes) + clamped card (`w(px(300.0))`, `max_h(px(460.0))`, `overflow_y_scroll`, `track_scroll(&self.inbox_filter_scroll)`, `popover_menu_bg(p)`, `border_color(p.menu_border)`) containing:
  - Header (`"Filters"` + `"Clear"` when `active_filter_count > 0`)
  - `Status` segmented bar (`All`, `Running`, `Finished` with live counts from `filtered_sessions_without_status`)
  - `Project` selectable list (`All projects` + project entries with counts)
  - `Agent` selectable chips (`All agents` + `INTEGRATED_AGENT_FILTER_ORDER`)
  - `Session state` chips (`Active`, `On Hold`, `Complete`, `Dropped` with `lifecycle_meta_en`)
  - `Labels` chips (tinted via `label_color_tokens`)
- Stub `render_session_card` / `render_sub_session_row` momentarily or implement directly in Task 6 before wiring `view.rs` in Task 7.

- [ ] **Step 3: Run check/tests for Task 5**

Run: `cargo test -p agent-desk-app inbox_state`
Expected: PASS (module compiles cleanly; full integration comes in Tasks 6–7).

- [ ] **Step 4: Commit**

```bash
git add crates/app/src/main.rs crates/app/src/inbox_view.rs
git commit -m "feat(app): add inbox_view header, filter popover, active pills, and needs approval"
```

---

### Task 6: `inbox_view.rs` — `SessionCard`, `SubSessionItem`, `ShowMore` Row & Session Context Menu

**Files:**
- Modify: `crates/app/src/inbox_view.rs`

**Interfaces:**
- Consumes: `inbox_state::{SessionContextMenuState, SessionMenuSource, SessionMenuItem, SessionMenuAction, build_session_context_menu_items, session_menu_height_px, strip_markdown_summary}`, `theme::{ThemeTokens, label_color_tokens}`, `ui_kit::{status_dot, popover_menu_bg, clamp_menu_position, menu_item_row, menu_divider}`, `sidebar_view::{lifecycle_meta_en, project_color_name, project_icon_name}`, `icons::{IconName, icon}`.
- Produces on `AgentDeskView`:
  - `render_session_card(...)` and `render_sub_session_row(...)` (all `ThemeTokens`, zero hex)
  - `render_show_more_row(remaining: usize, p: &ThemeTokens, view_entity: Entity<Self>) -> Div`
  - `pub(crate) fn render_session_context_menu(&self, menu: &SessionContextMenuState, window: &Window, cx: &mut Context<Self>) -> Stateful<Div>`
  - `pub(crate) fn open_session_context_menu(&mut self, session_id: String, position: Point<Pixels>, source: SessionMenuSource, cx: &mut Context<Self>)`
  - `pub(crate) fn close_session_context_menu(&mut self, cx: &mut Context<Self>)`
  - `pub(crate) fn close_inbox_overlays(&mut self, cx: &mut Context<Self>)`
  - `pub(crate) fn handle_session_menu_action(&mut self, session_id: String, action: SessionMenuAction, window: &mut Window, cx: &mut Context<Self>)`

- [ ] **Step 1: Add pure card-styling helper tests in `crates/app/src/inbox_view.rs`**

Test `session_card_palette_respects_status_and_selection` across `Idle`, `Running`, `WaitingPermission`, `Error`, selected, and both `Dark`/`Light` palettes so border/background tokens stay distinct and never collapse to transparent/unreadable.

- [ ] **Step 2: Implement `render_session_card`, `render_sub_session_row`, `render_show_more_row`, and `render_session_context_menu` in `crates/app/src/inbox_view.rs`**

Exact structure matching Go's `SessionCard.tsx` / `SessionThreadRow.tsx` / `SessionContextMenu.tsx`:
- **Card container:** `rounded(px(9.0))`, `px(10.0)`, `py(9.0)`, `border_1()`, status-aware border/bg (`WaitingPermission` → `accent_amber_border`/`accent_amber_surface`; `Error` → `status_negative_border`/`status_negative_surface`; selected → `accent_primary` border + `bg_card`/`row_active_bg`; idle → `border_hairline`/`bg_card` with `bg_session_hover` on hover); `Dropped` applies `.opacity(0.65)`. Left click selects session (and clears unread); right-click (`MouseButton::Right`) stops propagation and opens `SessionContextMenu`.
- **Top row:** lifecycle icon (`lifecycle_meta_en`, `14px`), unread dot (`6px` `accent_primary` when `is_session_unread_completed`), truncated title (`13px`, `FontWeight::MEDIUM`, `text_primary`), trailing `⋯` icon button (`MoreHorizontal`, opens `SessionContextMenu` with `SessionMenuSource::Button`) + tabular relative time (`11px`, `text_muted`).
- **Middle rows (optional):**
  - If `Running` and non-empty `activity`: green `status_dot` + truncated `activity` (`11.5px`, `text_secondary`).
  - Else if non-empty `strip_markdown_summary(&sess.summary)` differing from title: 1-line truncated summary (`11.5px`, `text_muted`).
  - If `inbox_active_subagents_summary(&sess.subagents)` returns `Some((line, waiting))`: amber/green dot + truncated `line`.
- **Meta row:**
  - Left: compact agent label (`11px`, `bg_raised`, `text_secondary`), clickable `Pin` icon button (`accent_amber_ink`, unpins on click) when pinned, project pill (when `selected_project.is_none()` and non-empty project name — icon from `project_icon_name` + optional `label_color_tokens` from `project_color_name`), group chip (`IconName::Layers` + name on root), label chips (up to 3 on root / 2 on child using `label_color_tokens`).
  - Trailing: status badge (only when status != `Idle` — `Running`/`Approval`/`Subagents`/`Error`, or `"Just now"` positive badge when `Idle` + unread completed) + thread expand/collapse toggle (`ChevronRight`/`ChevronDown` + child count) on parents with children.
- **`SubSessionItem`:** indented (`pl(12)`) with `border_l_2()` (`accent_primary` tint if `branch_origin.is_some()` else `border_hairline`), leading `IconName::GitBranch` (`13px`) before title, compact meta (max 2 labels, no project/group chip).
- **`ShowMore` row:** centered full-width button (`rounded(8)`, `border_1().border_color(p.border_hairline)`, `bg(p.bg_card)`, hover `bg(p.bg_hover)`, `"Show more ({remaining} remaining)"`) calling `handle_show_more_sessions`.
- **`SessionContextMenu`:** root overlay backdrop (`inset_0`, left/right mouse-down closes) + clamped `w(px(224.0))` card using `popover_menu_bg(p)`, `menu_border`, `menu_item_row`, `menu_divider`; disabled delete item renders muted with trailing `IconName::Lock` and no click handler.

- [ ] **Step 3: Run `inbox_view` tests**

Run: `cargo test -p agent-desk-app inbox_view`
Expected: PASS.

- [ ] **Step 4: Commit**

```bash
git add crates/app/src/inbox_view.rs
git commit -m "feat(app): implement themed SessionCard, SubSessionItem, ShowMore, and SessionContextMenu"
```

---

### Task 7: Root Wiring, Escape Precedence, Light-Mode Col 3 Guard, Sidebar Unread Dot & Full Verification

**Files:**
- Modify: `crates/app/src/view.rs`
- Modify: `crates/app/src/sidebar_view.rs`
- Modify: `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md` (note UI Part 2 progress if tracked)

**Interfaces:**
- Consumes: `inbox_view::*`, `inbox_state::SessionContextMenuState`, `WorkspaceState::has_unread_recently_finished`.
- Produces: Complete wired 3-column desktop shell where Columns 1 & 2 follow Dark/Light + 8 themes seamlessly, Column 3 stays legible dark until Part 3, and overlays never overlap or ignore `Escape`.

- [ ] **Step 1: Add pure overlay/Escape ordering test in `crates/app/src/view.rs` (or `inbox_state.rs`)**

Write unit test `overlay_dismiss_priority_closes_context_menu_then_filter_then_sidebar` verifying a small pure helper `resolve_overlay_escape(has_session_menu, has_inbox_filter, has_sidebar_popover)` returns `SessionMenu` > `InboxFilter` > `SidebarPopover` > `None`.

- [ ] **Step 2: Wire `crates/app/src/view.rs` and `crates/app/src/sidebar_view.rs`**

1. In `crates/app/src/view.rs`:
   - Add `pub(crate) inbox_filter_open: bool`, `pub(crate) inbox_filter_anchor: Point<Pixels>`, `pub(crate) session_context_menu: Option<SessionContextMenuState>`, `pub(crate) inbox_filter_scroll: ScrollHandle` to `AgentDeskView` (init `false`, `Point::default()`, `None`, `ScrollHandle::new()`).
   - Remove the legacy `render_inbox` and `render_session_card` methods from `view.rs` (now provided by `inbox_view.rs`), and remove any helpers in `view.rs` that become dead code (`header_button`, `auto_approve_pill_base`, etc. — keep any still used by Column 3!).
   - In `on_root_key_down` (Escape branch, when `!focused_composing`), dismiss via `resolve_overlay_escape`: `session_context_menu` → `inbox_filter_open` → `sidebar_popover` → `resolve_root_escape_action(...)`.
   - Call `close_inbox_overlays(cx)` inside `toggle_sidebar`, `open_sidebar_project_menu`, and `open_modal` helpers; call `close_sidebar_popover(cx)` inside `toggle_inbox_filter_popover` and `open_session_context_menu` so overlays are mutually exclusive.
   - In `impl Render for AgentDeskView`:
     - Add `.text_color(rgb(0xf4f4f5))` directly onto `col3_wrapped` (guarding unmigrated Column 3 in Light mode).
     - Render `render_inbox_filter_popover` and `render_session_context_menu` above the 3 columns when `self.state.active_modal == ActiveModal::None` (below `render_active_modal` and `image_lightbox`).
2. In `crates/app/src/sidebar_view.rs`:
   - On `sidebar-nav-finished`, pass `self.state.has_unread_recently_finished(now_ms).then(|| ui_kit::status_dot(p.status_positive, px(6.0)).into_any_element())` as the trailing dot.
   - Call `self.close_inbox_overlays(cx)` when opening `sidebar_popover` or clicking sidebar navigation rows.

- [ ] **Step 3: Run all 4 `AGENTS.md` verification gates**

Run (with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if needed, `NotificationTimeoutSeconds: 120`):
1. `cargo fmt --all -- --check` → Expected: exit 0, 0 diff.
2. `cargo clippy --workspace --all-targets -- -D warnings` → Expected: exit 0, 0 warnings.
3. `cargo test --workspace` → Expected: exit 0, 100% tests pass.
4. `cargo build --bin agent-desk` → Expected: exit 0, 0 warnings.

- [ ] **Step 4: Commit**

```bash
git add crates/app/src/view.rs crates/app/src/sidebar_view.rs
git commit -m "feat(app): wire Part 2 Session Inbox, popovers, Escape priority, and Col 3 light-mode guard"
```
