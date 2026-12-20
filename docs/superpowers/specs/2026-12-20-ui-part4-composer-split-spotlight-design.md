# UI Part 4 — Composer, Split Panes & Spotlight

**Status:** In progress
**Branch:** `feat/ui-part4-composer-split-spotlight` (stacked on `feat/ui-part3-chat-markdown-diff` `95c06d1`)
**Scope:** `crates/app/` only (plus docs). Zero new crate dependencies. Zero changes to `crates/core`, `crates/server`, `web/`, `Cargo.toml`, `../agent-manager`, or `~/.agent-manager/hub.db`.

## 1. Goals

Bring the Composer input stack, Split Workspace panes, and Spotlight command palette onto `ThemeTokens` (8 color schemes × Dark/Light = 16 palettes), Lucide SVG icons, and English copy matching Go `agent-manager`:

1. **Themeable `ComposerView` (`crates/app/src/composer.rs`)**
   - Add `ComposerTheme` struct (`bg`, `bg_disabled`, `border`, `border_focused`, `text`, `text_disabled`, `placeholder`, `caret`, `selection_bg`) with `ComposerTheme::from_tokens(&ThemeTokens)` and Dark default.
   - Expose `ComposerView::set_theme(&mut self, theme: ComposerTheme)` and sync active theme onto `composer_input`, `rename_input`, `spotlight_input`, and `quote_edit_input` when rendering / changing theme.
2. **Icons (+2 Lucide SVGs → 66 total)**
   - Add `ArrowUp` (Send button) and `Maximize2` (Maximize split pane).
3. **Composer Bar & Overlays (`crates/app/src/view.rs`, `crates/app/src/desktop_ux_view.rs`)**
   - Switch `composer_disabled_hint`, `composer_placeholder_for_eligibility`, `composer_placeholder`, `agent_default_model_label` to English.
   - Theme `render_composer_bar`, `render_composer_queue_strip`, `render_composer_picker_popover` (agent/model/skill/attach), `render_composer_attach_chip`, `render_composer_attachment_strip`/`chip`, `render_at_mention_popup`, `render_external_running_notice`, and `render_quote_reply_bar`.
   - Remove `legacy_dark_guard` around Composer, Queue, Picker, AtMention, and ExternalRunningNotice in `chat_view.rs`.
4. **Split Panes & Controls (`crates/app/src/desktop_ux_view.rs`)**
   - Theme `render_split_header_controls` (`Columns2`, `Rows2`, `Maximize2`, `X` icons + English labels), `render_split_workspace_grid`, `render_split_node` (divider `border_hairline` / `focus_ring`), `render_secondary_session_pane`, `render_subagent_split_pane`, and `render_compact_pane_message` (using `markdown::render_markdown`).
   - Remove `is_split_active` from `col3_is_legacy_dark` in `view.rs`.
5. **Spotlight Command Palette (`crates/app/src/view.rs`)**
   - Theme `render_spotlight_modal` onto `ThemeTokens` with `IconName::Search` and English copy (`"No matching results."`).

## 2. Kept Deferred (Part 5)

- Workflows, PullRequests, Extensions secondary views (`col3_is_legacy_dark` still covers those three).
- Pending permissions card, Status banners, Header popovers (`EditorPicker`/`Group`/`Labels`/`Lifecycle`), Draft empty state, Shortcuts modal, Label/Group/Attach/Move/Delete modals.

## 3. Verification Criteria

- Unit tests cover: `ArrowUp` & `Maximize2` SVG assets, `ComposerTheme::from_tokens` across Dark/Light, English Composer placeholder/hint helpers, and existing workspace test suite.
- All 4 `AGENTS.md` gates pass with 0 errors and 0 warnings.
