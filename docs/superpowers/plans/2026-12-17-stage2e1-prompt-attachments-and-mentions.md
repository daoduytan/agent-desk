# Stage 2E-1 — Prompt Attachments & `@` Mention Workspace Files Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build end-to-end Prompt Attachments (images & text/code files) and `@` mention workspace file discovery across `crates/core`, `crates/server`, `crates/app` (Desktop GPUI), and `web/` (Mobile PWA) for Chat Composer, Message Queue, New Session, Sub-session, Branching, and Chat Stream (thumbnails + Lightbox), while deferring Workflow step attachments to Stage 2E-2.

**Architecture:** `agent-desk-core` owns attachment storage/magic-byte validation (`state.db` + `~/.agent-desk/attachments/`), read-only `hub.db` fallback, workspace file discovery with symlink/secret containment, and Antigravity ACP multi-block encoding (`text` + `image` + `resource`). `agent-desk-server` adds pure-Rust RFC 7578 multipart parsing, 5 auth-gated REST endpoints, session launch/prompt attachment binding with rollback, `ServerStreamingTurn.attachments`, and a 6h orphan-draft sweeper respecting queued/draft protected IDs. `agent-desk-app` and `web/` expose matching upload/paste/drop/`@` mention/thumbnail/lightbox UX backed by pure unit-testable state.

**Tech Stack:** Rust 2024 workspace (`agent-desk-core`, `agent-desk-server`, `agent-desk-app`), `rusqlite`, `serde`/`serde_json`, `base64 = "0.22"` & `rand = "0.8"` (already locked in `Cargo.lock`), `axum`, `tokio`, `gpui 0.2.2`, React 19 + TypeScript + Vite (`web/`), Node built-in `node --test`.

**Spec:** [docs/superpowers/specs/2026-12-17-stage2e1-prompt-attachments-and-mentions-design.md](../specs/2026-12-17-stage2e1-prompt-attachments-and-mentions-design.md)

## Global Constraints

- **Zero new external downloads:** Do NOT add any crate outside `Cargo.lock` or any npm package outside `web/package-lock.json`. Only add `base64.workspace = true` and `rand.workspace = true` to `crates/core/Cargo.toml`; implement pure-Rust RFC 7578 multipart parsing in `crates/server/src/attachments.rs`.
- **Strict crate boundaries:** `crates/core` MUST NOT depend on `tokio`, `axum`, `reqwest`, or `gpui`; `crates/server` MUST NOT depend on `gpui`.
- **Legacy DB isolation:** `~/.agent-manager/hub.db` and `~/.agent-manager/attachments/` are **100% read-only**. All writes/deletes target `~/.agent-desk/state.db` and `~/.agent-desk/attachments/<id>/<safeName>` (`0o600` on Unix).
- **Exact limits & constants:** `MAX_PROMPT_ATTACHMENTS = 10`, `MAX_IMAGE_ATTACHMENT_BYTES = 10 * 1024 * 1024`, `MAX_TEXT_ATTACHMENT_BYTES = 2 * 1024 * 1024`, `MAX_ATTACHMENT_FILENAME_CHARS = 120`, `EMPTY_ATTACHMENT_PROMPT_FALLBACK = "Please inspect the attached file(s)."`, `ATTACHMENT_ORPHAN_MAX_AGE_MS = 24 * 60 * 60 * 1000`, `MAX_WORKSPACE_DISCOVERED_FILES = 20_000`, `DEFAULT_WORKSPACE_FILES_LIMIT = 50`, `MAX_WORKSPACE_FILES_LIMIT = 500`, `WORKSPACE_FILES_CACHE_TTL = 10s`.
- **Security invariants:** 4 raster image types verified by magic bytes (`image/png`, `image/jpeg`, `image/webp`, `image/gif`); `.svg` ALWAYS treated as UTF-8 text (`is_image = false`, `mime_type = "text/plain; charset=utf-8"`) and served with `Content-Disposition: attachment` + `X-Content-Type-Options: nosniff`; symlink containment, secret-file blocklist, and protected-root blocklist enforced.
- **Safety & UI rules:** No `.unwrap()`/`.expect()` in production code; saturating/checked arithmetic; no `window.confirm()`/`window.alert()` in `web/`; preserve Vietnamese IME Telex/VNI in `ComposerView`.
- **2E-1 scoping invariants:** Mutual exclusion between Composer attachments and `WorkflowAttachBar` (`＋ Chain steps`); queued uploads remain `Draft` (shielded via `protected_attachment_ids`) until dispatched to ACP.
- **macOS build/test note:** Prefix `cargo` with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if `xcode-select` points to CommandLineTools; set `NotificationTimeoutSeconds` (60–120s) and use `BypassSandbox: true` if sandbox blocks localhost TCP or `/var/db/xcode_select_link`.

## Review Focus

1. **Spoofed / dangerous file types & UTF-8 filename sanitization:** Fake `.png` with non-PNG bytes, `.svg` upload/workspace file forced to `text/plain` + `attachment`, NUL bytes, binary magic headers (`%PDF-`, `PK\x03\x04`, SQLite, Mach-O/ELF), and `../` + `>`120-char Vietnamese filenames. *(Pinned in Task 1 & Task 4)*
2. **Branch snapshot & duplicate-prompt rehydration + queued draft protection:** `rehydrate_message_attachments` skipping `is_branch_context == true` rows, respecting `baseline_user_count` on duplicate user prompts, and `cleanup_orphan_draft_attachments` skipping `protected_ids`. *(Pinned in Task 1 & Task 5)*
3. **Symlink escape, secret files & broad root rejection:** Symlink pointing outside workspace or to `.env.local` / `id_rsa` rejected on both listing and resolution; `.env.example`/`.sample`/`.template` allowed; `$HOME` / `/etc` / `~/.ssh` / `~/.agent-desk` rejected as workspace roots. *(Pinned in Task 2 & Task 4)*
4. **Handoff stripping on workspace refs & fail-fast ACP pre-build:** Branch handoff block containing `src/main.rs` must not suppress `Attached workspace file(s):` when visible prompt omits it; missing/unreadable attachment fails `start_session_with_options`/`send_prompt_with_options` synchronously before creating a session or claiming `active_turns`. *(Pinned in Task 3)*
5. **RFC 5987 Vietnamese multipart filenames, 413 limit, `hub.db` fallback, and Workflow/Queue conflict guards:** Safari/iOS `filename*=UTF-8''...` decoding, `413 attachment_too_large`, read-only `hub.db` content fallback, Composer attachment vs `WorkflowAttachBar` mutual exclusion, and `merge_queued_attachments` refusing Edit when merged count exceeds 10. *(Pinned in Task 4, Task 5, Task 6 & Task 7)*

