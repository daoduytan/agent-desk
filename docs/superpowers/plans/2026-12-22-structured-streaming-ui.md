# Structured Streaming UI Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Render live streaming turns as chronological, structured blocks (`Thinking` ↔ `ToolGroup` ↔ `AssistantText`) with per-tool-call upserts, live status indicators, and expandable args/output across Desktop GPUI and Mobile PWA.

**Architecture:** Extract structured tool metadata (`AcpToolUpdate`, `AcpToolStatus`) in `crates/core` for both ACP (`wire.rs`) and Codex (`codex/convert.rs`), then feed a single canonical timeline reducer (`crates/core/src/streaming.rs`) shared by `crates/server` (`LiveState`) and `crates/app` (`AgentDeskState`). Mirror the pure reducer in `web/src/lib/streamingTurn.ts` so live `/ws` deltas match `GET /api/state` / `Hello` snapshots 1-to-1, and render unified chronological cards in GPUI (`chat_view.rs`, `desktop_ux_view.rs`) and React (`StreamingTurnView.tsx`, `SessionDetail.tsx`).

**Tech Stack:** Rust 2024 workspace (`agent-desk-core`, `agent-desk-server`, `agent-desk-app` / GPUI), TypeScript 5.7, React 19, Vite 6, Node `node:test`.

**Spec:** [2026-12-22-structured-streaming-ui-design.md](../specs/2026-12-22-structured-streaming-ui-design.md)

## Global Constraints

- **Zero new dependencies** in both `Cargo.toml` and `web/package.json`.
- **Dependency boundaries (`AGENTS.md`):** `crates/core` must not depend on `gpui` or HTTP/WS crates; `crates/server` must not depend on `gpui`; `crates/app` keeps pure state/logic in `state.rs` (unit-testable without GPU).
- **Safety:** No `.unwrap()` / `.expect()` in production Rust code; use `saturating_*` arithmetic; slice strings only on valid UTF-8 char boundaries.
- **Buffer caps (verbatim from spec):** `MAX_STREAMING_TOOL_ARGS_BYTES = 16 * 1024`, `MAX_STREAMING_TOOL_OUTPUT_BYTES = 32 * 1024` (tail-preserving UTF-8-safe truncation setting `output_truncated = true`), `MAX_STREAMING_BLOCKS = 128`.
- **Backward compatibility:** All new fields on `AcpEvent::Update` and `ServerStreamingTurn` use `#[serde(default, skip_serializing_if = ...)]`; wire JSON is `camelCase` (`toolCallId`, `toolName`, `outputAppend`, `outputTruncated`, `hasUpstreamId`, `blocks`, `activity`); keep `assistantText`, `thoughtText`, and `text` populated.
- **GPUI layout safety:** All streaming containers use `min_w(px(0.0))` and one-line tool labels use `truncate()` inside `centered_chat_row` so long commands never collapse text layout.
- **Confirmed UX defaults:** Thinking auto-expands when last block and auto-collapses when followed by another block (overridable by click); ToolGroup defaults open while streaming (overridable by click); individual tool step detail drawers (args + output) default closed.
- **macOS build & sandbox (`AGENTS.md`):** Prefix `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` when `xcode-select` points to CommandLineTools; set `NotificationTimeoutSeconds` (60–120s) on `cargo` / `git` commands and retry with `BypassSandbox: true` if sandbox blocks localhost TCP or `/var/db/xcode_select_link`.
- **Frontend build:** Rebuild `web/dist/` (`cd web && npm run build`) whenever `web/src/` changes.
- **Git hygiene:** Work on a dedicated feature branch (e.g. `feat/structured-streaming-ui`) before modifying source files.

## Review Focus

1. **UI event batch coalescing dropping distinct tools (`crates/app/src/view.rs`):** Consecutive `ToolActivity` events drained in one frame (parallel `tool_call`s or `item/started` + `item/completed`) must never overwrite each other; only consecutive same-ID pure `output_append` chunks may merge. *(Pinned in Task 4.)*
2. **UTF-8 multi-byte safety on output tail truncation (`crates/core/src/streaming.rs`, `web/src/lib/streamingTurn.ts`):** Truncating >32 KiB output containing Vietnamese diacritics or 4-byte emoji must never panic or emit broken UTF-8/surrogates, and must preserve the latest tail with `output_truncated = true`. *(Pinned in Tasks 2 & 6.)*
3. **Status-only / empty-`text` tool completion updates (`crates/core/src/acp/wire.rs`, `codex/convert.rs`, `crates/server/src/live.rs`, `crates/core/src/agent_store.rs`):** ACP `tool_call_update { toolCallId, status: "completed" }` and Codex `item/completed` without title/text must still emit `AcpEvent::Update`, mark the tool completed/failed, and never wipe `session.activity` or `agent_store.tool_args`. *(Pinned in Tasks 1 & 3.)*
4. **Late `Failed` update after phase auto-completion & mid-turn disk reload dedup (`crates/core/src/streaming.rs`, `crates/app/src/state.rs`):** After `AgentMessageChunk` auto-completes a prior `Running` tool, a late `Failed` update for that `tool_call_id` must still transition it to `Failed`; and `assistant_text`/`thinking_text` must remain populated so `is_in_progress_streaming_assistant_message` keeps suppressing duplicate persisted bubbles. *(Pinned in Tasks 2 & 4.)*
5. **PWA mid-turn reconnect & legacy snapshot fallback (`web/src/lib/streamingTurn.ts`, `web/src/App.tsx`):** A client joining mid-turn with hydrated `blocks` from `Hello`/`/api/state` applying subsequent `/ws` deltas must upsert cleanly without duplicating IDs, and a legacy turn missing `blocks` must render via `resolveStreamingBlocks`. *(Pinned in Task 6.)*

