# UI Part 3 Implementation Plan

Spec: `docs/superpowers/specs/2026-12-20-ui-part3-chat-markdown-diff-design.md`

## Tasks

1. **SVG Icons** — Add `FileDiff`, `Eye`, `Square`, `Paperclip` (24×24 Lucide stroke SVGs) to `crates/app/assets/icons/` and `crates/app/src/icons.rs`. Add TDD test `part3_chat_diff_icons_present_and_loadable`.
2. **Markdown Parser & Renderer (`crates/app/src/markdown.rs`)** — Implement pure Rust block/inline Markdown AST parser + UTF-8 safe non-overlapping `HighlightStyle` span builder + GPUI renderer using `StyledText::with_highlights`, `Menlo` code blocks with language header and Copy button (`cx.write_to_clipboard`), GFM tables, task lists, blockquotes, links, HR. Comprehensive unit tests.
3. **Diff Viewer (`crates/app/src/diff_view.rs`)** — Move and restyle Diff Viewer onto `ThemeTokens` (`diff_add_*`, `diff_del_*`, `diff_hunk_*`, `diff_renamed_ink`), English copy, Lucide icons, dual gutter line numbers, `Open` and line-jump click handlers preserved.
4. **Chat View (`crates/app/src/chat_view.rs`)** — Implement smart `format_tool_step_label` + tests; move and restyle `render_chat`, `render_chat_header`, `render_subagents_card`, `render_subagent_row`, `render_subagent_readonly_footer`, `render_message_item`, `render_message_thinking`, `render_message_tool`, `render_streaming_turn`, `render_message_attachments` onto `ThemeTokens`, Lucide icons, English copy, Markdown rendering, Copy message button, Light-mode contrast wrappers around unmigrated sub-surfaces.
5. **Wire & Cleanup (`theme.rs`, `main.rs`, `view.rs`, roadmap doc)** — Update `theme::content_surfaces` so `col3_bg = p.bg_session_detail` in Light mode; declare `chat_view`, `diff_view`, `markdown` in `main.rs`; remove legacy Column 3 methods from `view.rs`; update English helpers and tests; guard unmigrated `Workflows`/`PullRequests`/`Extensions`/`SplitWorkspace` with dark bg + `rgb(0xf4f4f5)` text; update `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`.
6. **Verify & Commit** — Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`, commit cleanly on `feat/ui-part3-chat-markdown-diff`.
