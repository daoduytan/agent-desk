# UI Part 4 Implementation Plan

Spec: `docs/superpowers/specs/2026-12-20-ui-part4-composer-split-spotlight-design.md`

## Tasks

1. **Icons** — Add `arrow-up.svg` and `maximize-2.svg` + `IconName::ArrowUp`, `IconName::Maximize2` in `crates/app/src/icons.rs` with TDD test.
2. **Themeable `ComposerView`** — Add `ComposerTheme` + `ComposerTheme::from_tokens(&ThemeTokens)` + `set_theme` in `crates/app/src/composer.rs` with unit test. Sync theme inside `view.rs` whenever rendering/switching themes.
3. **Composer Bar & Overlays** — Restyle `render_composer_bar`, `render_composer_queue_strip`, `render_composer_attach_chip`, `render_composer_attachment_strip`/`chip`, `render_at_mention_popup`, `render_external_running_notice`, `render_composer_picker_popover` (agent/model/skill/attach), and `render_quote_reply_bar` onto `ThemeTokens` + English copy. Update unit tests for English helpers.
4. **Split Panes & Controls** — Restyle `render_split_header_controls`, `render_split_workspace_grid`, `render_split_node`, `render_secondary_session_pane`, `render_subagent_split_pane`, `render_compact_pane_message` (with `markdown::render_markdown`) in `crates/app/src/desktop_ux_view.rs`.
5. **Spotlight Modal** — Restyle `render_spotlight_modal` in `crates/app/src/view.rs` onto `ThemeTokens` + English copy.
6. **Cleanup, Roadmap & Gates** — Remove `legacy_dark_guard` around migrated Composer surfaces in `chat_view.rs` and `is_split_active` from `col3_is_legacy_dark` in `view.rs`; update roadmap spec; pass `fmt`/`clippy`/`test`/`build` (0 errors, 0 warnings); commit cleanly.