---

## File Structure Map

| File | Responsibility |
| :--- | :--- |
| `crates/core/src/acp/wire.rs` | `AcpToolStatus`, `AcpToolUpdate`, extended `ParsedSessionUpdate`, structured ACP `parse_session_update`. |
| `crates/core/src/acp/manager.rs`, `mod.rs` | Re-exports; optional `tool: Option<AcpToolUpdate>` on `AcpEvent::Update`; forward `parsed.tool`. |
| `crates/core/src/codex/convert.rs` | Structured `tool` extraction for `item/started`, `outputDelta`, and new `item/completed`. |
| `crates/core/src/agent_runtime.rs`, `agent_store.rs`, `handoff.rs` | Preserve `tool` across peer routing; avoid overwriting `tool_args` with empty `text`. |
| `crates/core/src/streaming.rs`, `lib.rs` | Canonical `StreamingToolCall`, `StreamingBlock`, `StreamingTimeline`, `apply_streaming_update`, UTF-8-safe caps. |
| `crates/server/src/live.rs`, `runtime.rs`, `workflow_bridge.rs` | Extend `ServerStreamingTurn` with `activity`, `blocks`, `next_block_seq`; reduce all `AcpUpdateKind`s. |
| `crates/app/src/state.rs` | Extend `StreamingTurn` with `blocks` + `next_block_seq`; add streaming collapse/expand override state + helpers. |
| `crates/app/src/view.rs` | Safe `coalesce_acp_events` for structured tools; click toggle handlers splicing `ChatRow::StreamingTurn`. |
| `crates/app/src/chat_view.rs`, `desktop_ux_view.rs` | Chronological GPUI `render_streaming_turn` (Thinking / ToolGroup / Step Drawer / Markdown) + compact secondary pane preview. |
| `web/src/types.ts`, `web/src/lib/streamingTurn.ts`, `web/src/App.tsx` | TS wire types, pure reducer mirroring Rust, WS `case "update"` handling all kinds. |
| `web/src/components/StreamingTurnView.tsx`, `SessionDetail.tsx`, `web/src/styles.css`, `web/dist/` | PWA chronological streaming UI, auto-scroll watchKey, theme-aware styles, rebuilt bundle. |

---

### Task 1: Core Wire Types, ACP & Codex Structured Tool Parsers

**Files:**
- Modify: `crates/core/src/acp/wire.rs`
- Modify: `crates/core/src/acp/manager.rs`
- Modify: `crates/core/src/acp/mod.rs`
- Modify: `crates/core/src/codex/convert.rs`
- Modify: `crates/core/src/agent_runtime.rs`
- Modify: `crates/core/src/agent_store.rs`
- Modify: `crates/core/src/handoff.rs`
- Modify (test fixtures for new `tool: None` field): `crates/core/src/codex/manager.rs`, `crates/server/src/live.rs`, `crates/server/src/runtime.rs`, `crates/server/src/workflow_bridge.rs`, `crates/app/src/state.rs`, `crates/app/src/view.rs`

**Interfaces:**
- Consumes: existing `AcpUpdateKind`, `parse_session_update`, `map_update_notification`, `AcpEvent`.
- Produces (re-exported from `agent_desk_core::acp`):
  - `pub enum AcpToolStatus { Running, Completed, Failed }` (`#[serde(rename_all = "snake_case")]`, `Default = Running`)
  - `pub struct AcpToolUpdate { pub tool_call_id: String, pub tool_name: String, pub title: String, pub status: AcpToolStatus, pub args: String, pub output: String, pub output_append: bool }` (`#[serde(rename_all = "camelCase", default)]`)
  - `ParsedSessionUpdate { pub session_id: String, pub kind: AcpUpdateKind, pub text: String, pub tool: Option<AcpToolUpdate> }`
  - `AcpEvent::Update { session_id: String, kind: AcpUpdateKind, text: String, #[serde(default, skip_serializing_if = "Option::is_none")] tool: Option<AcpToolUpdate> }`

- [ ] **Step 1: Create feature branch and write failing unit tests in `crates/core/src/acp/wire.rs` and `crates/core/src/codex/convert.rs`**

Add tests asserting:
1. `parse_session_update_extracts_structured_acp_tool_call_and_updates` (`wire.rs`):
   - `tool_call` with `toolCallId: "tc-1"`, `title: "Read Cargo.toml"`, `kind: "read"`, `status: "in_progress"`, `rawInput: { "path": "Cargo.toml" }` → `kind == ToolActivity`, `text == "Read Cargo.toml"`, `tool == Some(AcpToolUpdate { tool_call_id: "tc-1", tool_name: "read", title: "Read Cargo.toml", status: Running, args: non-empty JSON containing "Cargo.toml", output: "", output_append: false })`.
   - `tool_call_update` with `toolCallId: "tc-1"`, `status: "completed"`, `content: [{ "type": "content", "content": { "type": "text", "text": "[workspace]" } }]` → `status == Completed`, `output == "[workspace]"`, `output_append == false`.
   - `tool_call_update` with `toolCallId: "tc-2"`, `status: "completed"` ONLY (no `title`, no `content`) → returns `Some(ParsedSessionUpdate { text: "", tool: Some(AcpToolUpdate { tool_call_id: "tc-2", status: Completed, .. }) })`.
   - `tool_call_update` with `status: "failed"` and `content: [{ "type": "diff", "path": "src/main.rs", "oldText": "a", "newText": "b" }]` → `status == Failed`, `output` contains `"src/main.rs"`.
   - `agent_message_chunk` / `agent_thought_chunk` / `status_summary` → `tool == None`.