---

## File Map

| Crate / Dir | Create | Modify |
| :--- | :--- | :--- |
| `crates/core` | `src/attachments.rs`, `src/workspace_files.rs` | `Cargo.toml`, `src/lib.rs`, `src/settings_store.rs`, `src/hub_reader.rs`, `src/workspace.rs`, `src/metadata.rs`, `src/acp/{wire.rs, manager.rs, mod.rs}` |
| `crates/server` | `src/attachments.rs` | `src/lib.rs`, `src/live.rs`, `src/routes.rs`, `src/runtime.rs`, `src/workflow_bridge.rs`, `tests/http_ws_api.rs` |
| `crates/app` | `src/attachment_state.rs` | `src/main.rs`, `src/composer.rs`, `src/state.rs`, `src/view.rs` |
| `web/` | `src/lib/attachments.ts`, `src/lib/promptMentions.ts`, `tests/attachments.test.ts`, `src/components/{AttachmentStrip.tsx, FileMentionPicker.tsx, ImageLightboxModal.tsx}` | `src/types.ts`, `src/api.ts`, `src/lib/workflows.ts`, `src/App.tsx`, `src/components/{SessionDetail.tsx, NewSessionSheet.tsx}`, `src/styles.css`, rebuilt `dist/` |
| `docs/` & root | — | `README.md`, `docs/superpowers/specs/{2026-12-04-workspace-init-and-roadmap-design.md, 2026-12-16-stage4c1-workflows-core-and-ui-design.md, 2026-12-17-stage4d1-scheduled-automations-core-and-ui-design.md, 2026-12-17-stage4d2-scheduled-automations-advanced-design.md}` |

---

### Task 1: `crates/core` Attachment Storage, Magic-Byte Validation, Rehydration & Delete Cleanup

**Files:**
- Modify: `crates/core/Cargo.toml` (add `base64.workspace = true`, `rand.workspace = true`)
- Modify: `crates/core/src/settings_store.rs` (store `db_path: PathBuf`; add `db_path(&self) -> &Path`, `attachments_dir(&self) -> PathBuf`)
- Create: `crates/core/src/attachments.rs`
- Modify: `crates/core/src/hub_reader.rs` (add read-only `load_hub_attachment_record`, `load_hub_message_attachment_bindings`)
- Modify: `crates/core/src/workspace.rs` (rehydrate `session_msg_attachments` in `load_session_messages_with_store`)
- Modify: `crates/core/src/metadata.rs` (delete `session_msg_attachments`, unbound-workflow `attachment` records, and managed upload dirs in `delete_session`)
- Modify: `crates/core/src/lib.rs` (export `pub mod attachments;`)

**Interfaces:**
- Consumes: `crate::models::{ChatMessage, CoreError, PromptAttachment, deserialize_null_default, deserialize_timestamp_ms}`, `crate::antigravity::strip_handoff_context`, `crate::settings_store::{SettingsStore, SettingsTx}`, `rand::RngCore`.
- Produces (in `attachments.rs`):
  - Constants: `ATTACHMENT_KIND_UPLOAD`, `ATTACHMENT_KIND_WORKSPACE`, `MAX_PROMPT_ATTACHMENTS = 10`, `MAX_IMAGE_ATTACHMENT_BYTES = 10 * 1024 * 1024`, `MAX_TEXT_ATTACHMENT_BYTES = 2 * 1024 * 1024`, `MAX_ATTACHMENT_FILENAME_CHARS = 120`, `EMPTY_ATTACHMENT_PROMPT_FALLBACK = "Please inspect the attached file(s)."`, `ATTACHMENT_ORPHAN_MAX_AGE_MS = 86_400_000`, `BUCKET_ATTACHMENT`, `BUCKET_SESSION_MSG_ATTACHMENTS`.
  - `AttachmentError` (`NotFound`, `Invalid`, `TooLarge`, `Forbidden`, `Conflict`, `Storage`, `pub fn code(&self) -> Option<&'static str>`), `AttachmentStatus` (`Draft`, `Bound`), `AttachmentRecord`, `ResolvedPromptAttachment`, `MessageAttachmentBinding`.
  - Functions:
    - `pub fn normalize_mime_base(mime_type: &str) -> String`
    - `pub fn is_supported_raster_image_mime(mime_type: &str) -> bool`
    - `pub fn detect_raster_image_mime(data: &[u8]) -> Option<&'static str>`
    - `pub fn sanitize_attachment_filename(original_name: &str) -> String`
    - `pub fn classify_uploaded_attachment(safe_name: &str, data: &[u8]) -> Result<(String, bool), AttachmentError>`
    - `pub fn save_uploaded_attachment(store: &SettingsStore, original_name: &str, data: &[u8], now_ms: i64) -> Result<AttachmentRecord, AttachmentError>`
    - `pub fn get_attachment_record(store: &SettingsStore, id: &str) -> Result<Option<AttachmentRecord>, AttachmentError>`
    - `pub fn get_attachment_record_with_hub_fallback(store_opt: Option<&SettingsStore>, hub_db: &Path, id: &str) -> Result<Option<(AttachmentRecord, PathBuf)>, AttachmentError>`
    - `pub fn read_verified_upload_attachment(attachments_dir: &Path, rec: &AttachmentRecord) -> Result<Vec<u8>, AttachmentError>`
    - `pub fn bind_attachments_to_session(store: &SettingsStore, session_id: &str, ids: &[String]) -> Result<(), AttachmentError>`
    - `pub fn delete_draft_attachment(store: &SettingsStore, id: &str) -> Result<(), AttachmentError>`
    - `pub fn cleanup_orphan_draft_attachments(store: &SettingsStore, max_age_ms: i64, now_ms: i64, protected_ids: &HashSet<String>) -> Result<usize, AttachmentError>`
    - `pub fn record_message_attachment_binding(store: &SettingsStore, binding: MessageAttachmentBinding) -> Result<String, AttachmentError>`
    - `pub fn remove_message_attachment_binding(store: &SettingsStore, session_id: &str, binding_id: &str) -> Result<(), AttachmentError>`
    - `pub fn load_message_attachment_bindings(store_opt: Option<&SettingsStore>, hub_db: &Path, session_id: &str) -> Result<Vec<MessageAttachmentBinding>, CoreError>`
    - `pub fn rehydrate_message_attachments(messages: &mut [ChatMessage], bindings: &[MessageAttachmentBinding])`

