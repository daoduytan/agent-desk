# Stage 2A — Antigravity ACP Stdio & Pure-GPUI Composer Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enable real interactive chat, session creation, live streaming, cancellation, and permission approval with Antigravity (`agy acp --app-data-dir antigravity --process-per-session --sandbox --stdio`) inside `agent-desk`, while keeping `~/.agent-manager/hub.db` strictly read-only and adding zero new external dependencies.

**Architecture:** Stage 2A splits into **Phase 2A-Core (`crates/core/src/acp/`, Tasks 1–3)** and **Phase 2A-App (`crates/app/src/`, Tasks 4–7)**. `crates/core` implements a `std`-only line-delimited JSON-RPC 2.0 ACP client & manager over an injectable stdio `AcpStarter` trait (fully testable with in-memory pipes) emitting `AcpEvent`s over `std::sync::mpsc`. `crates/app` adds a pure-Rust `ComposerState` + GPUI `EntityInputHandler` `ComposerView` (native macOS Vietnamese IME + clipboard), extends `WorkspaceState` with live streaming/permission/synthetic-session overlays, wires a zero-polling `cx.spawn` + `background_executor` event pump into `AgentDeskView`, and shuts down the `agy acp` subprocess cleanly on app quit.

**Tech Stack:** Rust (`rustc 1.95+`, edition `2024`), existing workspace crates only (`std`, `serde`, `serde_json`, `rusqlite`, `gpui = "0.2.2"`).

**Spec:** [2026-12-14-stage2a-antigravity-acp-and-composer-design.md](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/docs/superpowers/specs/2026-12-14-stage2a-antigravity-acp-and-composer-design.md)

## Global Constraints

