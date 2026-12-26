# Scripts Tab in Extensions Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a `Scripts` tab to the full-screen `Extensions` view to manage all scripts across projects using the existing `All / Global / Project` scope filter and search bar, while keeping the `ActiveModal::Scripts` quick-run popup intact for Spotlight and chat `/` picker flows.

**Architecture:** Confine all changes to `crates/app` (Approach A). Extend `ExtensionsTab` and `PendingExtensionDelete` in `extensions_state.rs`, add pure cross-project filtering and explicit `workspace_path_override` handling to `ScriptsState`/`ScriptFormState` in `scripts_state.rs`, reuse existing CRUD/run handlers and input entities in `scripts_view.rs` inside a new `render_ext_scripts` panel in `extensions_view.rs`, and wire `SpotlightActionKind::OpenExtensionsScripts` in `state.rs` and `view.rs`.

**Tech Stack:** Rust (Edition 2024), GPUI, existing `agent_desk_core::scripts` + `settings_store`.

**Spec:** `docs/superpowers/specs/2026-12-26-scripts-in-extensions-design.md`

## Global Constraints

- Changes are restricted to `crates/app`; do not modify `crates/core` or `crates/server`.
- Do not add `Scripts` to `ExtensionManager`, `ExtensionsSnapshot`, or `ExtensionsSummary`.
- Do not change the `script_definitions` storage schema in `state.db`.
- Keep pure state/filter logic separate from GPUI `Render` so unit tests run without GPU.
- Pass all repo checks before finishing: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`.

## Review Focus

1. **Creating a script under a `Project(ws)` filter when active chat is in another workspace** — must save with `workspace_path == ws`, not the active chat session's workspace.
2. **Editing a project-scoped script from another workspace** — toggling nothing and saving must preserve the script's original `workspace_path` instead of overwriting it with the active chat session's workspace.
3. **Trailing slashes on workspace paths** — `ExtensionsScopeFilter::Project("/repo/a/")` must match a stored script with `workspace_path == "/repo/a"`.
4. **Two-step inline delete state** — switching tabs or clicking delete on a different item must clear the previous `PendingExtensionDelete::Script(id)` so the wrong script is never deleted.
5. **Quick-run popup isolation** — `ActiveModal::Scripts` and `PromptMentionSelectionEffect::RunScript` must still show only `Global + active workspace` and preserve the `"gửi lỗi cho agent sửa"` handoff into `self.composer`.

---

### Task 1: Pure State, Filtering, and Workspace Preservation

**Files:**
- Modify: `crates/app/src/extensions_state.rs:15-50`
- Modify: `crates/app/src/scripts_state.rs:8-145`

**Interfaces:**
- Consumes: `agent_desk_core::scripts::ScriptDefinition`, `ExtensionsScopeFilter`
- Produces:
  - `ExtensionsTab::Scripts`
  - `PendingExtensionDelete::Script(String)`
  - `ScriptFormState.workspace_path_override: Option<String>`
  - `ScriptsState::begin_create_with_scope(&mut self, workspace_path: Option<String>)`
  - `ScriptsState::filtered_scripts<'a>(&'a self, scope_filter: &ExtensionsScopeFilter, search_query: &str) -> Vec<&'a ScriptDefinition>`

- [ ] **Step 1: Write failing unit tests in `crates/app/src/scripts_state.rs`**

Add tests inside `#[cfg(test)] mod tests`:
- `filtered_scripts_respects_scope_filter_and_search`: tests `ExtensionsScopeFilter::All`, `Global`, and `Project("/repo/a/".into())` (trailing slash) plus case-insensitive search matching `name`, `description`, `command`, and `workspace_path`.
- `form_preserves_target_workspace_on_create_and_edit`: verifies `begin_create_with_scope(Some("/repo/b".into()))` saves to `"/repo/b"` even when `validate_and_build("/repo/a")` is called, and `ScriptFormState::from_definition` on a script scoped to `"/repo/b"` also preserves `"/repo/b"` when validated with active workspace `"/repo/a"`.

- [ ] **Step 2: Run unit tests to verify they fail**

Run: `cargo test -p agent-desk-app scripts_state`
Expected: FAIL (missing `ExtensionsTab::Scripts` / `filtered_scripts` / `begin_create_with_scope`).

- [ ] **Step 3: Implement state changes in `extensions_state.rs` and `scripts_state.rs`**

- In `crates/app/src/extensions_state.rs`: add `Scripts` to `ExtensionsTab` and `Script(String)` to `PendingExtensionDelete`.
- In `crates/app/src/scripts_state.rs`:
  - Add `pub workspace_path_override: Option<String>` to `ScriptFormState` (default `None`).
  - Set `workspace_path_override: (!def.is_global()).then(|| def.workspace_path.clone())` in `ScriptFormState::from_definition`.
  - In `ScriptFormState::validate_and_build`, when `!self.is_global`, use `self.workspace_path_override.as_deref().filter(|p| !p.trim().is_empty()).unwrap_or(active_workspace_path)`.
  - Add `ScriptsState::begin_create_with_scope(&mut self, workspace_path: Option<String>)` setting `is_global = workspace_path.is_none()` and `workspace_path_override = workspace_path`.
  - Add `ScriptsState::filtered_scripts<'a>(&'a self, scope_filter: &ExtensionsScopeFilter, search_query: &str) -> Vec<&'a ScriptDefinition>` normalizing trailing slashes when comparing project paths (reusing `matches_workspace` semantics).

- [ ] **Step 4: Run unit tests to verify they pass**