2. `map_update_notification_extracts_structured_codex_tools_and_item_completed` (`codex/convert.rs`):
   - `item/started` (`commandExecution`, `id: "cmd-1"`, `command: "cargo test"`) → `text == "Đang chạy lệnh: cargo test"`, `tool == Some(AcpToolUpdate { tool_call_id: "cmd-1", tool_name: "run_command", title: "run_command: cargo test", status: Running, args contains "cargo test", .. })`.
   - `item/commandExecution/outputDelta` (`itemId: "cmd-1"`, `delta: "line 1\nline 2\n"`) → `text == "line 2"`, `tool` has `tool_call_id: "cmd-1"`, `tool_name: "run_command"`, `title: ""`, `output: "line 1\nline 2\n"`, `output_append: true`.
   - `item/commandExecution/outputDelta` (`itemId: "cmd-1"`, `delta: "\n"`) → still returns `Some` with `text == ""`, `output == "\n"`, `output_append == true`.
   - `item/completed` (`commandExecution`, `id: "cmd-1"`, `command: "cargo test"`, `status: "completed"`, `exitCode: 0`, `aggregatedOutput: "ok"`) → `text == ""`, `tool` has `status: Completed`, `output: "ok"`, `output_append: false`.
   - `item/completed` (`commandExecution`, `id: "cmd-2"`, `command: "cargo test"`, `status: "completed"`, `exitCode: 101`) → `tool` has `status: Failed`, `title: "run_command: cargo test (exit 101)"`.
   - `item/completed` (`agentMessage` / `reasoning` / `userMessage`) → returns `None`.
3. `acp_event_update_omits_null_tool_and_serializes_camel_case_tool` (`acp/manager.rs`):
   - `tool: None` omits `"tool"` key in JSON; `tool: Some(...)` serializes `toolCallId`, `toolName`, `outputAppend`.

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p agent-desk-core parse_session_update_extracts_structured_acp_tool_call_and_updates`
Expected: FAIL to compile (`AcpToolStatus` / `AcpToolUpdate` / `tool` field not defined).

- [ ] **Step 3: Implement `AcpToolStatus`, `AcpToolUpdate`, and updated parsers across `crates/core`**

- In `crates/core/src/acp/wire.rs`:
  - Define `AcpToolStatus` and `AcpToolUpdate`; re-export in `crates/core/src/acp/mod.rs`.
  - Add `pub tool: Option<AcpToolUpdate>` to `ParsedSessionUpdate`.
  - Implement structured extraction inside `parse_session_update` for `ToolActivity`: extract `toolCallId`/`callId`/`id`, `toolName`/`name`/`kind` (ignore `"other"`), `status` mapping, `rawInput`/`arguments`/`input` capped at `16 * 1024` UTF-8 bytes, derived `title` fallback from `rawInput` (`command`/`CommandLine`/`path`/`Path`/`query`), `delta` (`output_append = true`) vs `rawOutput` / `content` (`text`, nested `content.text`, `diff` summary, array joined by `"\n"`), avoid duplicating fallback content as both `title` and `output`, and allow empty `text` when `!tool_call_id.is_empty()`.
- In `crates/core/src/acp/manager.rs`:
  - Add `#[serde(default, skip_serializing_if = "Option::is_none")] tool: Option<AcpToolUpdate>` to `AcpEvent::Update`; forward `tool: parsed.tool` in `handle_server_notification`.
- In `crates/core/src/codex/convert.rs`:
  - Populate `tool: Some(AcpToolUpdate)` in `item/started` (all 5 item types), `item/commandExecution/outputDelta`, `item/fileChange/outputDelta`, and add `"item/completed"` arm for tool item types (`commandExecution`, `fileChange`, `mcpToolCall`, `webSearch`, `plan`).
- In `crates/core/src/agent_runtime.rs`, `crates/core/src/agent_store.rs`, `crates/core/src/handoff.rs`:
  - Forward `tool` in `agent_runtime.rs` peer-route rewrite.
  - In `agent_store.rs` and `handoff.rs`, match `..` on `AcpEvent::Update` and guard `if !text.is_empty()` before overwriting `assistant.tool_args`.
- Update existing workspace structs/tests constructing `AcpEvent::Update` with `tool: None` so the entire workspace compiles cleanly.

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test --workspace --no-fail-fast`
Expected: PASS across `agent-desk-core`, `agent-desk-server`, `agent-desk-app`.

- [ ] **Step 5: Commit**

```bash
git add crates/core crates/server crates/app
git commit -m "feat(core): extract structured tool metadata for ACP and Codex streaming updates"
```

---

### Task 2: Shared Streaming Timeline Model & Pure Reducer (`crates/core/src/streaming.rs`)

**Files:**
- Create: `crates/core/src/streaming.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: `crate::acp::{AcpToolStatus, AcpToolUpdate, AcpUpdateKind}`.
- Produces (exported at `agent_desk_core::streaming`):
  - `pub const MAX_STREAMING_TOOL_ARGS_BYTES: usize = 16 * 1024;`
  - `pub const MAX_STREAMING_TOOL_OUTPUT_BYTES: usize = 32 * 1024;`
  - `pub const MAX_STREAMING_BLOCKS: usize = 128;`
  - `pub struct StreamingToolCall { pub id: String, pub has_upstream_id: bool, pub tool_name: String, pub title: String, pub status: AcpToolStatus, pub args: String, pub output: String, pub output_truncated: bool }` (`#[serde(rename_all = "camelCase")]`)
  - `pub enum StreamingBlock { Thinking { id: String, text: String }, AssistantText { id: String, text: String }, ToolGroup { id: String, calls: Vec<StreamingToolCall> } }` (`#[serde(tag = "kind", rename_all = "camelCase")]`)
  - `pub fn truncate_head_utf8(input: &str, max_bytes: usize) -> (String, bool)`
  - `pub fn truncate_tail_utf8(input: &str, max_bytes: usize) -> (String, bool)`
  - `pub fn apply_streaming_update(blocks: &mut Vec<StreamingBlock>, next_seq: &mut u64, kind: AcpUpdateKind, text: &str, tool: Option<&AcpToolUpdate>)`
  - `pub fn streaming_tool_group_badges(calls: &[StreamingToolCall]) -> Vec<(String, usize)>` (top 4 counts by `tool_name` fallback `"tool"`, deterministic insertion order)

