# Session Context Usage Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a hybrid `SessionContextUsage` model in `agent-desk-core` that estimates context tokens locally from `ChatMessage` for every session (Phase 1), surfaces a compact badge with breakdown on Desktop and via `Session` JSON serialization, and wires exact per-session usage from Cline and Codex (Phase 2).

**Architecture:** All domain types, zero-dependency estimation heuristics, model context-window lookups, and backend usage parsers live in `crates/core` (no `gpui`/HTTP deps). `Session` gains an optional `context_usage` field (`#[serde(default, skip_serializing_if = "Option::is_none")]`) so `agent-desk-server` exposes `contextUsage` automatically without breaking old payloads. `crates/app` computes the display model in pure Rust (`state.rs` / `top_bar.rs`) and renders a compact pill with hover/click breakdown in the session header.

**Tech Stack:** Rust (Edition 2024), Cargo Workspace, `serde`/`serde_json`, GPUI (`crates/app`), existing `agent-desk-core` quota/codex modules.

**Spec:** [2026-12-24-session-context-usage-design.md](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/docs/superpowers/specs/2026-12-24-session-context-usage-design.md)

## Global Constraints

- Follow dependency boundaries from `AGENTS.md`: `crates/core` MUST NOT depend on `gpui`, `axum`, or `hyper`.
- No new heavy tokenizer dependencies (such as `tiktoken-rs`) in Phase 1.
- Never silently mix `Exact` and `Estimated` values; `Estimated` MUST render with a `~` prefix.
- Use saturating arithmetic (`saturating_add`) for all token counters.
- Avoid `unwrap()`/`expect()` in production code (allowed inside `#[cfg(test)]`).
- Before finishing each phase, run: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo build --bin agent-desk`.
- Never modify `../agent-manager` or external CLI user data.

## Review Focus

- **Empty session / whitespace-only messages:** `estimate_session_context_usage(&[], "")` should return `total_tokens: 0`, `source: Estimated`, `context_window_limit: None`, and UI should hide or render cleanly without dividing by zero.
- **Mixed ASCII code + Vietnamese/CJK Unicode:** Non-ASCII characters consume more tokens per char than ASCII; estimator must avoid severely undercounting Vietnamese prompts.
- **Unknown model name:** `lookup_model_context_window("future-model-x")` must return `None`, and badge formatting must omit `/ <limit>` and `%` rather than inventing a limit.
- **Backward-compatible `Session` JSON:** Existing JSON snapshots without `contextUsage` must deserialize with `context_usage: None`, and `None` must be omitted during serialization.
- **Cline history missing/subagent/zero-usage records:** Subagent records and records without a valid session ID or `usage` block must be skipped cleanly without panicking or emitting misleading `Exact` zeros.

---

### Task 1: Core `SessionContextUsage` schema, estimator, window lookup & formatter

**Files:**
- Create: `crates/core/src/context_usage.rs`
- Modify: `crates/core/src/lib.rs` (add `pub mod context_usage;`)

**Interfaces:**
- Consumes: `crate::models::ChatMessage`
- Produces:
  - `ContextUsageSource::{Exact, Estimated}` (default `Estimated`, `#[serde(rename_all = "snake_case")]`)
  - `SessionContextUsage` (`#[serde(rename_all = "camelCase", default)]`) with fields `source`, `input_tokens`, `output_tokens`, `reasoning_tokens`, `cache_read_tokens`, `total_tokens`, `context_window_limit: Option<u64>`, `model: Option<String>`, `updated_at_ms: Option<i64>`
  - `pub fn estimate_text_tokens(text: &str) -> u64`
  - `pub fn estimate_session_context_usage(messages: &[ChatMessage], model: &str) -> SessionContextUsage`
  - `pub fn lookup_model_context_window(model: &str) -> Option<u64>`
  - `pub fn format_token_count(tokens: u64) -> String`
  - `pub fn format_context_usage_badge(usage: &SessionContextUsage) -> String`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/context_usage.rs`**

Add `#[cfg(test)] mod tests` covering:
- `empty_messages_return_zero_estimated_usage`
- `estimate_text_tokens_counts_unicode_denser_than_ascii` (verify Vietnamese string produces >= token estimate of equal-length ASCII string)
- `estimate_session_context_usage_buckets_roles_thinking_tools_and_attachments` (`user`/`system`/`tool` -> `input_tokens`, `assistant` `content` -> `output_tokens`, `thinking` -> `reasoning_tokens`, `tool_name`/`tool_args` included in `input_tokens`, image attachment adds fixed small cost rather than base64)
- `lookup_model_context_window_matches_common_families_and_returns_none_for_unknown` (`claude-sonnet-4` -> `Some(200_000)`, `gemini-2.5-pro` -> `Some(1_000_000)`, `unknown-model` -> `None`)
- `format_context_usage_badge_marks_estimated_and_hides_missing_limit` (`Estimated` -> starts with `~`; `Exact` -> no `~`; `None` limit -> omits `/`)
- `context_usage_serde_uses_camel_case_and_snake_case_source`

