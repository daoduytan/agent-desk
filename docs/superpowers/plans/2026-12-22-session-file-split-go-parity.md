# Session File Split Panel & Inline Review (Go Parity) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver full Go parity for session-scoped file discovery, Markdown/Code right-split viewing & editing, clickable file links (`#L10-L20`), Diff/Header/Attachment/ToolGroup entry points, and Inline Review Comments + Review Tray across `crates/core`, `crates/server`, `crates/app` (GPUI Desktop), and `web/` (Embedded PWA).

**Architecture:** Build a single security-hardened `agent_desk_core::session_files` engine in `crates/core` (multi-root workspace + `@artifact` containment, 3-source session file discovery, SHA-256 read/atomic-save with conflict detection, href `#L10-L20` parser, Markdown semantic block splitter, and review prompt formatter). Expose Go-compatible `/api/sessions/{id}/markdown` routes in `crates/server`, upgrade `crates/app`'s `MarkdownPanel` & entry points to consume `session_files` directly, and add matching TypeScript modules + React components in `web/` then rebuild `web/dist/`.

**Tech Stack:** Rust 2024 (`agent-desk-core`, `axum` 0.8, `gpui` 0.2.2, `sha2` 0.10, `url` 2), React 18 + TypeScript + Vite (zero new dependencies).

**Spec:** `docs/superpowers/specs/2026-12-22-session-file-split-go-parity-design.md`

## Global Constraints

