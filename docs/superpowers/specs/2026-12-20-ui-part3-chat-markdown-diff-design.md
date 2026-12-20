# UI Part 3 — Chat Header, Markdown Stream, Thinking/ToolGroup & Diff Viewer (Column 3)

**Status:** Approved (Way 1: pure Rust Markdown parser, 0 new crate dependencies)
**Branch:** `feat/ui-part3-chat-markdown-diff` (stacked on `feat/ui-part2-session-inbox` `259ef6b`)
**Scope:** `crates/app/` only (plus docs). Zero changes to `crates/core`, `crates/server`, `web/`, root `Cargo.toml`, `../agent-manager`, or `~/.agent-manager/hub.db`.

## 1. Goals

Bring Column 3's core reading surfaces (`Chat`, `Diff`, `Subagent`) up to the Go `agent-manager` aesthetic using `ThemeTokens` (all 8 schemes × Dark/Light = 16 palettes), Lucide SVG icons, English copy, and native Markdown rendering:

1. **Pure Rust Markdown parser + GPUI renderer (`crates/app/src/markdown.rs`)**
   - Block elements: `Heading { level: 1..=6, inline }`, `Paragraph(inline)`, `BulletList` (including `- [ ]` / `- [x]` task lists), `OrderedList { start, items }`, `Blockquote(Vec<MarkdownBlock>)`, `CodeBlock { lang, code }`, `Table { headers, rows }`, `HorizontalRule`.
   - Inline styles: `Bold` (`**...**` / `__...__`), `Italic` (`*...*` / `_..._`), `Strike` (`~~...~~`), `Code` (`` `...` ``), `Link { url }` (`[label](url)`).
   - Output spans use strictly ascending, non-overlapping UTF-8 char-boundary `Range<usize>` so `gpui::StyledText::with_highlights` never panics (including on Vietnamese diacritics, emoji, nested markers, and unclosed streaming fences/delimiters).
   - Fenced code blocks render a header bar with language label + Copy button (`cx.write_to_clipboard`), `Menlo` monospace font, subtle themed card background & hairline border.
2. **Smart Tool Step Summary & English Copy**
   - Port one-line tool formatting from `../agent-manager/web/src/components/chat/ToolGroup.tsx` (`run_command`, `file_change`, `web_search`, `path`, `status`, malformed JSON fallback).
   - Switch Column 3 visible copy (`role_display_name`, `chat_empty_state_text`, `session_auto_approve_badge`, `subagent_status_badge_meta`, `branch_origin_banner_text`, Chat Header, Diff Viewer, Thinking/Tool cards, StreamingTurn) to English matching Go `agent-manager`.
3. **Themed Diff Viewer (`crates/app/src/diff_view.rs`)**
   - Uses exclusively `ThemeTokens` (`diff_add_bg`, `diff_add_gutter_bg`, `diff_add_ink`, `diff_del_bg`, `diff_del_gutter_bg`, `diff_del_ink`, `diff_hunk_bg`, `diff_hunk_ink`, `diff_renamed_ink`, plus surface/border/text tokens).
   - Keeps `Menlo` font, dual line-number gutters, `M`/`A`/`D`/`R`/`?` badges, `This session` | `All changes` filter pills, `Open` file & line-jump click actions, retry/error states, truncation notices, and `Committed` chip.
4. **Themed Chat Header, Message Bubbles, StreamingTurn, Thinking & Tool Cards (`crates/app/src/chat_view.rs`)**
   - Clean English header on `ThemeTokens`: title + inline rename (`IconName::Pencil`), breadcrumb (`project · agent · model · workspace`), status pill, Auto-Approve pill, Thinking toggle, `Chat` | `Diff` segmented toggle (with file-count badge), Editor/Finder buttons, Split controls, and compact metadata/action bar (`Pin`, `Lifecycle`, `Labels`, `Group`, `Sub-session`, `Parent`, `Move project`, `Delete`).
   - User bubble: right-aligned using `msg_user_bg`, `msg_user_border`, `msg_user_ink`.
   - Assistant messages: open reading layout (no heavy boxed border around the whole bubble), themed role/model/agent metadata, Markdown content, Copy message button, `Quote`, `Branch`, `Speak` button, and image/file attachments.
   - `StreamingTurn`: renders live Markdown content, thinking card, activity pill, and user prompt bubble on `ThemeTokens`.
   - `Thinking` & `Tool` cards: sleek collapsible cards on `ThemeTokens` with Lucide icons, smart one-line tool summary, expandable `Menlo` JSON/args view, and `Quote`.
   - `Subagents` card & `Subagent` read-only footer on `ThemeTokens`.
5. **Light Mode Contrast Guard**
   - Remove the Light-mode `LEGACY_CONTENT_BG` override from `theme::content_surfaces` so `col3_bg = p.bg_session_detail` for `Chat`/`Diff`/`Subagent`.
   - Keep explicit dark background (`rgb(0x09090b)`) + light text (`rgb(0xf4f4f5)`) wrappers on unmigrated surfaces: `Workflows`, `PullRequests`, `Extensions`, `SplitWorkspace`, `render_composer_bar`, `render_pending_permissions`, `render_status_banners`, `render_header_popover`, `render_draft_empty_state`, `render_chat_workflow_strip`, `render_workflow_checkpoint_card`, `render_composer_queue_strip`, `render_composer_picker_popover`, `render_at_mention_popup`, `render_workflow_locked_notice`, `render_external_running_notice`.

## 2. Out of Scope (Deferred)

- Syntax highlighting inside code blocks (`syntect` / `tree-sitter`).
- Markdown link split-view panel (`MarkdownPanel.tsx`) & TOC bookmark rail.
- Part 4: Composer bar, Split Panes, Spotlight.
- Part 5: Secondary screens (Workflows, PullRequests, Extensions, Projects, Automations, Shortcuts).
- Part 6: Mobile PWA.

## 3. Verification Criteria

- Unit tests cover:
  - New Part 3 SVG icons present in `IconName::ALL` and loadable.
  - `markdown.rs` blocks (H1–H6, paragraph, bullet/ordered/task lists, blockquote, fenced code, GFM table, HR), inline styles, Vietnamese UTF-8/emoji char boundaries, strictly ascending non-overlapping highlight ranges, unclosed streaming fences/markers.
  - Smart tool step formatting (`run_command`, `file_change`, `web_search`, `path`, `status`, malformed JSON fallback).
  - English copy helpers (`role_display_name`, `chat_empty_state_text`, `session_auto_approve_badge`, `subagent_status_badge_meta`, `branch_origin_banner_text`).
  - `content_surfaces` returns `p.bg_session_detail` in both Dark and Light mode.
- All 4 `AGENTS.md` gates pass with 0 errors and 0 warnings.
