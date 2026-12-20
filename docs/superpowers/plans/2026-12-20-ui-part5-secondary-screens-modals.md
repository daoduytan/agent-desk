# UI Part 5 Implementation Plan

Spec: `docs/superpowers/specs/2026-12-20-ui-part5-secondary-screens-modals-design.md`

## Tasks

1. **Theme Semantic Helpers (`crates/app/src/theme.rs`)** — Add pure, tested helper functions (`legacy_bg`, `legacy_border`, `legacy_text`, `legacy_alpha_bg`, `legacy_alpha_border`) mapping the legacy Zinc/Tailwind hex palette cleanly onto `ThemeTokens` for both Dark and Light modes, preserving white ink on solid accent/danger buttons via explicit `p.btn_primary_ink` / `p.status_negative_ink` where appropriate.
2. **Global Input Theme Sync (`crates/app/src/view.rs`, `crates/app/src/composer.rs`)** — Sync `ComposerTheme::from_tokens(p)` onto every `ComposerView` field in `AgentDeskView::render` (with equality guard in `set_theme`).
3. **Retokenize Secondary Views & Modals** — Replace legacy `rgb(0x...)` / `rgb_alpha(0x..., 0x..)` calls across `view.rs`, `desktop_ux_view.rs`, `voice_view.rs`, `automation_view.rs`, `project_manager_view.rs`, `gitforge_view.rs`, `extensions_view.rs`, and `workflow_view.rs` using `ThemeTokens` (ensuring solid primary/danger buttons keep crisp white ink in Light mode).
4. **Remove Legacy Dark Shell Guards** — Remove `col3_is_legacy_dark` in `view.rs`, `legacy_dark_guard` / `LEGACY_DARK_TEXT` in `chat_view.rs`, and redundant dark wrappers inside `render_composer_bar`. Update `main.rs` Spotlight menu item to English.
5. **Update Roadmap & Verify Gates** — Update `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`, pass `fmt` / `clippy -D warnings` / `test --workspace` / `build --bin agent-desk`, commit cleanly on `feat/ui-part5-secondary-screens-modals`.