- [ ] **Step 2: Export `pub mod context_usage;` in `crates/core/src/lib.rs` and run tests to verify failure**

Run: `cargo test -p agent-desk-core context_usage`
Expected: FAIL (missing functions/types).

- [ ] **Step 3: Implement types and pure functions in `crates/core/src/context_usage.rs`**

Implementation rules:
- `estimate_text_tokens(text)`: count ASCII chars at ~4 chars/token (`div_ceil(4)`) and non-ASCII chars at ~2 chars/token (`div_ceil(2)`), using `saturating_add`. Empty/whitespace-only returns `0`.
- `estimate_session_context_usage`: iterate `messages`, skip nothing except keep `is_branch_context` accounted for as `input_tokens`; add `tool_name` + `tool_args` to `input_tokens`, `thinking` to `reasoning_tokens`, attachment filenames to `input_tokens` (plus fixed `256` tokens for `is_image` attachments). Compute `total_tokens = input + output + reasoning` via `saturating_add`. Populate `context_window_limit = lookup_model_context_window(model)`.
- `lookup_model_context_window`: case-insensitive substring matching for known families (`claude` -> `200_000`, `gemini` -> `1_000_000`, `gpt-4.1` -> `1_000_000`, `gpt-5` / `codex` -> `400_000`, `o1` / `o3` / `o4` -> `200_000`, else `None`).
- `format_token_count`: `< 1000` -> raw number, `< 1_000_000` -> `format!("{:.1}k", ...)` (stripping trailing `.0` if clean), `>= 1_000_000` -> `format!("{:.1}M", ...)`.
- `format_context_usage_badge`: prefix `~` when `source == Estimated`; append ` / <limit>` only when `context_window_limit` is `Some(limit)`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p agent-desk-core context_usage`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/context_usage.rs crates/core/src/lib.rs
git commit -m "feat(core): add SessionContextUsage model and local estimator"
```

---

### Task 2: Attach optional `context_usage` to `Session`

**Files:**
- Modify: `crates/core/src/models.rs` (`Session` struct + unit tests)

**Interfaces:**
- Consumes: `crate::context_usage::SessionContextUsage`
- Produces: `Session::context_usage: Option<SessionContextUsage>` (serialized as `"contextUsage"`, omitted when `None`)

- [ ] **Step 1: Write failing serde roundtrip test in `crates/core/src/models.rs`**

Add tests confirming:
- JSON without `"contextUsage"` deserializes to `session.context_usage == None` and serializes back without `"contextUsage"`.
- JSON with `"contextUsage": {"source":"exact","inputTokens":1200,"outputTokens":300,"totalTokens":1500}` deserializes cleanly into `Some(SessionContextUsage { ... })`.

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p agent-desk-core session_context_usage`
Expected: FAIL (field `context_usage` does not exist).

- [ ] **Step 3: Add `pub context_usage: Option<SessionContextUsage>` to `Session`**

Use `#[serde(default, skip_serializing_if = "Option::is_none")]` and initialize to `None` everywhere `Session { ... }` is constructed if needed (since `Default` handles `None`).

- [ ] **Step 4: Run tests**