- [ ] **Step 1: Write failing unit tests in `crates/core/src/streaming.rs`**

Add `#[cfg(test)] mod tests` asserting:
1. `interleaved_thinking_text_tools_preserves_chronological_order_and_auto_completes`:
   - `AgentThoughtChunk("step 1")` → `ToolActivity(id="t1", Running)` → `ToolActivity(id="t2", Running)` → `ToolActivity(id="t1", output_append="ok\n")` → `AgentMessageChunk("Found it.")` → `AgentThoughtChunk("step 2")`.
   - Produces 4 blocks: `[Thinking("step 1"), ToolGroup([t1 Completed output="ok\n", t2 Completed]), AssistantText("Found it."), Thinking("step 2")]`.
2. `late_failed_update_overrides_auto_completed_tool_by_id`:
   - After `AgentMessageChunk` auto-completed `t1`, a subsequent `ToolActivity(id="t1", status=Failed, output="exit 1")` updates `t1` inside the earlier `ToolGroup` to `Failed` with `output == "exit 1"` without adding a duplicate block.
3. `output_append_does_not_clobber_rich_title_and_truncates_utf8_tail_safely`:
   - Start `cmd-1` with `title: "run_command: cargo test"`, then send `output_append: true` with `title: ""` and >`MAX_STREAMING_TOOL_OUTPUT_BYTES` repeated `"Tiếng Việt 🚀\n"`.
   - Asserts `title` stays `"run_command: cargo test"`, `output.len() <= MAX_STREAMING_TOOL_OUTPUT_BYTES`, `output_truncated == true`, `output` ends with `"Tiếng Việt 🚀\n"`, and `std::str::from_utf8(output.as_bytes()).is_ok()`.
4. `anonymous_tool_fallback_dedupes_same_title_and_completes_previous_spinner`:
   - `ToolActivity(tool=None, "Read a.rs")` → `ToolActivity(tool=None, "Read a.rs")` → `ToolActivity(tool=None, "Read b.rs")` → single `ToolGroup` with 2 calls: `Read a.rs` (`Completed`, `has_upstream_id: false`) and `Read b.rs` (`Running`, `has_upstream_id: false`).
5. `other_summary_does_not_create_block_and_max_blocks_is_bounded`:
   - `OtherSummary("Working...")` leaves `blocks` empty.
   - Alternating >`MAX_STREAMING_BLOCKS + 10` blocks keeps `blocks.len() <= MAX_STREAMING_BLOCKS`.
6. `streaming_block_serializes_with_camel_case_kind_tag`:
   - Verify JSON shape `{ "kind": "thinking", "id": ..., "text": ... }`, `{ "kind": "toolGroup", "id": ..., "calls": [...] }`, `{ "kind": "assistantText", "id": ..., "text": ... }`.

- [ ] **Step 2: Run test to verify RED**

Run: `cargo test -p agent-desk-core streaming::tests`
Expected: FAIL (`streaming` module not yet implemented).

- [ ] **Step 3: Implement `crates/core/src/streaming.rs` and export `pub mod streaming;` in `crates/core/src/lib.rs`**

Implement all types, UTF-8-safe head/tail truncation helpers (`floor_char_boundary` / `ceil_char_boundary` loop), `apply_streaming_update` following Spec §5.1.4 verbatim (including `finalize_prior_running_tools`, reverse-scan ID upsert, anonymous fallback dedupe, and `MAX_STREAMING_BLOCKS` bound), and `streaming_tool_group_badges`.

- [ ] **Step 4: Run test to verify GREEN**