- [ ] **Step 1: Add `base64`/`rand` to `crates/core/Cargo.toml` and `db_path`/`attachments_dir` to `SettingsStore`**

Add `base64.workspace = true` and `rand.workspace = true` to `crates/core/Cargo.toml`. Store `db_path: PathBuf` inside `SettingsStore::open(db_path)`, exposing `pub fn db_path(&self) -> &Path` and `pub fn attachments_dir(&self) -> PathBuf` (`<parent>/attachments`, fallback `"attachments"`). Add a test in `settings_store.rs` verifying `attachments_dir()` resolves beside `state.db`.

- [ ] **Step 2: Write failing unit tests in `crates/core/src/attachments.rs`**

Create `crates/core/src/attachments.rs` (wired into `crates/core/src/lib.rs`) with unit tests covering:
- `classifies_magic_bytes_rejects_spoofed_binary_and_treats_svg_as_text` *(Review Focus #1)*: PNG/JPEG/GIF/WebP magic bytes succeed; `.png` with non-PNG payload fails (`Invalid`); `.svg` valid UTF-8 returns `("text/plain; charset=utf-8", false)`; `%PDF-`, `PK\x03\x04`, SQLite magic, NUL bytes, invalid UTF-8, `.ds_store`, and >2 MiB text / >10 MiB image return `Invalid`/`TooLarge`.
- `sanitizes_filenames_with_traversal_backslashes_and_long_vietnamese_unicode` *(Review Focus #1)*: `..\..\secret\ảnh báo cáo cực kỳ dài...txt` strips traversal/control chars and truncates stem to `<= 120` Unicode scalar values while preserving `.txt`.
- `save_bind_delete_conflict_and_orphan_sweep_respects_protected_ids` *(Review Focus #2)*: `save_uploaded_attachment` writes `0o600` file under `<attachments_dir>/<id>/<safeName>` as `Draft`; `cleanup_orphan_draft_attachments` skips entries in `protected_ids` and deletes expired unprotected drafts from DB + disk; `bind_attachments_to_session` rejects deleted sessions (`NotFound`) and cross-session steals (`Conflict("attachment_bound")`); `delete_draft_attachment` rejects `Bound` (`Conflict`).
- `rehydrate_skips_branch_context_and_respects_baseline_user_count` *(Review Focus #2)*: `is_branch_context: true` user message at step `-1` with matching prompt is untouched, `baseline_user_count: 1` skips the 1st duplicate user prompt and attaches chips + restores `clean_content` on the 2nd prompt.
- `read_verified_upload_rejects_symlink_escape_and_hub_fallback_is_readonly`: symlink pointing outside `attachments_dir` returns `Forbidden`; `get_attachment_record_with_hub_fallback` reads RFC3339 `AttachmentRecord` from a read-only `hub.db` without modifying `hub.db` or `~/.agent-manager/attachments/`.
- `delete_session_removes_bindings_and_session_uploads_only_in_state_db` *(in `metadata.rs` / `workspace.rs` tests)*: `delete_session` removes `session_msg_attachments` and `workflow_run_id.is_empty()` uploads from `state.db` + disk, preserves `workflow_run_id != ""` records, leaves `hub.db` untouched, and `load_session_messages_with_store` applies `rehydrate_message_attachments`.

- [ ] **Step 3: Run tests to verify RED**

Run: `cargo test -p agent-desk-core attachments`
Expected: FAIL (unimplemented module/functions).

- [ ] **Step 4: Implement `attachments.rs`, `hub_reader.rs`, `workspace.rs`, and `metadata.rs`**

Implement all functions per Spec §4.2: binary magic byte & extension blocklist, `OsRng` `att-<24hex>` generation, Unix `OpenOptionsExt::mode(0o600)` file writes with cleanup on SQLite write error, canonical containment checks, `MessageAttachmentBinding` normalization (`normalize_message_content` trimming/normalizing whitespace and stripping handoff blocks), read-only `hub.db` helpers in `hub_reader.rs`, rehydration call at the end of `load_session_messages_with_store`, and transactional deletion + post-commit folder removal in `metadata::delete_session`.

- [ ] **Step 5: Run tests to verify GREEN**

Run: `cargo test -p agent-desk-core`
Expected: PASS across all `agent-desk-core` tests.

- [ ] **Step 6: Commit**

```bash
git add crates/core/Cargo.toml crates/core/src/lib.rs crates/core/src/settings_store.rs crates/core/src/attachments.rs crates/core/src/hub_reader.rs crates/core/src/workspace.rs crates/core/src/metadata.rs
git commit -m "feat(core): add prompt attachment storage, validation, rehydration, and cleanup"
```

---

### Task 2: `crates/core` Workspace File Discovery, Security Guard & Prompt Attachment Resolution

**Files:**
- Create: `crates/core/src/workspace_files.rs`
- Modify: `crates/core/src/lib.rs` (export `pub mod workspace_files;`)

**Interfaces:**
- Consumes: `crate::attachments::{AttachmentError, AttachmentStatus, MAX_IMAGE_ATTACHMENT_BYTES, MAX_PROMPT_ATTACHMENTS, MAX_TEXT_ATTACHMENT_BYTES, ResolvedPromptAttachment, detect_raster_image_mime, get_attachment_record, normalize_mime_base, read_verified_upload_attachment}`, `crate::models::PromptAttachment`, `crate::settings_store::SettingsStore`.
- Produces (in `workspace_files.rs`):
  - Constants: `MAX_WORKSPACE_DISCOVERED_FILES = 20_000`, `DEFAULT_WORKSPACE_FILES_LIMIT = 50`, `MAX_WORKSPACE_FILES_LIMIT = 500`, `WORKSPACE_FILES_CACHE_TTL = Duration::from_secs(10)`.
  - Structs: `WorkspaceFileEntry { rel_path, name, mime_type, size_bytes, is_image }`, `WorkspaceFilesResponse { files, truncated }`, `WorkspaceFileCache` (`new()`, `Default`).
  - Functions:
    - `pub fn validate_attachment_workspace_root(workspace_path: &str, allowed_roots: Option<&[PathBuf]>, home_dir: Option<&Path>) -> Result<PathBuf, AttachmentError>`
    - `pub fn is_secret_workspace_file(rel_path: &str) -> bool`
    - `pub fn is_excluded_workspace_binary_file(rel_path: &str) -> bool`
    - `pub fn resolve_workspace_regular_file(resolved_root: &Path, raw_rel: &str, home_dir: Option<&Path>) -> Result<(String, String, PathBuf, fs::Metadata), AttachmentError>`
    - `pub fn list_workspace_files(cache: &WorkspaceFileCache, workspace_path: &str, query: &str, limit: usize, allowed_roots: Option<&[PathBuf]>, home_dir: Option<&Path>) -> Result<WorkspaceFilesResponse, AttachmentError>`
    - `pub fn read_workspace_image_file(workspace_path: &str, rel_path: &str, allowed_roots: Option<&[PathBuf]>, home_dir: Option<&Path>) -> Result<(Vec<u8>, String, String), AttachmentError>`
    - `pub fn resolve_prompt_attachments(store_opt: Option<&SettingsStore>, hub_db: Option<&Path>, workspace_path: Option<&str>, attachments: &[PromptAttachment], allowed_roots: Option<&[PathBuf]>, home_dir: Option<&Path>, target_session_id: Option<&str>) -> Result<Vec<ResolvedPromptAttachment>, AttachmentError>`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/workspace_files.rs`**

Create `crates/core/src/workspace_files.rs` and export it in `crates/core/src/lib.rs`, with tests covering:
- `rejects_protected_system_and_home_roots_and_allows_project_subdir` *(Review Focus #3)*: `/`, `/etc`, `$HOME`, `$HOME/.ssh`, `$HOME/.agent-desk`, and paths outside `allowed_roots` return `Forbidden`.
- `blocks_secrets_symlinks_and_binary_files_while_allowing_env_examples` *(Review Focus #3)*: `.git/config`, `.env`, `.env.local`, `certs/dev.key`, `id_rsa`, symlink escaping repo root, and symlink inside repo targeting `.env.local` all return `Forbidden`; `.env.example`, `.env.sample`, `.env.template`, and valid workspace files succeed.
- `lists_git_and_walkdir_files_with_fuzzy_ranking_and_ttl_cache`: verifies `git ls-files` respects `.gitignore`, non-git directory falls back to `walkdir` skipping `node_modules`/`target`/`.git`, exact stem/prefix outranks substring/fuzzy subsequence, and repeated calls hit `WorkspaceFileCache` within `10s`.
- `read_workspace_image_file_rejects_svg_and_spoofed_bytes`: `.svg` returns `Invalid`, valid PNG returns bytes + `"image/png"`, fake PNG bytes return `Invalid`.
- `resolve_prompt_attachments_normalizes_server_metadata_and_checks_ownership`: enforces max `10`, overwrites spoofed client `name`/`mimeType`/`sizeBytes`/`isImage` from trusted DB/disk metadata, rejects `upload` bound to a different `target_session_id` with `Conflict`, and accepts valid `workspace` UTF-8 + raster files.

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p agent-desk-core workspace_files`
Expected: FAIL.

- [ ] **Step 3: Implement `crates/core/src/workspace_files.rs`**

Implement root/secret/binary validation, symlink-safe resolution, bounded reads, `git ls-files` + `walkdir` discovery with 10s TTL `WorkspaceFileCache`, scoring (`0` exact rel → `100` exact name → `1000` name prefix with `-50` stem bonus → `10000` name substr → `100000` rel substr → `500000` fuzzy name → `1000000` fuzzy rel), stat-on-top-`limit`, `read_workspace_image_file`, and `resolve_prompt_attachments`.

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p agent-desk-core workspace_files`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/lib.rs crates/core/src/workspace_files.rs
git commit -m "feat(core): add workspace file discovery, containment guards, and attachment resolution"
```

---

### Task 3: `crates/core` Antigravity ACP Multi-Block Prompt & Event Attachments

**Files:**
- Modify: `crates/core/src/acp/wire.rs`
- Modify: `crates/core/src/acp/manager.rs`
- Modify: `crates/core/src/acp/mod.rs` (re-export `build_acp_prompt_blocks`, `build_acp_prompt_text`, `build_session_prompt_params_with_blocks`)
- Modify callers of `AcpEvent::{SessionCreated, TurnStarted}` / `StartSessionOptions` / `SendPromptOptions` so the workspace compiles cleanly: `crates/server/src/{live.rs, routes.rs, workflow_bridge.rs}`, `crates/app/src/{state.rs, view.rs}`

**Interfaces:**
- Consumes: `crate::attachments::{ATTACHMENT_KIND_UPLOAD, ATTACHMENT_KIND_WORKSPACE, EMPTY_ATTACHMENT_PROMPT_FALLBACK, MAX_IMAGE_ATTACHMENT_BYTES, MAX_TEXT_ATTACHMENT_BYTES, ResolvedPromptAttachment, detect_raster_image_mime}`, `crate::antigravity::strip_handoff_context`, `crate::models::PromptAttachment`, `base64::Engine`.
- Produces:
  - `wire.rs`:
    - `pub fn build_acp_prompt_text(prompt: &str, attachments: &[ResolvedPromptAttachment]) -> String`
    - `pub fn build_acp_prompt_blocks(prompt: &str, attachments: &[ResolvedPromptAttachment]) -> Result<Vec<Value>, CoreError>`
    - `pub fn build_session_prompt_params_with_blocks(session_id: &str, blocks: Vec<Value>) -> Value`
  - `manager.rs`:
    - `StartSessionOptions.attachments: Vec<ResolvedPromptAttachment>`
    - `SendPromptOptions.attachments: Vec<ResolvedPromptAttachment>`
    - `AcpEvent::SessionCreated { ..., #[serde(default, skip_serializing_if = "Vec::is_empty")] attachments: Vec<PromptAttachment> }`
    - `AcpEvent::TurnStarted { ..., #[serde(default, skip_serializing_if = "Vec::is_empty")] attachments: Vec<PromptAttachment> }`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/acp/wire.rs` and `crates/core/src/acp/manager.rs`**

Add tests covering:
- `build_acp_prompt_text_strips_handoff_before_deduping_workspace_refs` *(Review Focus #4)*: branch handoff block mentioning `src/main.rs` does NOT suppress `\n\nAttached workspace file(s):\n- src/main.rs` when the visible prompt doesn't mention it; empty prompt with attachments falls back to `EMPTY_ATTACHMENT_PROMPT_FALLBACK`.
- `build_acp_prompt_blocks_encodes_image_upload_resource_and_workspace_text_without_duplication`: encodes raster image as `{ type: "image", data: <base64>, mimeType }`, upload text as `{ type: "resource", resource: { uri: "file://...", mimeType, text } }`, and workspace text only via text-block reference (no duplicate `resource`).
- `acp_manager_supports_empty_prompt_with_image_and_fails_fast_on_missing_attachment` *(Review Focus #4)*: missing file on disk causes `start_session_with_options` and `send_prompt_with_options` to return `Err` synchronously without spawning/creating a session or claiming `active_turns`; valid image-only prompt sends `session/prompt` with `text` + `image` blocks and emits `SessionCreated`/`TurnStarted` carrying `attachments`.

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p agent-desk-core acp::`
Expected: FAIL.

- [ ] **Step 3: Implement `wire.rs` multi-block builders, `manager.rs` pre-build & events, and update workspace struct literals**

Implement `build_acp_prompt_text`, `build_acp_prompt_blocks`, `build_session_prompt_params_with_blocks` in `wire.rs`. Update `StartSessionOptions`, `SendPromptOptions`, `AcpEvent::{SessionCreated, TurnStarted}`, `start_session_with_options`, `send_prompt_with_options`, and `execute_prompt_turn` in `manager.rs` to pre-build blocks synchronously before registering `startup_cancels`/`active_turns`, allow empty prompt when `!options.attachments.is_empty()`, and pass the pre-built `Vec<Value>` to `session/prompt`. Add `attachments: Vec::new()` / `..` to existing `AcpEvent::{SessionCreated, TurnStarted}`, `StartSessionOptions` (`workflow_bridge.rs`), and `SendPromptOptions` (`workflow_bridge.rs`) literals/matches across `crates/server` and `crates/app` (note `routes.rs` and `view.rs` already use `..Default::default()`).

- [ ] **Step 4: Run workspace tests to verify GREEN**

Run: `cargo test --workspace` (with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if needed)
Expected: PASS across the entire workspace.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/acp/ crates/server/src/ crates/app/src/
git commit -m "feat(core): add multi-block ACP prompt encoding and event attachments"
```

---

### Task 4: `crates/server` RFC 7578 Multipart, Attachment & Workspace-File Endpoints, Session Dispatch & Sweeper

**Files:**
- Create: `crates/server/src/attachments.rs`
- Modify: `crates/server/src/lib.rs` (declare `mod attachments;`)
- Modify: `crates/server/src/live.rs` (add `attachments` to `ServerStreamingTurn` + `title_from_prompt_or_attachments`)
- Modify: `crates/server/src/routes.rs` (5 new endpoints, extend `CreateSessionRequest` & `SendPromptRequest` with `attachments` + `MessageAttachmentBinding` + `bind_attachments_to_session` + `resolve_prompt_attachments`)
- Modify: `crates/server/src/runtime.rs` (`AppServerState.{workspace_file_cache, protected_attachment_ids}`, `EmbeddedServerHandle::set_protected_attachment_ids`, startup + 6h orphan draft cleanup task)
- Modify: `crates/server/tests/http_ws_api.rs` (update `AppServerState` struct literals at lines ~2034 & ~8640 + add full integration tests)

**Interfaces:**
- Consumes: `agent_desk_core::attachments::*`, `agent_desk_core::workspace_files::*`, `agent_desk_core::acp::build_acp_prompt_text`, `agent_desk_core::branch::build_branch_handoff_prompt`.
- Produces:
  - `server/src/attachments.rs`: `parse_multipart_file(content_type: &str, body: &[u8]) -> Result<(String, Vec<u8>), ApiError>`, `format_content_disposition(disp_type: &str, filename: &str) -> String`, `map_attachment_error(err: AttachmentError) -> ApiError`.
  - Routes (all behind `require_auth`): `POST /api/attachments` (`DefaultBodyLimit::max(MAX_IMAGE_ATTACHMENT_BYTES + 256 * 1024)`), `DELETE /api/attachments/{id}`, `GET /api/attachments/{id}/content`, `GET /api/workspace-files`, `GET /api/workspace-files/content`.
  - `ServerStreamingTurn.attachments: Vec<PromptAttachment>`.
  - `AppServerState.workspace_file_cache: Arc<WorkspaceFileCache>`, `AppServerState.protected_attachment_ids: Arc<RwLock<HashSet<String>>>`.
  - `EmbeddedServerHandle::set_protected_attachment_ids(&self, ids: HashSet<String>)`.

- [ ] **Step 1: Write unit & integration tests (RED)**

1. In `crates/server/src/attachments.rs` (`#[cfg(test)]`): unit test `parse_multipart_file` for standard `filename="note.txt"`, RFC 5987 `filename*=UTF-8''%E1%BA%A3nh%20ch%E1%BB%A5p.png` *(Review Focus #5)*, quoted boundary, and malformed/missing `file` part (`400`), plus `format_content_disposition` stripping `\r`/`\n` and emitting `filename*`.
2. In `crates/server/tests/http_ws_api.rs`: add integration tests covering:
   - `attachment_upload_delete_and_content_security_guards` *(Review Focus #1, #5)*: multipart PNG (`201`) & `.svg` (`201`, `isImage == false`), >10 MiB body (`413`, `code == "attachment_too_large"`), fake `.png` & binary (`400`), `GET /api/attachments/{id}/content` headers (`nosniff`, PNG `inline`, `.svg` forced `text/plain; charset=utf-8` + `attachment`), `DELETE /api/attachments/{id}` (`200`), and read-only fallback reading an attachment from legacy `hub.db` + `~/.agent-manager/attachments/` *(Review Focus #5)*.
   - `workspace_files_listing_and_image_endpoint_enforce_containment` *(Review Focus #3)*: fuzzy search via `sessionId` and `workspacePath`, excludes `.env.local`/`.git`/symlinks outside root, allows `.env.example`, serves PNG `inline`, rejects `.svg` (`400`) & traversal (`403`).
   - `session_create_branch_prompt_rehydrate_and_delete_cleanup`: `POST /api/sessions` (new + `branchFromSessionId`) and `POST /api/sessions/{id}/prompt` with empty prompt + uploaded image + `@` workspace file, `DELETE` bound upload returns `409 attachment_bound`, `GET /api/sessions/{id}/messages` returns rehydrated `attachments`, `DELETE /api/sessions/{id}` deletes bound session uploads from `state.db` & disk.

- [ ] **Step 2: Run server tests to verify RED**

Run: `cargo test -p agent-desk-server attachments` (retry `BypassSandbox: true` if localhost socket blocked)
Expected: FAIL.

- [ ] **Step 3: Implement `server/src/attachments.rs`, update `live.rs`, `routes.rs`, `runtime.rs`, and `http_ws_api.rs` test constructs**

Implement RFC 7578 multipart parser + attachment error mapper + 5 auth-gated routes. Extend `CreateSessionRequest` (require `SettingsStore` whenever `!attachments.is_empty()`; bind uploads + record `MessageAttachmentBinding` inside `on_created`) and `SendPromptRequest` (pre-resolve with `target_session_id`, compute `baseline_user_count` for `!is_branch_context && role == "user"`, record binding before ACP dispatch & roll back via `remove_message_attachment_binding` if `send_prompt_with_options` fails synchronously, then best-effort `bind_attachments_to_session`). Update `ServerStreamingTurn` + `title_from_prompt_or_attachments`, add `workspace_file_cache` + `protected_attachment_ids` to `AppServerState` (updating all 3 struct literals in `runtime.rs` & `http_ws_api.rs`), and spawn the startup + 6h orphan cleanup loop tied to `shutdown_rx`.

- [ ] **Step 4: Run server tests to verify GREEN**

Run: `cargo test -p agent-desk-server` (use `BypassSandbox: true` if localhost TCP binds are blocked)
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/server/src/ crates/server/tests/http_ws_api.rs
git commit -m "feat(server): add attachment upload/workspace-file APIs, session binding, and orphan sweeper"
```

---

### Task 5: `crates/app` Pure Attachment & `@` Mention State + `ComposerView` Extensions

**Files:**
- Create: `crates/app/src/attachment_state.rs`
- Modify: `crates/app/src/main.rs` (declare `mod attachment_state;`)
- Modify: `crates/app/src/composer.rs` (`cursor_offset`, `replace_byte_range`, `set_on_paste_image`, `set_popup_capture`, `set_on_popup_confirm`)
- Modify: `crates/app/src/state.rs` (`QueuedPrompt.attachments`, `StreamingTurn.attachments`, `ActiveModal::ImageLightbox`, `WorkspaceState.attachments`, `enqueue_prompt_with_attachments`, `dispatching_queued_sessions`)

**Interfaces:**
- Consumes: `agent_desk_core::attachments::{ATTACHMENT_KIND_UPLOAD, ATTACHMENT_KIND_WORKSPACE, MAX_PROMPT_ATTACHMENTS}`, `agent_desk_core::models::PromptAttachment`, `agent_desk_core::workspace_files::WorkspaceFileEntry`, `gpui::{ClipboardEntry, Image}`.
- Produces:
  - `attachment_state.rs`: `ComposerAttachmentStatus`, `ComposerAttachmentItem`, `ActiveAtMentionQuery`, `AtMentionPopupState`, `AttachmentUiState` (`draft_key_for_context`, `items_for_key`, `sync_new_draft_workspace`, `add_ready_item`, `add_error_item`, `remove_item`, `clear_key`, `collect_protected_upload_ids`), `dedupe_workspace_attachment`, `merge_queued_attachments`, `can_submit_composer(prompt: &str, items: &[ComposerAttachmentItem], has_workflow_attach: bool) -> bool`, `format_attachment_size`, `extract_active_at_mention_query`, `apply_at_mention_selection`, `resolve_composer_key_action` updates for `popup_capture`.
  - `composer.rs`: `cursor_offset(&self) -> usize`, `replace_byte_range(&mut self, range: Range<usize>, replacement: &str, new_cursor: Option<usize>, cx: &mut Context<Self>)`, `set_on_paste_image(...)`, `set_popup_capture(&mut self, active: bool)`, `set_on_popup_confirm(...)`.
  - `state.rs`: `WorkspaceState::enqueue_prompt_with_attachments(&mut self, session_id: &str, prompt: String, model: Option<String>, attachments: Vec<PromptAttachment>) -> QueuedPrompt` (existing `enqueue_prompt` delegates with `Vec::new()`).

- [ ] **Step 1: Write failing pure unit tests in `crates/app/src/attachment_state.rs` and `crates/app/src/composer.rs`**

Create `crates/app/src/attachment_state.rs` and add tests in `attachment_state.rs` & `composer.rs` covering:
- `separates_four_draft_keys_and_prunes_workspace_chips_on_new_draft_ws_change` *(Review Focus #2)*: verifies `"new"`, `"sub:<parent>"`, `"branch:<sid>:<step>"`, `"session:<sid>"` stay isolated, and switching `"new"` to a different workspace removes `workspace` chips while keeping `upload` chips.
- `merge_queued_attachments_dedupes_and_refuses_over_max_ten` *(Review Focus #5)*: merges unique upload/workspace items when `<= 10`; returns `Err` leaving both slices intact when combined unique count `> 10`.
- `can_submit_composer_blocks_errors_and_workflow_attach_conflicts` *(Review Focus #5)*: rejects `Error` items and rejects any combination where `has_workflow_attach == true && !items.is_empty()`.
- `extract_and_apply_at_mention_handles_vietnamese_utf8_code_blocks_and_trailing_dots`: tests Vietnamese diacritics before/after `@`, ignores `dev@company.com`, inline `` `@foo` ``, fenced code blocks, and trailing `.`; replaces `@query` with `@relPath ` returning accurate UTF-8 cursor byte index.
- `composer_popup_capture_routes_nav_confirm_and_escape_without_submitting`: unit tests pure `resolve_composer_key_action` / `ComposerState` so `Up`/`Down`/`Enter`/`Tab`/`Escape` route to popup callbacks when `popup_capture == true` and not composing IME, and `replace_byte_range` clears `marked_range` safely.

- [ ] **Step 2: Run app unit tests to verify RED**

Run: `cargo test -p agent-desk-app attachment_state` and `cargo test -p agent-desk-app composer::tests`
Expected: FAIL.

- [ ] **Step 3: Implement `attachment_state.rs`, `composer.rs` extensions, and `state.rs` field updates**

Implement all pure types/helpers in `attachment_state.rs`, add `cursor_offset`/`replace_byte_range`/`on_paste_image`/`popup_capture` to `composer.rs`, add `attachments: Vec<PromptAttachment>` to `QueuedPrompt` & `StreamingTurn`, add `ActiveModal::ImageLightbox { path: PathBuf, name: String }`, and wire `AttachmentUiState` + `enqueue_prompt_with_attachments` + `dispatching_queued_sessions: HashSet<String>` onto `WorkspaceState` in `state.rs`. Keep `apply_acp_event` storing `attachments` on `StreamingTurn`.

- [ ] **Step 4: Run app unit tests to verify GREEN**

Run: `cargo test -p agent-desk-app`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/main.rs crates/app/src/attachment_state.rs crates/app/src/composer.rs crates/app/src/state.rs
git commit -m "feat(app): add pure attachment/mention state and ComposerView paste/popup extensions"
```

---

### Task 6: `crates/app` Desktop GPUI Attachments UI, `@` Mention Popup, Queue Lifecycle & Lightbox

**Files:**
- Modify: `crates/app/src/view.rs`

**Interfaces:**
- Consumes: `agent_desk_core::attachments::*`, `agent_desk_core::workspace_files::*`, `crate::attachment_state::*`, `crate::composer::ComposerView`, `EmbeddedServerHandle::set_protected_attachment_ids`, `gpui::{ClipboardEntry, ExternalPaths, ImageFormat, ObjectFit, PathPromptOptions, img}`.
- Produces: Complete Desktop GPUI UX & lifecycle handlers inside `AgentDeskView`.

- [ ] **Step 1: Add pure-logic unit tests inside `crates/app/src/view.rs` (`#[cfg(test)]`)**

Add unit tests in `crates/app/src/view.rs` covering:
- `queue_cleanup_deletes_only_unreferenced_draft_uploads`: when removing/clearing a `QueuedPrompt` or dropping on permanent attachment error, upload IDs still referenced by another `QueuedPrompt` or composer draft are preserved while unreferenced ones are deleted.
- `dispatch_queued_error_classifies_permanent_attachment_failures`: `AttachmentError::{NotFound, Forbidden, Invalid, TooLarge, Conflict}` is classified as permanent (drops item + sets `session_errors` without `requeue_prompt_front`), while missing workspace path / transient ACP failure still calls `requeue_prompt_front`.
- `resolve_local_image_path_checks_state_then_hub_fallback_and_workspace_containment`: unit tests local thumbnail path resolution for `upload` (`state.db` → `hub.db` read-only fallback) and `workspace` (symlink-safe containment).

- [ ] **Step 2: Run new `view.rs` tests to verify RED**

Run: `cargo test -p agent-desk-app view::tests`
Expected: FAIL.

- [ ] **Step 3: Wire GPUI attachments, `@` mention popup, queue lifecycle, thumbnails, and Lightbox in `crates/app/src/view.rs`**

Implement cleanly in `view.rs`:
1. Add `workspace_file_cache: Arc<WorkspaceFileCache>` on `AgentDeskView`; helper `sync_protected_attachment_ids()` feeding `server_handle.set_protected_attachment_ids(self.state.attachments.collect_protected_upload_ids(&self.state.queued_prompts))` whenever drafts or queues change.
2. Wire `on_paste_image` (`Png`/`Jpeg`/`Webp`/`Gif` → `clipboard-image.<ext>` via `save_uploaded_attachment` on `cx.background_executor()`; unsupported formats show clear error), `cx.prompt_for_paths` (`＋ Tệp`), `@ File` insert button, and `.on_drop::<ExternalPaths>` on Column 3.
3. Observe `self.composer` cursor/text changes via `cx.observe`: query `list_workspace_files` asynchronously using `request_seq` stale guard, render `@` mention popover above Composer, sync `composer.set_popup_capture(true/false)`, and select on `Enter`/`Tab`/click via `composer.replace_byte_range` + `dedupe_workspace_attachment`.
4. Render `render_composer_attachment_strip` (48×48 `gpui::img` clickable for Lightbox + file chips + `×` deleting draft uploads via `delete_draft_attachment`). Enforce mutual exclusion with `WorkflowAttachBar` (`＋ Chain steps`) per Spec §6.3, and clean up draft uploads in `handle_cancel_new_session_draft` and `confirm_delete_session`.
5. Update `handle_submit_from_button` / `submit_prompt` / `dispatch_manual_prompt_to_acp` for Chat, New, Sub-session, and Branching (async `resolve_prompt_attachments`, `MessageAttachmentBinding`, `bind_attachments_to_session`, restoring both text & attachments if synchronous dispatch fails).
6. Update Queue lifecycle (`enqueue_prompt_with_attachments` keeping uploads `Draft`, `handle_edit_queued_prompt` using `merge_queued_attachments` max-10 guard, `handle_remove_queued_prompt`/`handle_clear_queued_prompts` unreferenced draft cleanup, async `dispatch_queued_prompt_to_acp`/`handle_send_queued_now` guarded by `dispatching_queued_sessions` and dropping permanent attachment errors, `📎 N` queue strip badge).
7. Render 96×96 image thumbnails + file chips in `render_message_bubble` & `render_streaming_turn`, and render `ActiveModal::ImageLightbox` (`ObjectFit::Contain`, `Esc` / backdrop click to close).

- [ ] **Step 4: Run `agent-desk-app` tests and binary build to verify GREEN**

Run: `cargo test -p agent-desk-app && cargo build --bin agent-desk`
Expected: PASS and clean build with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/view.rs
git commit -m "feat(app): wire Desktop GPUI attachments, @ mention picker, queue lifecycle, and lightbox"
```

---

### Task 7: `web/` Mobile PWA Attachment Helpers, Tests, Components, Screens & Dist Rebuild

**Files:**
- Modify: `web/src/types.ts`, `web/src/api.ts`, `web/src/lib/workflows.ts`, `web/src/App.tsx`
- Create: `web/src/lib/attachments.ts`, `web/src/lib/promptMentions.ts`, `web/tests/attachments.test.ts`
- Create: `web/src/components/{AttachmentStrip.tsx, FileMentionPicker.tsx, ImageLightboxModal.tsx}`
- Modify: `web/src/components/{SessionDetail.tsx, NewSessionSheet.tsx}`, `web/src/styles.css`
- Rebuild: `web/dist/`

**Interfaces:**
- Consumes: REST `/api/attachments*`, `/api/workspace-files*`, `POST /api/sessions`, `POST /api/sessions/{id}/prompt`.
- Produces:
  - `web/src/lib/attachments.ts`: `MAX_PROMPT_ATTACHMENTS = 10`, `MAX_IMAGE_ATTACHMENT_BYTES`, `MAX_TEXT_ATTACHMENT_BYTES`, `COMPOSER_FILE_ACCEPT`, `ComposerAttachmentItem`, `validateDeviceFile`, `extractClipboardFiles`, `formatAttachmentSize`, `getAttachmentDisplayName`.
  - `web/src/lib/promptMentions.ts`: `ActiveFileMentionQuery`, `extractActiveFileMentionQuery`, `applyFileMentionSelection`.
  - `web/src/api.ts`: `uploadAttachment`, `deleteAttachment`, `listWorkspaceFiles`, `buildAttachmentContentUrl`, `ERROR_CODE_MESSAGES` entries (`attachment_not_found`, `attachment_bound`, `attachment_forbidden`, `attachment_too_large`, `unsupported_attachment_type`, `invalid_attachment`).
  - `web/src/lib/workflows.ts`: extend `canSubmitComposer` with optional `attachments?: readonly ComposerAttachmentItem[]` preserving all existing callers & enforcing `attachDraft !== null && attachments.length > 0 => false` + blocking `uploading`/`error` items.

- [ ] **Step 1: Write failing unit tests in `web/tests/attachments.test.ts`**

Create `web/tests/attachments.test.ts` testing:
- `validateDeviceFile`: raster images (10 MiB limit), `.svg` classified as text (2 MiB limit, `isImage: false`), `.ts` browser `video/mp2t` quirk allowed, binary/PDF/TIFF/HEIC/`.ds_store` rejected.
- `extractClipboardFiles`: extracts pasted files without duplicating across `items` and `files`.
- `extractActiveFileMentionQuery` & `applyFileMentionSelection`: Vietnamese text, email exclusion, code-block exclusion, trailing dot guard, cursor positioning after `@relPath `.
- `buildAttachmentContentUrl` & `canSubmitComposer` *(Review Focus #5)*: builds `/api/attachments/{id}/content` and `/api/workspace-files/content?...` without token in query; `canSubmitComposer` allows empty prompt when `attachments` has ready item, blocks `uploading`/`error`, and blocks `attachDraft !== null && attachments.length > 0`.

- [ ] **Step 2: Run Web tests to verify RED**

Run: `node --test web/tests/attachments.test.ts`
Expected: FAIL (missing modules/functions).

- [ ] **Step 3: Implement `types.ts`, `api.ts`, `lib/{attachments.ts, promptMentions.ts, workflows.ts}` and verify tests GREEN**

Implement pure modules and API client helpers, update `ServerStreamingTurn.attachments` propagation in `web/src/App.tsx`, and verify:
Run: `node --test web/tests/attachments.test.ts web/tests/workflows.test.ts web/tests/automations.test.ts web/tests/subagents.test.ts`
Expected: PASS.

- [ ] **Step 4: Create `AttachmentStrip.tsx`, `FileMentionPicker.tsx`, `ImageLightboxModal.tsx`, wire `SessionDetail.tsx` & `NewSessionSheet.tsx`, update `styles.css`, and rebuild `web/dist/`**

Implement the 3 Mobile-First components (44×44px touch targets), wire Chat Composer (mutual exclusion with `attachDraft`, paste, drop, `＋ Ảnh/Tệp`, `@ File`, `@` mention picker, draft delete on remove), Chat Stream + `streamingTurn` thumbnails + Lightbox, Branch Sheet, and `NewSessionSheet` (clearing `workspace` chips on `workspacePath` change, cleaning draft uploads on remove/close). Run:
`npm --prefix web run typecheck && node --test web/tests/attachments.test.ts web/tests/workflows.test.ts web/tests/automations.test.ts web/tests/subagents.test.ts && npm --prefix web run build`
Expected: 0 TypeScript errors, all tests PASS, clean `web/dist/` build.

- [ ] **Step 5: Commit**

```bash
git add web/
git commit -m "feat(web): add Mobile PWA attachments, @ file mention picker, lightbox, and rebuild dist"
```

---

### Task 8: Roadmap/README Sync & Full Workspace Verification Gates

**Files:**
- Modify: `README.md`
- Modify: `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`
- Modify: `docs/superpowers/specs/2026-12-16-stage4c1-workflows-core-and-ui-design.md`
- Modify: `docs/superpowers/specs/2026-12-17-stage4d1-scheduled-automations-core-and-ui-design.md`
- Modify: `docs/superpowers/specs/2026-12-17-stage4d2-scheduled-automations-advanced-design.md`

- [ ] **Step 1: Update Roadmap, README & stale 2E/2F spec cross-references**

Update `README.md` and `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md` to mark **Chặng 2E-1 (Prompt Attachments & `@` mention file workspace)** complete (`[x]` / summary note), note **Chặng 2E-2 (Workflows Attachments)** remaining, and fix the 3 stale `2E`/`2F` labels in `stage4c1`, `stage4d1`, and `stage4d2` specs so `2E` consistently denotes Prompt Attachments and `2F` denotes Multi-Coding Agent.

- [ ] **Step 2: Run all 4 `AGENTS.md` verification gates & all Web checks**

Run sequentially (use `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if `xcode-select` points to CommandLineTools, and `BypassSandbox: true` if sandbox blocks localhost TCP / `/var/db/xcode_select_link`):
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
npm --prefix web run typecheck && npm --prefix web run build && node --test web/tests/attachments.test.ts web/tests/workflows.test.ts web/tests/automations.test.ts web/tests/subagents.test.ts
```
Expected: 0 error, 0 warning across all commands.

- [ ] **Step 3: Commit**

```bash
git add README.md docs/superpowers/specs/
git commit -m "docs: mark Stage 2E-1 complete and align 2E/2F labels across roadmap and specs"
```