- Zero new Rust crates in root `Cargo.toml` (only wire existing `sha2.workspace = true` into `crates/core/Cargo.toml`) and zero new npm packages in `web/package.json`.
- Enforce 2 MiB file size limit (`MAX_SESSION_FILE_BYTES = 2 * 1024 * 1024`), `2 MiB + 64 KiB` PUT body limit, max 200 discovered files, max brain depth 4.
- Block secrets (`.env`, `.env.*` except `.env.example`/`.env.sample`/`.env.template`, `.pem`, `.key`, `.p12`, `.pfx`, `.jks`, `.keystore`, `.kdbx`, `.npmrc`, `.netrc`, `.pypirc`, `id_rsa*`/`id_dsa*`/`id_ecdsa*`/`id_ed25519*`), `.git/`, `.system_generated`, sensitive home subdirs (`.ssh`, `.gnupg`, `.agent-manager`, `Library/Keychains`), symlink escapes (including broken symlinks), binary files, and writes to non-Markdown files.
- Keep `crates/core` free of `gpui`/`axum` and `crates/server` free of `gpui`.
- Pass all web (`npm run typecheck`, `node --test tests/*.test.ts`, `npm run build`) and Rust (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`) gates.

## Review Focus

1. **Symlink & broken-symlink traversal outside workspace/artifact roots** — must return `Forbidden` instead of leaking existence or writing outside root (pinned in Task 1).
2. **Stale-hash save conflict (`409 Conflict` / desktop conflict banner)** — saving after external disk edit without `force` must preserve disk contents and return current doc/hash; saving with `force: true` overwrites cleanly (pinned in Tasks 1, 2, 3, 5).
3. **Read-only enforcement for code files** — `PUT /api/sessions/{id}/markdown/file` and desktop save paths must reject `.rs`/`.ts`/`.go` targets with `UnsupportedExt` / `400`, while `GET` returns `kind: "code", readOnly: true` (pinned in Tasks 1 & 2).
4. **Malicious or malformed Markdown file hrefs** — `javascript:`, `data:`, `file://evil.com/a.md`, query strings, NUL/control chars, `.env`, `.git/config`, and reversed ranges `#L20-L10` must be rejected or safely normalized (`10..=20`) (pinned in Tasks 1 & 5).
5. **Switching sessions or toggling Diff/Files with pending drafts/comments** — switching sessions must not bleed another session's active file/comments/error state, and Diff <-> Files right-split handoff must remain mutually exclusive without panicking (pinned in Tasks 3, 4, 5).

---

### Task 1: Core Session Files Engine (`crates/core/src/session_files.rs`)

**Files:**
- Modify: `crates/core/Cargo.toml` (add `sha2.workspace = true`)
- Modify: `crates/core/src/lib.rs` (export `pub mod session_files;`)
- Create: `crates/core/src/session_files.rs`

**Interfaces:**
- Produces:
  - Types: `SessionFileScope` (`Workspace | Artifact`), `SessionFileKind` (`Markdown | Code`), `SessionFileEntry`, `SessionFileListResponse`, `SessionFileContentResponse`, `SaveSessionFileRequest`, `SaveSessionFileResponse`, `SessionFileError` (`InvalidPath`, `UnsupportedExt`, `Forbidden`, `NotFound`, `TooLarge`, `Binary`, `Conflict { current }`, `Io(String)`), `SessionFileContext<'a>`, `ParsedSessionFileHref`, `MarkdownReviewBlock`, `ReviewComment`.
  - Functions:
    - `is_markdown_path(path: &str) -> bool`
    - `is_secret_workspace_file(path: &str) -> bool`
    - `is_known_binary_ext(path: &str) -> bool`
    - `is_supported_session_file_path(path: &str) -> bool`
    - `classify_session_file(path: &str) -> (SessionFileKind, &'static str)`
    - `format_language_label(language: Option<&str>, path: Option<&str>) -> &'static str`
    - `parse_session_file_href(href: &str) -> Option<ParsedSessionFileHref>`
    - `split_markdown_blocks_with_lines(content: &str) -> Vec<MarkdownReviewBlock>`
    - `format_review_prompt(agent_path: &str, comments: &[ReviewComment], overall_note: Option<&str>) -> String`
    - `list_session_files(ctx: &SessionFileContext<'_>, kind_filter: Option<SessionFileKind>) -> Result<SessionFileListResponse, SessionFileError>`
    - `read_session_file(ctx: &SessionFileContext<'_>, raw_path: &str, if_none_match: Option<&str>) -> Result<Option<SessionFileContentResponse>, SessionFileError>`
    - `save_session_file(ctx: &SessionFileContext<'_>, req: &SaveSessionFileRequest) -> Result<SaveSessionFileResponse, SessionFileError>`

- [ ] **Step 1: Wire `sha2` and write unit tests (RED)** covering path classification, secret/binary/symlink/broken-symlink containment, `@artifact` & subagent roots, 3-source discovery + `kind` filter + 200 cap, `read_session_file` + `if_none_match`, `save_session_file` optimistic conflict & `force` & non-markdown rejection, `parse_session_file_href` (`#L10`, `#L20-L10`, `file://`, malicious schemes), `split_markdown_blocks_with_lines`, and `format_review_prompt`.
- [ ] **Step 2: Run `cargo test -p agent-desk-core session_files` to verify RED.**
- [ ] **Step 3: Implement `crates/core/src/session_files.rs` cleanly.**
- [ ] **Step 4: Run `cargo test -p agent-desk-core session_files` to verify GREEN.**
- [ ] **Step 5: Commit `feat(core): add session_files engine with containment, discovery, save conflict, and review helpers`.**

---

### Task 2: HTTP API Routes in `crates/server`

**Files:**
- Modify: `crates/server/src/routes.rs`

**Interfaces:**
- Consumes: `agent_desk_core::session_files::{list_session_files, read_session_file, save_session_file, SessionFileContext, SessionFileKind, SaveSessionFileRequest, SessionFileError}`.
- Produces:
  - `GET /api/sessions/{id}/markdown` (query `kind`: `"" | "all" | "markdown" | "code"`, invalid -> `400`)
  - `GET /api/sessions/{id}/markdown/file` (query `path`, optional `ifNoneMatch` -> `200` or `304`)
  - `PUT /api/sessions/{id}/markdown/file` (body cap `2 MiB + 64 KiB` -> `200`, `409` with `{ error, code: "conflict", current }`, `400`/`403`/`404`/`413`)

- [ ] **Step 1: Write integration tests (RED)** in `crates/server/src/routes.rs` covering list (`all`/`markdown`/`code`/invalid), read Markdown & Code + `ifNoneMatch` `304`, save happy path + `409 Conflict` + `force: true` + non-markdown `400` + secret `403` + oversized body `413`.
- [ ] **Step 2: Implement the 3 Axum handlers and error mapping in `crates/server/src/routes.rs`.**
- [ ] **Step 3: Run `cargo test -p agent-desk-server session_markdown` to verify GREEN.**
- [ ] **Step 4: Commit `feat(server): add session markdown and code file HTTP endpoints`.**

---

### Task 3: GPUI Desktop Session Files Split Panel & All Entry Points

**Files:**
- Modify: `crates/app/src/markdown_panel_state.rs`
- Modify: `crates/app/src/markdown_panel_view.rs`
- Modify: `crates/app/src/markdown.rs`
- Modify: `crates/app/src/chat_view.rs`
- Modify: `crates/app/src/diff_view.rs`
- Modify: `crates/app/src/desktop_ux_view.rs`
- Modify: `crates/app/src/view.rs`

**Interfaces:**
- Consumes: `agent_desk_core::session_files::*`.
- Produces:
  - Upgraded `MarkdownPanelState` supporting:
    - `SessionFileEntry` discovery list + `SessionFileFilter` (`All | Markdown | Code`)
    - Active `SessionFileContentResponse` (Markdown editable OR Code read-only), `active_line: Option<usize>`, `active_end_line: Option<usize>`
    - Conflict state (`conflict: Option<SessionFileContentResponse>`) with Reload / Overwrite (`force`) resolution
    - `open_session_file(session_id, path, line, end_line)` and `toggle_files_panel(session_id)`
  - Clickable local file link chips/buttons in `crates/app/src/markdown.rs` (`render_markdown_with_file_links` / `MarkdownLinkHandler`) firing `handle_open_session_file(session_id, path, line, end_line)`.
  - Clickable workspace attachment chips in `chat_view.rs`.
  - Diff Viewer `Open & review` button for all non-binary, non-deleted files in `diff_view.rs`.
  - Chat header `Files` button beside `Diff` (count badge + dirty/comments indicator).
  - `CodeReadView` renderer in `markdown_panel_view.rs` (1-based line numbers, language · Read-only badge, active line/range highlight, jump-to-line scroll, large-file windowed rendering).

- [ ] **Step 1: Add pure state tests (RED)** in `crates/app/src/markdown_panel_state.rs` & `crates/app/src/markdown.rs` for Markdown + Code open/filter/conflict/line-jump and local file link extraction.
- [ ] **Step 2: Upgrade `markdown_panel_state.rs`, `markdown.rs`, `markdown_panel_view.rs`, `chat_view.rs`, `diff_view.rs`, `desktop_ux_view.rs`, and `view.rs`.**
- [ ] **Step 3: Run `cargo test -p agent-desk-app` to verify GREEN.**
- [ ] **Step 4: Commit `feat(app): support code/markdown split viewer, Files button, and clickable file links`.**

---

### Task 4: GPUI Desktop Inline Review Comments & Review Tray

**Files:**
- Modify: `crates/app/src/markdown_panel_state.rs`
- Modify: `crates/app/src/markdown_panel_view.rs`
- Modify: `crates/app/src/view.rs`
- Modify: `crates/app/src/desktop_ux_view.rs`

**Interfaces:**
- Consumes: `agent_desk_core::session_files::{split_markdown_blocks_with_lines, format_review_prompt, MarkdownReviewBlock, ReviewComment}`.
- Produces:
  - Per-`(session_id, file_path)` review comments store, inline composer state (anchor block or code line range `start_line..=end_line`), edit/delete handlers, Review Tray (collapsible drawer, click-to-jump + highlight, overall note input, `Send review` dispatching formatted prompt to active session, and `Notify agent about edits` / `Copy edits`).

- [ ] **Step 1: Add pure unit tests (RED)** in `crates/app/src/markdown_panel_state.rs` for adding/editing/deleting comments on Markdown blocks and Code line ranges, session switching isolation, unanchored comment fallback, and prompt formatting/submission clearing.
- [ ] **Step 2: Implement inline comment controls (Markdown semantic block comment button + `CodeReadView` click / Shift+click line-range selection) and Review Tray UI + `ComposerView` inputs in `markdown_panel_view.rs` & `view.rs` (registering new inputs in `all_text_inputs`).**
- [ ] **Step 3: Run `cargo test -p agent-desk-app` to verify GREEN.**
- [ ] **Step 4: Commit `feat(app): add inline review comments and review tray to Desktop file split panel`.**

---

### Task 5: Web PWA File Split, `CodeReadView`, Entry Points, Review Tray & Rebuild `web/dist/`

**Files:**
- Create: `web/src/lib/markdownFiles.ts`
- Create: `web/src/lib/markdownReview.ts`
- Create: `web/src/components/MarkdownFileChips.tsx`
- Create: `web/src/components/CodeReadView.tsx`
- Create: `web/src/components/MarkdownPanel.tsx`
- Create: `web/tests/markdownFiles.test.ts`
- Create: `web/tests/markdownReview.test.ts`
- Modify: `web/src/types.ts`
- Modify: `web/src/api.ts`
- Modify: `web/src/lib/markdown.ts`
- Modify: `web/src/components/MarkdownContent.tsx`
- Modify: `web/src/components/DiffPanel.tsx`
- Modify: `web/src/components/SessionDetail.tsx`
- Modify: `web/src/components/SubagentDetail.tsx`
- Modify: `web/src/styles.css`
- Rebuild: `web/dist/`

**Interfaces:**
- Consumes: `GET /api/sessions/{id}/markdown`, `GET /api/sessions/{id}/markdown/file`, `PUT /api/sessions/{id}/markdown/file`.
- Produces: Complete Go-parity PWA file split experience (responsive split on desktop / full-pane on narrow `<760px`), clickable file links with `#L10-L20`, ToolGroup `MarkdownFileChips`, attachment chips, Diff `Open & review`, header `Files` button, `CodeReadView` with virtualization & line-range comments, Markdown Read/Edit/Save+Conflict, and Review Tray persisted in `sessionStorage`.

- [ ] **Step 1: Add unit tests (RED)** in `web/tests/markdownFiles.test.ts`, `web/tests/markdownReview.test.ts`, and `web/tests/markdown.test.ts` covering file path validation, href parsing (`#L10-L20`, `file://`, secret rejection), block splitting, and review prompt formatting.
- [ ] **Step 2: Implement `markdownFiles.ts`, `markdownReview.ts`, `markdown.ts` file-link support, API helpers, and React components (`MarkdownContent`, `MarkdownFileChips`, `CodeReadView`, `MarkdownPanel`, `DiffPanel`, `SessionDetail`, `SubagentDetail`) + CSS in `styles.css`.**
- [ ] **Step 3: Run `cd web && npm run typecheck && node --test tests/*.test.ts && npm run build` to verify GREEN and update `web/dist/`.**
- [ ] **Step 4: Commit `feat(web): add full session file split viewer, CodeReadView, and review tray`.**

---

### Task 6: Final Verification Gate

- [ ] **Step 1:** Run web checks: `cd web && npm run typecheck && node --test tests/*.test.ts && npm run build`.
- [ ] **Step 2:** Run Rust checks (with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if needed):
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --bin agent-desk`
- [ ] **Step 3:** Verify `git status` is clean inside `.worktrees/session-file-split` and main working tree (`feat/structured-streaming-ui`) was not modified.