Run: `cargo test -p agent-desk-app scripts_state`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/extensions_state.rs crates/app/src/scripts_state.rs
git commit -m "feat(app): add ExtensionsTab::Scripts state and cross-project filtering"
```

---

### Task 2: Reuse Script Form/Output and Render `Extensions → Scripts` Tab

**Files:**
- Modify: `crates/app/src/scripts_view.rs`
- Modify: `crates/app/src/extensions_view.rs:75-115, 681-1010` (plus new `fn render_ext_scripts`)

**Interfaces:**
- Consumes: `ExtensionsTab::Scripts`, `PendingExtensionDelete::Script`, `ScriptsState::filtered_scripts`, `ScriptsState::begin_create_with_scope`
- Produces:
  - `AgentDeskView::handle_scripts_begin_create_with_scope(&mut self, workspace_path: Option<String>, window: &mut Window, cx: &mut Context<Self>)`
  - `AgentDeskView::render_scripts_form_box(&self, cx: &mut Context<Self>) -> Div`
  - `AgentDeskView::render_scripts_output_box(&self, cx: &mut Context<Self>) -> Option<Div>`
  - `AgentDeskView::render_ext_scripts(&self, content: Div, cx: &mut Context<Self>) -> Div`

- [ ] **Step 1: Factor reusable form/output helpers and scoped create handler in `crates/app/src/scripts_view.rs`**

- Add `handle_scripts_begin_create_with_scope` and have `handle_scripts_begin_create` delegate to it with `None`.
- Extract `render_scripts_form_box` (displaying `"Phạm vi: Global"` vs `"Phạm vi: Project (<path or hiện tại>)"`) and `render_scripts_output_box` so both `render_scripts_modal` and `render_ext_scripts` share one implementation without duplicating form/output UI.
- Add a subtle `"Quản lý trong Extensions"` link button in `render_scripts_modal` header that closes the modal and calls `self.open_extensions_view(ExtensionsTab::Scripts, false, cx)`.
- Clear `self.state.extensions.pending_delete` if matching inside `handle_scripts_delete`.

- [ ] **Step 2: Wire `Scripts` tab in `crates/app/src/extensions_view.rs`**

- Call `self.reload_scripts_from_store()` inside `open_extensions_view` and when rescanning in `load_extensions_snapshot`.
- In `render_extensions_view`:
  - Compute `let scripts_count = self.state.scripts.scripts.len();` and add `(ExtensionsTab::Scripts, format!("Scripts ({scripts_count})"))` to the tab bar.
  - Add `ExtensionsTab::Scripts` arm to `actions` with a `"+ New Script"` button (`id("ext-create-script-btn")`) calling `handle_scripts_begin_create_with_scope` with `Some(ws)` when `scope_filter` is `ExtensionsScopeFilter::Project(ws)`, otherwise `None`.
  - Add `ExtensionsTab::Scripts => content = self.render_ext_scripts(content, cx)` to the content match.
- Implement `render_ext_scripts`:
  - Show inline `last_error` banner when present.
  - Render `render_scripts_form_box` when `self.state.scripts.form_open`.
  - Render `self.state.scripts.filtered_scripts(&ext.scope_filter, &ext.search_query)` cards showing name, `Global` or project path badge, command, timeout, `Chạy` button, `Sửa` button, and two-step inline `Xoá` confirmation (`PendingExtensionDelete::Script(id)`).
  - Render `render_scripts_output_box` when `last_result` is present.
  - Show a concise empty state when no scripts match the current filter/search.

- [ ] **Step 3: Check compilation**

Run: `cargo check --bin agent-desk`
Expected: PASS (or compiler warning/error pointing only to non-exhaustive match arms handled in Task 3).

- [ ] **Step 4: Commit**

```bash
git add crates/app/src/scripts_view.rs crates/app/src/extensions_view.rs
git commit -m "feat(app): render Scripts management tab inside Extensions"
```

---

### Task 3: Wire Spotlight Action & Run Full Verification Gate

**Files:**
- Modify: `crates/app/src/state.rs:587-615, 7725-7750, 13510-13530`
- Modify: `crates/app/src/view.rs:1695-1705, 5625-5640`

**Interfaces:**
- Consumes: `AgentDeskView::open_extensions_view(ExtensionsTab::Scripts, false, cx)`
- Produces: `SpotlightActionKind::OpenExtensionsScripts`

- [ ] **Step 1: Add `SpotlightActionKind::OpenExtensionsScripts`**

- In `crates/app/src/state.rs`: add `OpenExtensionsScripts` next to `OpenExtensionsMcp` in `SpotlightActionKind`, its label/description/keywords entry (`"Mở Extensions: Scripts (0-token)"`), and any exhaustive match arm around line 13517.
- In `crates/app/src/view.rs`: map `SpotlightActionKind::OpenExtensionsScripts` to `IconName::Terminal` (or matching existing icon used by `OpenScripts`) and handle it by calling `self.open_extensions_view(crate::extensions_state::ExtensionsTab::Scripts, false, cx)`.
- Leave `SpotlightActionKind::OpenScripts` and `PromptMentionSelectionEffect::RunScript` untouched so the quick-run popup keeps working identically.

- [ ] **Step 2: Run full verification gate**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
Expected: 0 errors, 0 warnings, all tests pass.

- [ ] **Step 3: Commit**

```bash
git add crates/app/src/state.rs crates/app/src/view.rs
git commit -m "feat(app): add Spotlight action to open Extensions Scripts tab"
```
