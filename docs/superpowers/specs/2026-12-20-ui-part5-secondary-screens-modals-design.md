# UI Part 5 — Secondary Screens, Modals, Popovers & Full Light/Dark Completion

**Status:** In progress
**Branch:** `feat/ui-part5-secondary-screens-modals` (stacked on `feat/ui-part4-composer-split-spotlight` `0948128`)
**Scope:** `crates/app/` only (plus docs). Zero new crate dependencies. Zero changes to `crates/core`, `crates/server`, `web/`, `Cargo.toml`, `../agent-manager`, or `~/.agent-manager/hub.db`.

## 1. Goals

Complete full 8-scheme × Dark/Light (`ThemeTokens`) reactivity across **every remaining screen, modal, popover, and form input** in `crates/app/`:

1. **Theme helper (`crates/app/src/theme.rs`)**
   - Add pure semantic token resolvers (`ThemeTokens` mapping helpers) with unit tests covering contrast/distinctness across Dark & Light modes for surfaces, borders, text, solid buttons, and tinted status badges.
2. **Global `ComposerView` theme sync (`crates/app/src/view.rs`)**
   - Add `AgentDeskView::sync_input_themes(&self, p: &ThemeTokens, cx: &mut Context<Self>)` that syncs `ComposerTheme::from_tokens(p)` onto **all** `ComposerView` inputs (main composer, modals, workflows, automations, remote access, project manager, gitforge, extensions), guarded by equality check (`if self.theme != theme`) so it stays O(1) with zero extra redraws.
3. **Remaining `view.rs` popovers, banners & modals**
   - Theme: `render_draft_empty_state`, `render_header_popover` (`EditorPicker`/`Group`/`Labels`/`Lifecycle`), `render_status_banners`, `render_pending_permissions`, `render_permission_card`, `render_question_wizard_card`, `render_composer_queue_strip`, `render_composer_picker_popover` (agent/model/skill/attach), `render_composer_attach_chip`, `render_composer_attachment_strip`/`chip`, `render_at_mention_popup`, `render_label_manager_modal`, `render_group_manager_modal`, `render_attach_parent_modal`, `render_move_project_modal`, `render_delete_session_confirm_modal`, `render_image_lightbox_modal`, `metadata_error_banner`, `ComposerToolbarTooltip`.
4. **Secondary Screens & Modals**
   - `desktop_ux_view.rs`: Shortcuts modal.
   - `voice_view.rs`: Voice status strip & header controls.
   - `automation_view.rs`: Automations panel & editor modal.
   - `project_manager_view.rs`: Projects & Create/Clone modals.
   - `gitforge_view.rs`: Pull Requests / Issues / Branches / Accounts views.
   - `extensions_view.rs`: Extensions / Skills / Subagents / MCP views.
   - `workflow_view.rs`: Workflows list, detail, run editor, template editor, checkpoint card, chat workflow strip, locked notice.
5. **Remove Remaining Legacy Dark Guards**
   - Remove `col3_is_legacy_dark` in `view.rs` and `legacy_dark_guard` / `LEGACY_DARK_TEXT` in `chat_view.rs` so 100% of the app follows the active theme seamlessly in both Dark and Light modes.
   - Update `crates/app/src/main.rs` Spotlight menu item label to English (`"Quick Search (Spotlight)"`).

## 2. Out of Scope

- Full Vietnamese → English translation of backend error strings inside `crates/core` / `crates/server` or every rare secondary validation message (visible chrome and primary controls are aligned where safely decoupled from core tests).
- Part 6: Mobile PWA (`web/`).

## 3. Verification Criteria

- Unit tests cover `theme.rs` semantic mapping helpers across all 16 palettes (Dark & Light) and `ComposerView::set_theme` no-op safety.
- All 4 `AGENTS.md` gates pass with 0 errors and 0 warnings (`fmt`, `clippy -D warnings`, `test --workspace`, `build --bin agent-desk`).
- Manual smoke test across Dark/Light + multiple color schemes on Workflows, PullRequests, Extensions, Projects, Automations, Shortcuts, Permissions, and Modals.
