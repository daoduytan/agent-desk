# UI Polish Wave 2 — 2-Column Tool Screens, Go Visual Parity & Column 3 English Alignment

**Branch:** `fix/ui-polish-go-parity` (stacked on Wave 1 working tree edits)
**Scope:** `crates/app/src/` only (plus this spec). Zero new dependencies. Zero edits to `../agent-manager`, `crates/core`, `crates/server`, `web/`, or the concurrent Settings-page work (`icons.rs`, `remote_access_state.rs`, `remote_access_view.rs`, `assets/icons/{mic,rotate-ccw,volume-2}.svg`).

## 1. Goals

1. **2-column full-width tool screens, root Extensions modal & persisted `sidebar_collapsed`:**
   - Persist `sidebar_collapsed` inside `ShellLayout` (`desktop_shell_layout_v1`, defaulting to `false` for legacy JSON).
   - Hide Column 2 (`Inbox`) and its resize handle on `Workflows`, `PullRequests`, and `Extensions`; show a `38px` `bg_deep` drag strip with Sidebar expand and Spotlight buttons when `sidebar_collapsed` is true.
   - Render `Extensions` modals at the root window overlay (covering Sidebar + Content) rather than inside Column 3.
2. **Sidebar visual parity (`sidebar_view.rs`, `ui_kit.rs`):**
   - Place status dots to the left of counts (`[dot] [count]`) using a local `sidebar_dot_and_count` helper.
   - Hide `0` counts on Lifecycle, Labels, Workflows, PRs, and omit count on Extensions (dot only).
   - Hover-reveal project row `⋯` buttons (staying visible while the project menu is open), exposing `ui_kit::sidebar_row_group_name`.
   - Compact Project `…` popover: single 8-dot Color row + inline Reset (click active dot to clear) and 2×8 Icon grid + inline Reset (selected icon tinted by active project color).
   - Show selected label name as collapsed `Labels` section meta.
3. **Session Inbox visual parity (`split_layout.rs`, `inbox_view.rs`):**
   - Add `SplitWorkspaceLayout::contains_session`.
   - Hover-reveal `⋯` menu buttons on cards/sub-rows and highlight the card while its context menu is open.
   - Render split-open indicator (`tinted(p.accent_primary, 0.08)` + `3px` left rail).
   - Render `activity` (`p.status_positive_ink`) and `summary` on sub-session rows as well as parent cards.
   - Apply strikethrough on `Dropped` session titles.
   - Compact `rounded(6px)` label chips capped at `max_w(96px)` with `+N` overflow badge.
   - Hide redundant group chip when already filtered by that group.
   - Style thread collapse pill as `"{N} sub"` (`rounded_full`) with an attention dot when collapsed children are waiting, running, or unread.
4. **Chat Header, Messages, Markdown & Composer polish (`chat_view.rs`, `markdown.rs`, `view.rs`):**
   - Add clickable sub-session parent breadcrumb above chat title, inline colored label chips next to header Labels trigger, and compact `✓`/`✕` icon buttons for inline rename.
   - Recessed `p.bg_deep` thinking cards; 1.8s `"Copied"` feedback state (`copied_feedback_key` + `copied_feedback_seq`) and subtle hover-reveal message action row.
   - Markdown code blocks on `p.bg_deep` with horizontal scroll; tables wrapped in horizontal scroll with column dividers; clickable safe `http://` / `https://` link chip row extracted via `extract_safe_http_links`.
   - Composer focus border (`p.focus_ring`), single-padded attachment strip with Lucide SVG icons, remove stale workflow-attach lock warning and allow attachments/mentions alongside attached workflows; responsive Image Lightbox sized to viewport.
5. **Column 3 English copy consistency:** Align remaining Vietnamese strings in `quote_reply.rs`, `view.rs` (draft empty state, header popovers, status banners, permission & question wizard cards, queue strip, workflow attach popover/chip, attachment upload error, lightbox close), `extensions_view.rs` (`render_ext_composer_pills`), and `voice_view.rs` (status strip & speak controls).

## 2. Non-Goals

Deferred to Waves 3–5: `ToolGroup` collapsing, `ScrollToBottomButton`, `ReplySuggestionBar`, `MarkdownPanel`, multi-select filters, time-bucketed Inbox ordering, Raycast 2-pane Spotlight, `Tasks`, `Errors`, `CodingAgentsPanel`, and `web/` PWA parity.

## 3. Verification Gates

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `cargo build --bin agent-desk`