- Platform: macOS (GPUI `0.2.2`; pass `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` to `cargo`; never hardcode it in `.cargo/config.toml`).
- **Zero new external dependencies:** Do **not** add `tokio`, `gpui-component`, `chrono`, `axum`, or any other crate to `Cargo.toml`.
- Dependency boundaries (`AGENTS.md`): `crates/core` must not depend on `gpui` or HTTP crates; `crates/server` stays unchanged in Stage 2A.
- Keep `~/.agent-manager/hub.db` **100% read-only**; never write to `hub.db` or modify `../agent-manager`.
- Exact `agy acp` CLI flags: `["acp", "--app-data-dir", app_data_dir, "--process-per-session", "--sandbox" (unless disable_sandbox), "--stdio"]`.
- Never block GPUI's UI thread on subprocess startup or ACP RPC calls; always kill/clean up the `agy acp` child process on shutdown/quit.
- All 4 mandatory `AGENTS.md` gates must pass with 0 errors and 0 warnings (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`).

## Review Focus

1. **UTF-16 <-> UTF-8 IME offsets for Vietnamese & emoji in `ComposerState`:** macOS `NSTextInputClient` communicates with GPUI `EntityInputHandler` in UTF-16 code units; multi-byte Vietnamese diacritics and surrogate-pair emoji must never panic or slice mid-codepoint during typing, Telex/VNI IME `marked_range` replacement, backspace, or selection — pinned in Task 4.
2. **Pre-session startup failure (`agy` missing or `session/new` RPC error) & prompt preservation:** failing before a `session_id` exists must emit `AcpEvent::SessionCreateFailed` carrying the original `prompt`, reset `draft.submitting = false`, restore the user's text into `ComposerView`, and display the error clearly — pinned in Task 3, Task 5, Task 6.
3. **Cancellable RPC waits & subprocess cleanup (`Dừng` & `Cmd+Q`):** `cancel_session` must wake a worker blocked in `initialize`/`session/load`/`session/prompt` via an `AtomicBool` cancel flag, cancel pending permissions (`outcome: cancelled`), and `AcpManager::shutdown()` / `Drop` must terminate `agy acp` without leaving zombie processes — pinned in Task 2, Task 3, Task 6.
4. **Local turn vs external `Running` status & `is_multi_agent` locking:** only `streaming_turns` (local `AcpManager` turns) enables `Dừng` and disables duplicate submits; external disk `Running` (including 10-minute `not_fully_idle`) shows a non-blocking notice without locking Composer; non-Antigravity and `is_multi_agent` sessions stay locked in 2A — pinned in Task 5, Task 6.
5. **Global shortcut propagation while typing in `ComposerView`:** `ComposerView`'s `on_key_down` must NOT swallow `Cmd+Q`, `Cmd+W`, `Cmd+R`, or `Cmd+B`, and pressing `Enter` while `marked_range.is_some()` (IME confirming Vietnamese/CJK) must NOT submit the prompt prematurely — pinned in Task 4 & Task 6.

---

## Phase 2A-Core — `crates/core/src/acp/` (`std`-only)

### Task 1: ACP JSON-RPC 2.0 Wire Types & Parsers (`crates/core/src/acp/wire.rs`)

**Files:**
- Create: `crates/core/src/acp/mod.rs`
- Create: `crates/core/src/acp/wire.rs`
- Modify: `crates/core/src/lib.rs` (add `pub mod acp;`)

**Interfaces:**
- Consumes: `serde`, `serde_json`
- Produces (in `agent_desk_core::acp::wire` and re-exported in `agent_desk_core::acp`):
  - `pub struct RpcRequest { pub jsonrpc: &'static str, pub id: u64, pub method: String, pub params: Value }`
  - `pub struct RpcNotification { pub jsonrpc: &'static str, pub method: String, pub params: Value }`
  - `pub struct RpcOutgoingResponse { pub jsonrpc: &'static str, pub id: Value, pub result: Option<Value>, pub error: Option<RpcError> }`
  - `pub struct RpcError { pub code: i64, pub message: String }`
  - `pub enum RpcIncoming { Response { id: Value, result: Option<Value>, error: Option<RpcError> }, Request { id: Value, method: String, params: Value }, Notification { method: String, params: Value } }`
  - `pub fn parse_rpc_line(line: &str) -> Result<RpcIncoming, String>`
  - `pub enum AcpUpdateKind { AgentMessageChunk, AgentThoughtChunk, ToolActivity, OtherSummary }`
  - `pub struct ParsedSessionUpdate { pub session_id: String, pub kind: AcpUpdateKind, pub text: String }`
  - `pub struct AcpPermissionOption { pub option_id: String, pub name: String, pub kind: String }`
  - `pub struct ParsedPermissionRequest { pub session_id: String, pub tool_call_id: String, pub tool_name: String, pub summary: String, pub args_json: String, pub allow_option_id: String, pub deny_option_id: String }`
  - `pub struct PendingPermissionInfo { pub id: String, pub session_id: String, pub tool_name: String, pub summary: String, pub args_json: String, pub created_at_ms: i64 }`
  - Param/result builders: `build_initialize_params()`, `build_session_new_params(cwd: &str)`, `build_session_load_params(session_id: &str, cwd: &str)`, `build_session_prompt_params(session_id: &str, prompt: &str)`, `build_session_cancel_params(session_id: &str)`, `build_permission_selected_result(option_id: &str)`, `build_permission_cancelled_result()`
  - Parsers: `select_permission_options(&[AcpPermissionOption]) -> (String, String)`, `parse_session_update(&Value) -> Option<ParsedSessionUpdate>`, `parse_permission_request(&Value) -> Result<ParsedPermissionRequest, String>`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/acp/wire.rs`, create `crates/core/src/acp/mod.rs`, and wire `pub mod acp;` in `crates/core/src/lib.rs`**

Tests to include:
1. `parse_rpc_line_distinguishes_response_request_and_notification`
2. `select_permission_options_follows_go_priority_rules` (`allow_once` > `allow_always` > name heuristic > first; `reject_once` > `reject_always` > name heuristic > last distinct non-allow)
3. `parse_session_update_classifies_message_thought_tool_and_array_content`
4. `parse_permission_request_extracts_tool_summary_from_raw_input_fallbacks` (both `CommandLine` and `Path` fallbacks + empty `rawInput` -> `"{}"`)

- [ ] **Step 2: Run test to verify RED failure**

Run: `cargo test -p agent-desk-core acp::wire`
Expected: FAIL with missing types/functions.

- [ ] **Step 3: Implement `crates/core/src/acp/wire.rs` and re-exports in `crates/core/src/acp/mod.rs`**

Match the exact JSON-RPC 2.0 wire schema from `../agent-manager/internal/node/antigravity/acp.go` (`protocolVersion: 1`, `clientCapabilities: {}`, `outcome: { outcome: "selected", optionId }` / `outcome: { outcome: "cancelled" }`, `select_permission_options`, `extractSessionUpdateSummary`).

- [ ] **Step 4: Verify tests, fmt, and clippy pass**

Run: `cargo fmt --all -- --check && cargo clippy -p agent-desk-core --all-targets -- -D warnings && cargo test -p agent-desk-core`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/lib.rs crates/core/src/acp/mod.rs crates/core/src/acp/wire.rs
git commit -m "feat(core): add ACP JSON-RPC 2.0 wire types and parsers"
```

---

### Task 2: ACP Stdio Transport, Binary Resolution & `AcpProcess` (`crates/core/src/acp/client.rs`)

**Files:**
- Create: `crates/core/src/acp/client.rs`
- Modify: `crates/core/src/acp/mod.rs` (add `pub mod client;`)

**Interfaces:**
- Consumes: `crate::models::CoreError`, `crate::acp::wire::*`
- Produces (in `agent_desk_core::acp::client` and re-exported in `agent_desk_core::acp`):
  - `pub struct AcpTransport { pub stdin: Box<dyn Write + Send>, pub stdout: Box<dyn Read + Send>, pub stderr: Option<Box<dyn Read + Send>>, pub shutdown: Box<dyn FnOnce() + Send> }`
  - `pub trait AcpStarter: Send + Sync { fn start(&self, binary: &str, args: &[String]) -> Result<AcpTransport, CoreError>; }`
  - `pub struct DefaultAcpStarter;`
  - `pub fn resolve_agy_binary(home_dir: Option<&Path>, path_env: Option<&OsStr>) -> Option<PathBuf>`
  - `pub fn build_acp_args(app_data_dir: &str, disable_sandbox: bool) -> Vec<String>`
  - `pub struct AcpProcess` with:
    - `pub fn spawn(transport: AcpTransport, on_request: Arc<dyn Fn(Value, String, Value) + Send + Sync>, on_notification: Arc<dyn Fn(String, Value) + Send + Sync>, on_exit: Arc<dyn Fn(String) + Send + Sync>) -> Self`
    - `pub fn call_with_cancel(&self, method: &str, params: Value, cancel_flag: &AtomicBool, timeout: Duration) -> Result<Value, CoreError>` (polls `rx.recv_timeout(Duration::from_millis(50))`, checks `cancel_flag`, includes stderr tail summary on process exit!)
    - `pub fn notify(&self, method: &str, params: Value) -> Result<(), CoreError>`
    - `pub fn respond_result(&self, id: Value, result: Value) -> Result<(), CoreError>`
    - `pub fn respond_error(&self, id: Value, code: i64, message: impl Into<String>) -> Result<(), CoreError>`
    - `pub fn is_closed(&self) -> bool`
    - `pub fn stderr_tail(&self) -> String`
    - `pub fn close(&self)` (idempotent; closes writer, runs shutdown closure once, joins reader/stderr threads safely without deadlock)

- [ ] **Step 1: Write failing unit tests in `crates/core/src/acp/client.rs` and export `pub mod client;` in `mod.rs`**

Tests using in-memory channel-backed `Read`/`Write` pipes (no external `agy` binary):
1. `build_acp_args_includes_process_per_session_and_optional_sandbox`
2. `resolve_agy_binary_prefers_home_local_bin_then_path` (using temporary fake executable files in temp dirs)
3. `acp_process_correlates_calls_dispatches_requests_and_notifications_and_handles_eof`
4. `acp_process_call_with_cancel_aborts_promptly_when_cancel_flag_is_set`

- [ ] **Step 2: Run test to verify RED failure**

Run: `cargo test -p agent-desk-core acp::client`
Expected: FAIL with missing types/functions.

- [ ] **Step 3: Implement `crates/core/src/acp/client.rs`**

- `DefaultAcpStarter`: spawns `Command::new(binary).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())`; shutdown closure kills child (`let _ = child.kill(); let _ = child.wait();`).
- Bounded ring buffer (e.g., last 4 KiB) for stderr reader thread so stderr never blocks the child process and provides diagnostic context when `initialize` or `agy acp` fails.
- `AcpProcess` reader thread reads lines (`BufRead::read_line`), parses via `parse_rpc_line`, routes responses by `id` (integer or stringified integer), invokes `on_request` / `on_notification`, and on EOF marks closed, drains all `pending_calls` with an error, and fires `on_exit`.

- [ ] **Step 4: Verify tests, fmt, and clippy pass**

Run: `cargo fmt --all -- --check && cargo clippy -p agent-desk-core --all-targets -- -D warnings && cargo test -p agent-desk-core`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/acp/mod.rs crates/core/src/acp/client.rs
git commit -m "feat(core): add std-only ACP stdio transport and AcpProcess client"
```

---

### Task 3: `AcpManager` Lifecycle, Session Dispatch & Permissions (`crates/core/src/acp/manager.rs`)

**Files:**
- Create: `crates/core/src/acp/manager.rs`
- Modify: `crates/core/src/acp/mod.rs` (add `pub mod manager;` and re-export public API)

**Interfaces:**
- Consumes: `crate::models::CoreError`, `crate::acp::{wire::*, client::*}`
- Produces (in `agent_desk_core::acp::manager` and re-exported in `agent_desk_core::acp`):
  - `pub struct AcpConfig { pub binary_path: Option<PathBuf>, pub app_data_dir: String, pub disable_sandbox: bool, pub starter: Arc<dyn AcpStarter> }` with `AcpConfig::default_antigravity(home_dir: Option<&Path>) -> Self`
  - `pub enum AcpEvent`:
    - `SessionCreated { session_id: String, workspace_path: String, project_name: String, prompt: String }`
    - `SessionCreateFailed { workspace_path: String, prompt: String, error: String }`
    - `TurnStarted { session_id: String, prompt: String }`
    - `Update { session_id: String, kind: AcpUpdateKind, text: String }`
    - `PermissionRequested(PendingPermissionInfo)`
    - `PermissionResolved { perm_id: String, session_id: String }`
    - `TurnCompleted { session_id: String, cancelled: bool, error: Option<String> }`
    - `ProcessExited { reason: String }`
  - `pub struct AcpManager` (internally `Arc<ManagerInner>` so worker threads can hold clones safely):
    - `pub fn new(cfg: AcpConfig) -> (Self, mpsc::Receiver<AcpEvent>)`
    - `pub fn start_session(&self, workspace_path: String, prompt: String) -> Result<(), CoreError>` (validates non-empty trimmed workspace_path & prompt synchronously, then spawns worker thread for `ensure_process` -> `session/new` -> `SessionCreated` -> `session/prompt` -> `TurnCompleted`; emits `SessionCreateFailed` if startup or `session/new` fails)
    - `pub fn send_prompt(&self, session_id: String, workspace_path: String, prompt: String) -> Result<(), CoreError>` (rejects empty prompt/session or already-active turn on `session_id`; marks active turn + emits `TurnStarted`, spawns worker thread for `ensure_process` -> `session/load` if not in `loaded_sessions` -> `session/prompt` -> `TurnCompleted`)
    - `pub fn cancel_session(&self, session_id: &str) -> Result<(), CoreError>` (flips `cancel_flag`, sends `session/cancel` notification, cancels all pending permissions for `session_id` with `outcome: cancelled`)
    - `pub fn decide_permission(&self, perm_id: &str, allow: bool) -> Result<(), CoreError>` (removes pending permission, sends `outcome: selected { optionId }` or `cancelled` if option empty, emits `PermissionResolved`)
    - `pub fn shutdown(&self)` & `impl Drop for AcpManager`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/acp/manager.rs` and export `pub mod manager;` in `mod.rs`**

Tests using a scripted fake ACP server over in-memory transport:
1. `start_session_initializes_creates_session_streams_updates_and_completes`
2. `start_session_emits_session_create_failed_preserving_prompt_on_error` (tests both missing binary/starter error and `session/new` RPC error)
3. `send_prompt_loads_once_rejects_concurrent_turn_and_handles_permission_approval`
4. `cancel_session_cancels_pending_permission_and_completes_cancelled`
5. `shutdown_cleans_up_process_and_cancels_pending_permissions`

- [ ] **Step 2: Run test to verify RED failure**

Run: `cargo test -p agent-desk-core acp::manager`
Expected: FAIL with missing `AcpManager` / `AcpEvent`.

- [ ] **Step 3: Implement `crates/core/src/acp/manager.rs`**

- Serialize `ensure_process()` with a dedicated `init_mu: Mutex<()>` so concurrent calls never double-spawn `agy acp`; clear `loaded_sessions` whenever a new subprocess is spawned.
- On `session/request_permission`, store `(proc, req_id, session_id, allow_option_id, deny_option_id)` in `pending_permissions` and emit `AcpEvent::PermissionRequested`; return `-32601` for unknown server methods.
- Ensure `AcpManager::Drop` calls `self.shutdown()` cleanly (only once via `AtomicBool`).

- [ ] **Step 4: Verify tests, fmt, and clippy pass**

Run: `cargo fmt --all -- --check && cargo clippy -p agent-desk-core --all-targets -- -D warnings && cargo test -p agent-desk-core`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/acp/mod.rs crates/core/src/acp/manager.rs
git commit -m "feat(core): add AcpManager for Antigravity session dispatch and permissions"
```

---

## Phase 2A-App — `crates/app` Composer, Live State & Interactive View

### Task 4: Pure `ComposerState` & GPUI `ComposerView` (`crates/app/src/composer.rs`)

**Files:**
- Create: `crates/app/src/composer.rs`
- Modify: `crates/app/src/main.rs` (temporarily add `#[allow(dead_code)] mod composer;` until Task 6 wires it)

**Interfaces:**
- Consumes: `gpui` (`EntityInputHandler`, `ElementInputHandler`, `UTF16Selection`, `KeyDownEvent`, `ClipboardItem`, `TextRun`, `window.text_system().shape_line`, `window.paint_quad`, `window.handle_input`)
- Produces (in `crates/app/src/composer.rs`):
  - `pub struct ComposerState` (pure Rust, unit-tested without GPU):
    - `pub fn new() -> Self`
    - `pub fn content(&self) -> &str`, `pub fn is_empty(&self) -> bool`, `pub fn is_composing_ime(&self) -> bool`
    - `pub fn selected_range(&self) -> Range<usize>`, `pub fn marked_range(&self) -> Option<Range<usize>>`
    - `pub fn set_text(&mut self, text: impl Into<String>)` (moves cursor to end, clears marked range)
    - `pub fn take_trimmed_prompt(&mut self) -> Option<String>` (if trimmed empty returns `None` without clearing; otherwise clears content/selection/marked and returns `Some(trimmed)`)
    - UTF-16 helpers: `pub fn offset_from_utf16(&self, utf16_offset: usize) -> usize`, `pub fn offset_to_utf16(&self, byte_offset: usize) -> usize`, `pub fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize>`, `pub fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize>`
    - Editing ops: `replace_text_in_range_utf16`, `replace_and_mark_text_in_range_utf16`, `unmark_text`, `backspace`, `delete_forward`, `move_left`, `move_right`, `move_home`, `move_end`, `select_all`, `selected_text`, `insert_newline`, `insert_text`
  - `pub fn should_propagate_global_shortcut(key: &str, platform: bool, shift: bool, control: bool, alt: bool) -> bool` (returns `true` for `cmd-q`, `cmd-w`, `cmd-r`, `cmd-b` so `ComposerView` never swallows global shortcuts!)
  - `pub struct ComposerView` (`impl Render`, `impl EntityInputHandler`):
    - `pub fn new(placeholder: impl Into<SharedString>, on_submit: impl Fn(String, &mut Window, &mut App) + 'static, cx: &mut Context<Self>) -> Self`
    - `pub fn set_disabled(&mut self, disabled: bool, placeholder: impl Into<SharedString>, cx: &mut Context<Self>)`
    - `pub fn restore_text(&mut self, text: String, cx: &mut Context<Self>)`
    - `pub fn take_trimmed_prompt(&mut self, cx: &mut Context<Self>) -> Option<String>`
    - `pub fn focus_handle(&self) -> &FocusHandle`

- [ ] **Step 1: Write failing unit tests in `crates/app/src/composer.rs` and add `#[allow(dead_code)] mod composer;` in `crates/app/src/main.rs`**

Tests covering:
1. `utf16_utf8_roundtrip_handles_vietnamese_and_emoji_safely` (`"Xin chào 👋 thế giới"` at every character boundary + out-of-bounds clamped safely)
2. `ime_composition_replaces_marked_range_for_vietnamese_telex` (`replace_and_mark_text_in_range_utf16` -> update marked text -> commit via `replace_text_in_range_utf16(None, "â")` + `unmark_text`)
3. `editing_navigation_selection_newline_and_take_prompt` (backspace, delete_forward, selection replace, left/right/home/end, `insert_newline`, `take_trimmed_prompt` rejecting `"   \n  "` and clearing on valid text)
4. `global_shortcut_propagation_allows_cmd_q_w_r_b_and_keeps_edit_keys_local`

- [ ] **Step 2: Run test to verify RED failure**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app composer`
Expected: FAIL with missing `ComposerState` / `should_propagate_global_shortcut`.

- [ ] **Step 3: Implement `ComposerState`, `ComposerInputElement`, and `ComposerView` in `crates/app/src/composer.rs`**

- `ComposerInputElement` implements `gpui::Element` to shape each line (`'\n'`-separated) via `window.text_system().shape_line(...)`, register `window.handle_input(&focus_handle, ElementInputHandler::new(bounds, entity), cx)` during `paint`, render placeholder when empty, draw selection highlight, IME underline for `marked_range`, text lines, and cursor caret when focused.
- `ComposerView::on_key_down`:
  - If `should_propagate_global_shortcut(...)` -> return immediately without `cx.stop_propagation()`.
  - If `disabled` -> return.
  - `enter` without `shift` (and `!self.state.is_composing_ime()`): call `take_trimmed_prompt` and invoke `on_submit`.
  - `enter` with `shift`: `insert_newline()`.
  - `backspace`, `delete`, `left`, `right`, `home`, `end`, `cmd-a`, `cmd-c`, `cmd-x`, `cmd-v` (using `cx.read_from_clipboard()` / `cx.write_to_clipboard(ClipboardItem::new_string(...))`).
  - Leave normal printable keys unhandled in `on_key_down` so macOS `NSTextInputClient` routes them through `EntityInputHandler` (enabling full Vietnamese Telex/VNI IME!).

- [ ] **Step 4: Verify tests, fmt, and clippy pass**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check && DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings && DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/main.rs crates/app/src/composer.rs
git commit -m "feat(app): add pure ComposerState and GPUI EntityInputHandler ComposerView"
```

---

### Task 5: Live Streaming, Permissions & Draft State in `WorkspaceState` (`crates/app/src/state.rs`)

**Files:**
- Modify: `crates/app/src/state.rs`

**Interfaces:**
- Consumes: `agent_desk_core::acp::{AcpEvent, AcpUpdateKind, PendingPermissionInfo}`, `agent_desk_core::models::*`
- Produces (in `crates/app/src/state.rs`):
  - `pub struct StreamingTurn { pub user_prompt: String, pub assistant_text: String, pub thinking_text: String, pub activity: String, pub started_at_ms: i64 }`
  - `pub struct NewSessionDraft { pub project_name: String, pub workspace_path: String, pub submitting: bool }`
  - `pub enum ComposerEligibility { Enabled, DisabledNonAntigravity, DisabledMultiAgent, DisabledBusyLocalTurn, DisabledNoWorkspacePath, DisabledCreatingSession }`
  - `pub struct AcpUiEffect { pub inbox_changed: bool, pub chat_reset: bool, pub chat_tail_updated: bool, pub reload_workspace: bool, pub reload_session_id: Option<String>, pub restore_prompt: Option<String> }`
  - `ChatRow::StreamingTurn`
  - New fields on `WorkspaceState`: `pub streaming_turns: HashMap<String, StreamingTurn>`, `pub pending_permissions: HashMap<String, PendingPermissionInfo>`, `pub synthetic_sessions: HashMap<String, Session>`, `pub session_errors: HashMap<String, String>`, `pub new_session_draft: Option<NewSessionDraft>`
  - New methods on `WorkspaceState`:
    - `pub fn begin_new_session_draft(&mut self) -> Result<(), String>` (picks workspace path from `selected_project` -> `active_session` -> first project with non-empty path; sets `new_session_draft = Some(...)` while preserving `selected_session_id`, and `new_session_draft` takes display precedence in Column 3 so cancelling returns smoothly to the previous session)
    - `pub fn cancel_new_session_draft(&mut self)`
    - `pub fn mark_draft_submitting(&mut self)`
    - `pub fn is_local_turn_active(&self, session_id: &str) -> bool`
    - `pub fn has_external_running_status(&self, session: &Session) -> bool`
    - `pub fn composer_eligibility(&self) -> ComposerEligibility`
    - `pub fn effective_session_status(&self, session: &Session) -> SessionStatus` (also used by `only_active` filter & `partitioned_sessions()` so live turns & pending permissions appear in `Đang hoạt động` immediately!)
    - `pub fn pending_permissions_for_active(&self) -> Vec<&PendingPermissionInfo>` (sorted by `created_at_ms` ASC, then `id` ASC)
    - `pub fn active_streaming_turn(&self) -> Option<&StreamingTurn>`
    - `pub fn active_session_error(&self) -> Option<&str>`
    - `pub fn apply_acp_event(&mut self, event: AcpEvent, now_ms: i64) -> AcpUiEffect`
  - Update `replace_snapshot(&mut self, snapshot)`:
    - Prune `synthetic_sessions` whose `id` now appears in `snapshot.sessions`; append any remaining `synthetic_sessions` into `snapshot.sessions` (sorted desc by `updated_at_ms`) so newly created sessions never vanish on reload!
    - Preserve `streaming_turns`, `pending_permissions`, and `session_errors` across reload.

- [ ] **Step 1: Write failing unit tests in `crates/app/src/state.rs`**

Tests covering:
1. `effective_status_and_composer_eligibility_handle_local_external_and_multi_agent`
2. `acp_event_lifecycle_handles_session_created_updates_permissions_and_completion`
3. `session_create_failed_restores_prompt_and_synthetic_session_survives_replace_snapshot`

- [ ] **Step 2: Run test to verify RED failure**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app state`
Expected: FAIL with missing types/methods.

- [ ] **Step 3: Implement Stage 2A state extensions in `crates/app/src/state.rs`**

Ensure `select_session(...)` cancels `new_session_draft = None`, `TurnStarted` / `SessionCreated` clears any prior `session_errors` entry for that session, `build_chat_rows()` appends `ChatRow::StreamingTurn` when `active_streaming_turn().is_some()`, and `partitioned_sessions()` / `filtered_sessions()` use `self.effective_session_status(session)`.

- [ ] **Step 4: Verify tests, fmt, and clippy pass**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check && DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings && DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/state.rs
git commit -m "feat(app): add live ACP streaming, permission, and draft state to WorkspaceState"
```

---

### Task 6: Interactive Chat View, Streaming Bubble, Permission Card & Composer Wiring (`crates/app/src/view.rs`, `crates/app/src/main.rs`)

**Files:**
- Modify: `crates/app/src/view.rs`
- Modify: `crates/app/src/main.rs`

**Interfaces:**
- Consumes: `agent_desk_core::acp::*`, `crate::composer::*`, `crate::state::*`
- Produces:
  - Pure view helpers in `crates/app/src/view.rs`:
    - `pub fn composer_disabled_hint(eligibility: &ComposerEligibility) -> Option<&'static str>`
    - `pub fn new_session_header_subtitle(draft: &NewSessionDraft) -> String`
  - Updated `AgentDeskView::new(paths, acp, acp_rx, window, cx)`:
    - Stores `acp: Arc<AcpManager>`, `composer: Entity<ComposerView>`, `expanded_perm_args: HashSet<String>`, `_acp_pump_task: gpui::Task<()>`.
    - Starts zero-polling event pump: `cx.spawn(async move |this, cx| { loop { let (ev, rx_back) = cx.background_executor().spawn(move || (rx.recv().ok(), rx)).await; rx = rx_back; ... } })` (zero extra crates, zero busy-waiting).
  - Updated Column 2 Inbox header: adds **`+ Mới`** button calling `begin_new_session_draft()` and focusing `composer`.
  - Updated Column 3 Chat Pane:
    - Header shows draft project name + path when `new_session_draft.is_some()` (with `Hủy` button).
    - Renders `ChatRow::StreamingTurn` in `chat_list` (optimistic user bubble + live assistant/thinking/activity bubble).
    - Renders inline **Permission Card(s)** above the Composer bar whenever `pending_permissions_for_active()` is non-empty (`tool_name`, `summary`, collapsible `args_json`, **`Cho phép`** green button, **`Từ chối`** red button).
    - Renders non-blocking external-running notice strip when `has_external_running_status(sess)` is true.
    - Renders **Composer Bar** pinned at bottom (`ComposerView` + disabled hint or **`Gửi`** / **`Dừng`** action buttons).
  - Updated `crates/app/src/main.rs`:
    - Removes `#[allow(dead_code)]` on `mod composer;`.
    - Builds `(acp_manager, acp_rx)` via `AcpManager::new(AcpConfig::default_antigravity(Some(&home_dir)))`, wraps in `Arc`, registers `cx.on_app_quit({ let acp = Arc::clone(&acp); move |_| { acp.shutdown(); async {} } }).detach()`, and passes into `AgentDeskView::new`.

- [ ] **Step 1: Write failing unit tests for `composer_disabled_hint` and `new_session_header_subtitle` in `crates/app/src/view.rs`**

- [ ] **Step 2: Run test to verify RED failure**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app view::tests`
Expected: FAIL with missing helper functions.

- [ ] **Step 3: Implement interactive `AgentDeskView` and wire `AcpManager` + `on_app_quit` in `crates/app/src/main.rs`**

- Handle `AcpUiEffect` cleanly:
  - `restore_prompt` -> `self.composer.update(cx, |c, cx| c.restore_text(text, cx))`
  - `reload_workspace` -> reload `WorkspaceSnapshot` from disk + rebuild label index + `sync_inbox_list(false)`
  - `reload_session_id` -> clear cached messages for that session and reload from `transcript.jsonl` (only overwriting if reload returns messages or no error), then `sync_chat_list_reset()`
  - `chat_tail_updated` -> splice ONLY the last row (`self.chat_list.splice(last..last + 1, 1)`) so live streaming never resets scroll!
  - `inbox_changed` -> `self.sync_inbox_list(false)`
- Clear `self.state.session_errors` on manual `reload()` (`Cmd+R` / `Làm mới` button) so dismissed/resolved turn errors don't linger.
- Sync `ComposerView`'s disabled state & placeholder before rendering or on every state transition.

- [ ] **Step 4: Verify all 4 `AGENTS.md` quality gates pass**

Run:
```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
```
Expected: ALL 4 commands exit `0` with 0 errors and 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/main.rs crates/app/src/view.rs
git commit -m "feat(app): wire interactive Antigravity ACP chat, composer, and permission card"
```

---

### Task 7: End-to-End Integration Verification & Polish

**Files:**
- Modify (only if integration tests/checks reveal an edge case): `crates/core/src/acp/*.rs`, `crates/app/src/{composer,state,view,main}.rs`

- [ ] **Step 1: Add an end-to-end `core` -> `app::state` integration test in `crates/app/src/state.rs`**

Run a scripted fake `AcpStarter` through real `AcpManager` (`start_session` -> `session/new` -> `session/update` chunks -> `session/request_permission` -> `decide_permission(true)` -> `TurnCompleted`), drain every `AcpEvent` into `WorkspaceState::apply_acp_event`, and assert the resulting `WorkspaceState` transitions (synthetic session, `WaitingPermission` badge, `StreamingTurn` content, `PermissionResolved`, final cleanup + `reload_workspace` effect).

- [ ] **Step 2: Run all 4 mandatory `AGENTS.md` quality gates**

Run:
```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
```
Expected: ALL 4 commands exit `0` with 0 errors and 0 warnings.

- [ ] **Step 3: Commit (if any test/polish changes were made)**

```bash
git add crates/app/src/state.rs
git commit -m "test(app): add end-to-end AcpManager to WorkspaceState integration test"
```