Run: `cargo test -p agent-desk-core streaming::tests`
Expected: PASS (all 6 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/streaming.rs crates/core/src/lib.rs
git commit -m "feat(core): add shared structured streaming timeline reducer"
```

---

### Task 3: Embedded Server Live State & WebSocket Sync (`crates/server/src/live.rs`)

**Files:**
- Modify: `crates/server/src/live.rs`

**Interfaces:**
- Consumes: `agent_desk_core::streaming::{StreamingBlock, apply_streaming_update}`, `agent_desk_core::acp::{AcpEvent, AcpToolUpdate, AcpUpdateKind}`.
- Produces:
  - Extended `ServerStreamingTurn` with `activity: String` (`skip_serializing_if = "String::is_empty"`), `blocks: Vec<StreamingBlock>` (`skip_serializing_if = "Vec::is_empty"`), `#[serde(skip)] next_block_seq: u64`, `#[serde(skip)] pending_assistant_break: bool`, `#[serde(skip)] pending_thought_break: bool`.

- [ ] **Step 1: Write failing unit tests in `crates/server/src/live.rs`**

Add tests asserting:
1. `live_state_populates_structured_streaming_blocks_and_preserves_activity_on_empty_completion`:
   - Feed `TurnStarted`, `AgentThoughtChunk("plan")`, `ToolActivity(id="c1", title="run_command: ls", text="Đang chạy lệnh: ls", status=Running)`, `ToolActivity(id="c1", text="file.rs", output="file.rs\n", output_append=true)`, `ToolActivity(id="c1", text="", status=Completed)`, `AgentMessageChunk("Done")`.
   - Assert `turn.blocks` has `[Thinking("plan"), ToolGroup([c1 Completed output="file.rs\n"]), AssistantText("Done")]`.
   - Assert `turn.activity` is NOT overwritten with `""` by the status-only `Completed` update.
   - Assert `WsServerMessage::Hello` JSON contains `streamingTurns[0].blocks` with `kind: "toolGroup"` and `calls[0].status == "completed"`.
2. `live_state_tool_activity_creates_minimal_turn_when_no_prior_chunks`:
   - Feed `ToolActivity` directly for a session without `TurnStarted`; assert `streaming_turns` creates a minimal turn containing the `ToolGroup` block.
3. `live_state_turn_completed_still_records_last_completed_output`:
   - After interleaved `AgentMessageChunk("Part 1")` → `ToolActivity` → `AgentMessageChunk("Part 2")` → `TurnCompleted`, assert `turn.assistant_text` had paragraph separation (`"Part 1\n\nPart 2"`) and `last_completed_outputs` contains it.

- [ ] **Step 2: Run test to verify RED**

Run: `cargo test -p agent-desk-server live_state_populates_structured_streaming_blocks`
Expected: FAIL (`blocks` / `activity` missing on `ServerStreamingTurn`).

- [ ] **Step 3: Implement `ServerStreamingTurn` & `LiveState::apply_acp_event` updates in `crates/server/src/live.rs`**

- Add `activity`, `blocks`, `next_block_seq`, `pending_assistant_break`, `pending_thought_break` to `ServerStreamingTurn`.
- In `LiveState::apply_acp_event` (`AcpEvent::Update { session_id, kind, text, tool }`):
  - Ensure a turn exists via `streaming_turn_or_minimal(session_id, now_ms)` for `AgentMessageChunk`, `AgentThoughtChunk`, and `ToolActivity` (and update existing turn for `OtherSummary`).
  - Maintain `assistant_text` / `thought_text` with `\n\n` breaks across `ToolActivity` boundaries.
  - Call `apply_streaming_update(&mut turn.blocks, &mut turn.next_block_seq, *kind, text, tool.as_ref())`.
  - Update `turn.activity` and `synth.activity` only when `clean_session_summary(text)` is non-empty.

- [ ] **Step 4: Run test to verify GREEN**

Run: `cargo test -p agent-desk-server`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/server/src/live.rs
git commit -m "feat(server): track structured streaming blocks in LiveState and Hello snapshots"
```

---

### Task 4: Desktop GPUI Pure State, Event Coalescing & Toggle Handlers

**Files:**
- Modify: `crates/app/src/state.rs`
- Modify: `crates/app/src/view.rs`

**Interfaces:**
- Consumes: `agent_desk_core::streaming::{StreamingBlock, StreamingToolCall, apply_streaming_update}`.
- Produces:
  - `StreamingTurn` gains `pub blocks: Vec<StreamingBlock>` and `pub next_block_seq: u64`.
  - Pure methods on `AgentDeskState`:
    - `pub fn is_streaming_thinking_expanded(&self, session_id: &str, block_id: &str, is_last_block: bool) -> bool`
    - `pub fn toggle_streaming_thinking(&mut self, session_id: &str, block_id: &str, is_last_block: bool)`
    - `pub fn is_streaming_tool_group_expanded(&self, session_id: &str, block_id: &str) -> bool`
    - `pub fn toggle_streaming_tool_group(&mut self, session_id: &str, block_id: &str)`
    - `pub fn is_streaming_tool_step_expanded(&self, session_id: &str, call_id: &str) -> bool`
    - `pub fn toggle_streaming_tool_step(&mut self, session_id: &str, call_id: &str)`
    - `pub fn clear_streaming_ui_overrides(&mut self, session_id: &str)`
  - View click handlers on `AgentDeskView` (`crates/app/src/view.rs`):
    - `pub(crate) fn handle_toggle_streaming_thinking(&mut self, session_id: String, block_id: String, is_last_block: bool, cx: &mut Context<Self>)`
    - `pub(crate) fn handle_toggle_streaming_tool_group(&mut self, session_id: String, block_id: String, cx: &mut Context<Self>)`
    - `pub(crate) fn handle_toggle_streaming_tool_step(&mut self, session_id: String, call_id: String, cx: &mut Context<Self>)`

- [ ] **Step 1: Write failing unit tests in `crates/app/src/state.rs` and `crates/app/src/view.rs`**

Add tests asserting:
1. `streaming_turn_builds_chronological_blocks_and_auto_collapse_overrides` (`state.rs`):
   - Apply `TurnStarted` → `AgentThoughtChunk("a")` → verify `is_streaming_thinking_expanded(sid, think_id, true) == true`.
   - Apply `ToolActivity(id="t1", Running)` → `think_id` is no longer last block → `is_streaming_thinking_expanded(sid, think_id, false) == false`.
   - Call `toggle_streaming_thinking(sid, think_id, false)` → now `true`; apply more chunks (`AgentMessageChunk("hi")`) → override remains `true`.
   - Verify `is_streaming_tool_group_expanded(sid, group_id) == true` by default; `toggle_streaming_tool_group` flips it to `false`.
   - Verify `is_streaming_tool_step_expanded(sid, "t1") == false` by default; `toggle_streaming_tool_step` flips it to `true`.
   - Verify `assistant_text` and `thinking_text` stay populated so `is_in_progress_streaming_assistant_message` still suppresses a trailing persisted assistant message overlapping them.
   - Apply `TurnCompleted` → overrides for `sid` are cleared (while another session's overrides remain untouched).
2. `coalesce_acp_events_preserves_distinct_tools_and_merges_same_id_output_deltas` (`view.rs`):
   - Input batch: `[ToolActivity(id="t1", Running, title="cmd 1"), ToolActivity(id="t1", Running, output="a\n", output_append=true), ToolActivity(id="t1", Running, output="b\n", output_append=true), ToolActivity(id="t1", Completed), ToolActivity(id="t2", Running, title="cmd 2")]`.
   - Assert output preserves `t1` start, merges the two `output_append` deltas into `"a\nb\n"`, preserves `t1` `Completed`, and preserves `t2` start (4 events, never collapsing `t1` + `t2` or dropping `Completed`).
   - Also verify two consecutive `ToolActivity` with `tool: None` and DIFFERENT `text` are NOT collapsed into one.

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p agent-desk-app streaming_turn_builds_chronological_blocks_and_auto_collapse_overrides`
Expected: FAIL (methods/fields not defined).

- [ ] **Step 3: Implement state updates (`state.rs`) and coalescing/toggle handlers (`view.rs`)**

- In `crates/app/src/state.rs`:
  - Add `blocks: Vec<StreamingBlock>` and `next_block_seq: u64` to `StreamingTurn`.
  - Add `streaming_thinking_overrides: HashMap<String, bool>`, `streaming_tool_group_overrides: HashMap<String, bool>`, `streaming_tool_step_expanded: HashSet<String>` (keyed as `format!("{session_id}\0{item_id}")`) to `AgentDeskState` and implement the 7 helper methods.
  - Call `clear_streaming_ui_overrides(&session_id)` on `SessionCreated`, `TurnStarted`, `TurnCompleted`, and clear all on `ProcessExited`.
  - In `apply_acp_event` (`AcpEvent::Update`), invoke `apply_streaming_update(&mut turn.blocks, &mut turn.next_block_seq, kind, &text, tool.as_ref())` and only overwrite `turn.activity` when `!text.trim().is_empty()`.
- In `crates/app/src/view.rs`:
  - Update `coalesce_acp_events`: only coalesce `AgentMessageChunk` / `AgentThoughtChunk` when both have `tool.is_none()`, and only coalesce `ToolActivity` when both have `tool: Some(t)` with identical non-empty `tool_call_id`, both `output_append == true`, same `status`, and empty incoming `title`/`args` (appending `output` and updating `text` if non-empty); otherwise push separately.
  - Add the 3 `handle_toggle_streaming_*` methods calling the state toggle + `self.flush_streaming_tail_now(cx)`.

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p agent-desk-app`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/state.rs crates/app/src/view.rs
git commit -m "feat(app): track structured streaming blocks, UI overrides, and safe tool coalescing"
```

---

### Task 5: Desktop GPUI Chat Stream & Secondary Split Pane Rendering

**Files:**
- Modify: `crates/app/src/chat_view.rs`
- Modify: `crates/app/src/desktop_ux_view.rs`

**Interfaces:**
- Consumes: `StreamingTurn.blocks`, `AgentDeskState::is_streaming_*`, `AgentDeskView::handle_toggle_streaming_*`, `agent_desk_core::streaming::streaming_tool_group_badges`, `crate::ui_kit::{status_spinner, StatusSpinnerTone}`, `crate::icons::{IconName, icon}`, `crate::markdown::render_markdown`.
- Produces: Pure formatting helpers (`streaming_tool_group_header_label`, `streaming_thinking_header_label`) + updated `render_streaming_turn` and `render_secondary_session_split_pane`.

- [ ] **Step 1: Write failing unit tests for pure streaming label/visibility helpers in `crates/app/src/chat_view.rs`**

Add tests asserting:
1. `streaming_tool_group_header_label_formats_running_and_completed_counts`:
   - 1 running of 1 → `"Running 1 tool..."`
   - 2 completed + 1 running of 3 → `"Running tools (2/3)"`
   - 1 completed of 1 → `"Ran 1 tool step"`
   - 3 completed/failed of 3 → `"Ran 3 tool steps"`
2. `streaming_thinking_header_label_formats_active_expanded_and_collapsed_preview`:
   - `(is_last=true, expanded=true)` → `"Thinking..."`
   - `(is_last=false, expanded=true)` → `"Thinking"`
   - `(expanded=false, text="Inspecting Cargo.toml")` → `"Thinking — Inspecting Cargo.toml"`
3. `should_show_streaming_header_activity_hides_when_tool_running`:
   - Returns `false` if `activity` is blank OR any `StreamingToolCall` in `blocks` has `status == Running`; returns `true` when `activity` is non-empty and no tool is currently `Running`.

- [ ] **Step 2: Run test to verify RED**

Run: `cargo test -p agent-desk-app streaming_tool_group_header_label_formats_running_and_completed_counts`
Expected: FAIL (helpers not defined).

- [ ] **Step 3: Implement chronological GPUI rendering in `chat_view.rs` and `desktop_ux_view.rs`**

- In `crates/app/src/chat_view.rs`:
  - Add pure helpers `streaming_tool_group_header_label`, `streaming_thinking_header_label`, `should_show_streaming_header_activity`.
  - Refactor `render_streaming_turn` per Spec §5.3.2:
    - Keep `user_bubble` unchanged.
    - Header row: `"Assistant"` + `Running` pill + small `status_spinner` (`12px`), plus `streaming_activity_chip` only when `should_show_streaming_header_activity(&turn.activity, &turn.blocks)` is true.
    - Iterate `turn.blocks.iter().enumerate()`:
      - `Thinking`: clickable card matching `render_message_thinking` (`bg_deep`, `border_hairline`, `rounded(7.0)`), spinner when `is_last && expanded`, scrollable content `max_h(px(180.0))` when expanded, preview line when collapsed.
      - `ToolGroup`: card matching `render_tool_group_row` (`bg_card`, `border_hairline`, `rounded(8.0)`), clickable header with chevron + status icon (`status_spinner` / `AlertTriangle` / `Terminal`) + label + up to 4 badges; when expanded, render each `StreamingToolCall` row with `12px` status icon (`status_spinner` / `CheckCircle` / `XCircle`), `min_w(px(0.0)).truncate()` monospace title, optional chevron when `!call.args.is_empty() || !call.output.is_empty()`, and expandable detail box (`Arguments` `max_h(140px)`, `Output` `max_h(220px)` + truncation note if `call.output_truncated`).
      - `AssistantText`: `render_markdown(text, &format!("stream-md-{id}"), p, p.text_primary)`.
    - When `turn.blocks.is_empty()`: render `"Thinking..."` muted placeholder.
- In `crates/app/src/desktop_ux_view.rs`:
  - Replace the flat streaming card in `render_secondary_session_split_pane` with a compact read-only loop over `turn.blocks` (Thinking preview line or short active snippet, ToolGroup compact step list with status icons + truncated title, Markdown `AssistantText`, fallback `"Thinking..."`).

- [ ] **Step 4: Run tests & check compile/clippy to verify GREEN**

Run: `cargo test -p agent-desk-app && cargo clippy -p agent-desk-app --all-targets -- -D warnings`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/chat_view.rs crates/app/src/desktop_ux_view.rs
git commit -m "feat(app): render structured chronological streaming blocks in GPUI chat and split panes"
```

---

### Task 6: Mobile PWA Types, Pure Reducer & WebSocket Sync

**Files:**
- Modify: `web/src/types.ts`
- Create: `web/src/lib/streamingTurn.ts`
- Modify: `web/src/App.tsx`
- Create: `web/tests/streamingTurn.test.ts`

**Interfaces:**
- Consumes: Server JSON wire shapes from Tasks 1–3 (`ServerStreamingTurn.blocks`, `AcpEvent` `"update"` with `tool?: AcpToolUpdate`).
- Produces:
  - Types in `web/src/types.ts`: `AcpToolStatus`, `AcpToolUpdate`, `StreamingToolCall`, `StreamingBlock`; extended `ServerStreamingTurn` (`activity?: string; blocks?: StreamingBlock[]`) and `AcpEvent` (`tool?: AcpToolUpdate`).
  - Functions in `web/src/lib/streamingTurn.ts`:
    - `export const MAX_STREAMING_TOOL_ARGS_CHARS = 16 * 1024;`
    - `export const MAX_STREAMING_TOOL_OUTPUT_CHARS = 32 * 1024;`
    - `export const MAX_STREAMING_BLOCKS = 128;`
    - `export function resolveStreamingBlocks(turn: ServerStreamingTurn): StreamingBlock[]`
    - `export function applyStreamingUpdateToTurn(turn: ServerStreamingTurn, update: { kind: AcpUpdateKind; text: string; tool?: AcpToolUpdate }): ServerStreamingTurn`
    - `export function streamingToolGroupBadges(calls: readonly StreamingToolCall[]): Array<[string, number]>`
    - `export function streamingTurnWatchKey(turn: ServerStreamingTurn | null): string`

- [ ] **Step 1: Write failing unit tests in `web/tests/streamingTurn.test.ts`**

Add `node:test` tests asserting:
1. `applyStreamingUpdateToTurn builds interleaved chronological blocks and auto-completes prior running tools`:
   - `agentThoughtChunk` → `toolActivity(tc-1, running)` → `toolActivity(tc-1, outputAppend)` → `agentMessageChunk` → `toolActivity(tc-1, failed late)`.
   - Asserts block sequence `[thinking, toolGroup, assistantText]`, `tc-1` transitions `running → completed → failed` without duplicating, and `assistantText`/`thoughtText` stay populated.
2. `applyStreamingUpdateToTurn preserves hydrated blocks from server Hello snapshot without ID collisions`:
   - Start from a server-hydrated turn containing `blocks: [{ kind: "toolGroup", id: "tools-1", calls: [{ id: "tc-1", hasUpstreamId: true, title: "run_command: npm test", status: "running" }] }]`, apply `/ws` `outputAppend` + `completed` + `agentMessageChunk`.
   - Asserts `tc-1` is updated in place and next synthetic block ID never collides with `"tools-1"`.
3. `applyStreamingUpdateToTurn truncates long emoji/Vietnamese output tail cleanly and caps block count`:
   - Feed >32 KiB of `"Tiếng Việt 🚀\n"`, assert `outputTruncated === true`, valid tail, no lone UTF-16 surrogates.
4. `applyStreamingUpdateToTurn handles anonymous tool fallback and empty-text status completion`:
   - Anonymous tools dedupe identical consecutive titles and auto-complete previous anonymous spinner; empty-text completion does not erase `turn.activity`.
5. `resolveStreamingBlocks synthesizes fallback blocks for legacy turns missing blocks`:
   - Turn with `{ thoughtText: "hmm", assistantText: "hi" }` and `blocks: undefined` returns `[thinking("hmm"), assistantText("hi")]`.

- [ ] **Step 2: Run test to verify RED**

Run: `node --test web/tests/streamingTurn.test.ts`
Expected: FAIL (cannot find module `../src/lib/streamingTurn.ts`).

- [ ] **Step 3: Implement `web/src/types.ts`, `web/src/lib/streamingTurn.ts`, and wire `web/src/App.tsx`**

- Add the new types and optional fields in `web/src/types.ts`.
- Implement `web/src/lib/streamingTurn.ts` mirroring `crates/core/src/streaming.rs` rule-for-rule (compute next sequence past any existing numeric suffix in hydrated `blocks` so IDs never collide after reconnect; avoid splitting UTF-16 surrogate pairs on tail truncation).
- In `web/src/App.tsx`:
  - Update `case "update"` to handle all `kind`s via `applyStreamingUpdateToTurn` (passing `{ kind, text, tool: event.data.tool }`) and creating a minimal turn when needed.

- [ ] **Step 4: Run tests & typecheck to verify GREEN**

Run: `node --test web/tests/streamingTurn.test.ts && npm --prefix web run typecheck`
Expected: PASS with 0 TS errors.

- [ ] **Step 5: Commit**

```bash
git add web/src/types.ts web/src/lib/streamingTurn.ts web/src/App.tsx web/tests/streamingTurn.test.ts
git commit -m "feat(web): add structured streaming turn reducer and WS tool update sync"
```

---

### Task 7: Mobile PWA `StreamingTurnView`, Styles, Bundle Rebuild & Full Gate

**Files:**
- Create: `web/src/components/StreamingTurnView.tsx`
- Modify: `web/src/components/SessionDetail.tsx`
- Modify: `web/src/styles.css`
- Rebuild: `web/dist/` (via `npm run build`)

**Interfaces:**
- Consumes: `ServerStreamingTurn`, `StreamingBlock`, `StreamingToolCall`, `resolveStreamingBlocks`, `streamingToolGroupBadges`, `streamingTurnWatchKey`, `StatusSpinner`, `MarkdownContent`.
- Produces: `export function StreamingTurnView({ turn }: { turn: ServerStreamingTurn }): JSX.Element`.

- [ ] **Step 1: Implement `web/src/components/StreamingTurnView.tsx` and wire into `SessionDetail.tsx`**

- Build `StreamingTurnView`:
  - Reset local override maps (`thinkingOverrides`, `groupOverrides`, `stepExpanded`) when `${turn.sessionId}:${turn.startedAt}` changes.
  - Header: `"Agent đang phản hồi"` + streaming dots (and subtle `turn.activity` chip when non-empty and no tool in `blocks` is currently `running`).
  - Loop over `blocks = resolveStreamingBlocks(turn)`:
    - `thinking`: expanded by default iff `idx === blocks.length - 1` (unless overridden in `thinkingOverrides`); clickable summary header showing `"Đang suy nghĩ..."` (active) / `"Suy nghĩ"` (past expanded) / `"Suy nghĩ — <preview>"` (collapsed).
    - `toolGroup`: open by default (unless overridden in `groupOverrides`); header with running/completed label + `streamingToolGroupBadges`; step list where each `StreamingToolCall` shows `<StatusSpinner status="running" size="sm" />` (running) / check badge (completed) / error badge (failed), truncated monospace title, and clickable drawer (closed by default) displaying `Arguments` and `Output` (with truncation note if `outputTruncated`).
    - `assistantText`: `<MarkdownContent content={block.text} />`.
  - Empty `blocks`: subtle `"Đang suy nghĩ..."` placeholder (or `turn.activity`).
- Update `web/src/components/SessionDetail.tsx`:
  - Replace the legacy streaming assistant bubble with `<StreamingTurnView turn={streamingTurn} />`.
  - Update auto-scroll `useEffect` dependencies and `ScrollToBottomButton` `watchKey` to use `streamingTurnWatchKey(streamingTurn)` so new tool steps / output deltas keep the chat pinned when near bottom.
- Add light/dark theme-compatible styles in `web/src/styles.css` (`.streaming-blocks`, `.streaming-thinking`, `.streaming-tool-group`, `.streaming-tool-step`, `.streaming-tool-detail`, `.streaming-activity-chip`).

- [ ] **Step 2: Run web tests, typecheck, and production build**

Run: `node --test web/tests/*.test.ts && npm --prefix web run typecheck && npm --prefix web run build`
Expected: All Node tests PASS, 0 TS errors, `web/dist/` rebuilt cleanly.

- [ ] **Step 3: Run full Rust verification gate (`AGENTS.md`)**

Run (with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if needed):
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
Expected: 0 errors, 0 warnings, all workspace tests PASS, binary builds cleanly.

- [ ] **Step 4: Commit**

```bash
git add web/src/components/StreamingTurnView.tsx web/src/components/SessionDetail.tsx web/src/styles.css web/dist
git commit -m "feat(web): render structured chronological streaming UI in Mobile PWA"
```

---

## Verification Checklist (Before Merging)

- [ ] Every spec requirement in `docs/superpowers/specs/2026-12-22-structured-streaming-ui-design.md` has passing tests.
- [ ] All 5 `Review Focus` failure modes have explicit regression tests passing.
- [ ] `web/dist/` matches `web/src/` cleanly with no untracked temporary files.
- [ ] `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo build --bin agent-desk` all pass with 0 warnings.