Run: `cargo test -p agent-desk-core models::tests`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/models.rs
git commit -m "feat(core): add optional contextUsage field to Session"
```

---

### Task 3: Desktop state helper & top-bar context usage pill

**Files:**
- Modify: `crates/app/src/state.rs` (add pure helper to resolve active `SessionContextUsage`: prefer `session.context_usage` when `Exact`, else compute `estimate_session_context_usage` from loaded messages)
- Modify: `crates/app/src/top_bar.rs` (add compact context usage badge/pill next to the session controls + tooltip/title breakdown)

**Interfaces:**
- Consumes: `agent_desk_core::context_usage::{SessionContextUsage, ContextUsageSource, estimate_session_context_usage, format_context_usage_badge, format_token_count}`
- Produces: `AgentDeskState::active_context_usage(&self) -> Option<SessionContextUsage>`

- [ ] **Step 1: Write failing unit tests for `active_context_usage` and pill formatting**

Test:
- Returns `None` when no session is selected or in new-session draft with 0 messages.
- Returns `Exact` usage from `session.context_usage` untouched when present.
- Falls back to `estimate_session_context_usage` from active session messages when `session.context_usage` is `None`.

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p agent-desk-app active_context_usage`
Expected: FAIL

- [ ] **Step 3: Implement `active_context_usage` in `crates/app/src/state.rs` and render pill in `crates/app/src/top_bar.rs`**

Display rules:
- Pill shows `format_context_usage_badge(&usage)` in muted monospace-like compact typography matching existing `top_bar.rs` badges.
- When `usage.total_tokens == 0`, hide the pill so empty sessions stay clean.
- Attach a concise hover tooltip or title string listing `Input`, `Output`, `Reasoning`, `Cache read`, and `Source: Exact / Estimated`.

- [ ] **Step 4: Run tests**

Run: `cargo test -p agent-desk-app`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/state.rs crates/app/src/top_bar.rs
git commit -m "feat(app): display session context usage pill in top bar"
```

---

### Task 4: Phase 2 — Extract per-session exact usage from Cline history

**Files:**
- Modify: `crates/core/src/coding_agent_quota.rs`

**Interfaces:**
- Consumes: existing `ClineHistoryRecord`, `ClineUsageFields`, `decode_leading_json_array`, `strip_ansi`
- Produces: `pub fn parse_cline_history_session_usage(raw: &str, now_ms: i64) -> Result<std::collections::BTreeMap<String, SessionContextUsage>, String>`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/coding_agent_quota.rs`**

Test:
- Parses both legacy `metadata.usage` and top-level `usage` keyed by session/task `id`.
- Skips `isSubagent: true`, missing `id`, and records without `usage`.
- Sets `source == ContextUsageSource::Exact` and computes `total_tokens = input_tokens + output_tokens`.
- Preserves existing `parse_cline_history_usage_output` behavior unchanged.

- [ ] **Step 2: Run test to verify failure**

Run: `cargo test -p agent-desk-core cline_history_session_usage`
Expected: FAIL

- [ ] **Step 3: Implement `parse_cline_history_session_usage` reusing existing structs**

Add `#[serde(default)] id: String` (and optional `model` if present) to `ClineHistoryRecord` without breaking existing tests.

- [ ] **Step 4: Run tests**

Run: `cargo test -p agent-desk-core coding_agent_quota`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/coding_agent_quota.rs
git commit -m "feat(core): parse per-session exact usage from cline history"
```

---

### Task 5: Phase 2 — Verify Codex app-server usage schema & parse exact token updates

**Files:**
- Modify: `crates/core/src/codex/convert.rs`
- Modify: `crates/core/src/agent_store.rs` (only if adding an `AcpEvent` variant for `ContextUsageUpdated`)

**Interfaces:**
- Consumes: verified JSON schema output from `codex app-server generate-json-schema`
- Produces: `parse_token_usage_notification(params: &Value, model: &str) -> Option<SessionContextUsage>` (if schema includes token usage notification)

- [ ] **Step 1: Inspect `codex app-server generate-json-schema` (read-only) to confirm exact notification name and JSON fields on installed `codex-cli 0.177.0`**

If no per-session/turn token usage notification exists in the generated schema, record that finding in the spec and skip parser code for Codex.

- [ ] **Step 2: Write failing unit test using the verified JSON field names**

Verify exact mapping to `SessionContextUsage` with `source: ContextUsageSource::Exact`, `input_tokens`, `output_tokens`, `reasoning_tokens`, `cache_read_tokens`, `total_tokens`, and `context_window_limit` if provided by Codex.

- [ ] **Step 3: Implement parser and wire event into `codex/convert.rs`**

- [ ] **Step 4: Run full workspace verification gate**

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
Expected: 0 errors, 0 warnings, all tests PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/codex/convert.rs crates/core/src/agent_store.rs
git commit -m "feat(core): parse exact token usage notifications from Codex"
```
