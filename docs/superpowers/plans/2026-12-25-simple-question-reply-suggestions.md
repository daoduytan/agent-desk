# Simple Question Reply Suggestions Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add fast, zero-quota, deterministic simple-question reply suggestion chips above the chat composer on both Desktop GPUI (`crates/app`) and Web PWA (`web/`), powered by a single pure-Rust analyzer in `crates/core`.

**Architecture:** `crates/core/src/reply_suggestions.rs` owns all language detection, tail-extraction, classification, and anti-false-positive logic (mirroring `crates/core/src/questions.rs`). `crates/app` calls it directly and renders a compact chip bar above `render_composer_bar`. `crates/server` computes it on-the-fly in `get_session_messages` (only when `before_step.is_none()`) and attaches an optional `replySuggestions` field to `MessagesResponse` for `web/src/components/ReplySuggestionBar.tsx` inside `SessionDetail.tsx`.

**Tech Stack:** Rust Edition 2024 (zero new crates — pure string/char parsing in `crates/core`), Axum (`crates/server`), GPUI 0.2.2 (`crates/app`), React + TypeScript + Vitest (`web/`).

**Spec:** `docs/superpowers/specs/2026-12-25-simple-question-reply-suggestions-design.md`

## Global Constraints

- `crates/core/src/reply_suggestions.rs` must remain pure Rust with no `gpui`, `axum`, or `hyper` dependencies, and without adding `regex` to `Cargo.toml`.
- Cap analyzed prose (after stripping fenced code blocks ```` ```...``` ````) to `MAX_ANALYZED_CHARS = 3000`.
- Keep Rust code free of `unwrap()`/`expect()` in production paths and use saturating arithmetic (`saturating_*`) for counts and indices.
- No SQLite schema changes, no new HTTP routes, no LLM/CLI calls, and no session status changes (`waiting_permission`).
- Accessibility/chrome labels stay in English (`"Suggested replies"`, `"Dismiss suggestions"`), while chip `label` and sent `text` match the assistant message language (`vi` or `en`).
- Full verification gate before finishing: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`, plus `npm test` / `npm run build` in `web/`.

## Review Focus

1. **Completed-work summary followed by a closing sentence or yes/no question:** A numbered list of finished edits (`1. Fixed bug\n2. Added test\n\nShould I commit?`) must classify as `YesNo`, never `ListedOptions`; followed by a plain statement (`Done.`), it must return `None`.
2. **Code blocks containing numbered lines or `?`:** Fenced ```` ```rust ... ``` ```` blocks must be stripped before scanning so code snippets never produce phantom option chips or false yes/no prompts.
3. **Change-seeking questions:** *"Is there anything you'd like to change?"* or *"Có điểm nào cần sửa thêm không?"* must never emit a bare `"Yes"` / `"Có"` chip (return `None`).
4. **Historical pagination in `get_session_messages`:** Requests with `?before_step=...` must omit `replySuggestions` (`None`) so scrolling up into older history never overwrites the live session's suggestions.
5. **Stale dismissal / competing UI cards:** Dismissing suggestions for message A must not suppress suggestions for a later message B; suggestions must stay hidden when a session is running, waiting on permission/subagents, workflow-locked, showing an inline workflow checkpoint, holding a pending `ask_question` card, queued messages, or a non-empty draft.

---

### Task 1: Pure-Rust Analyzer in `crates/core`

**Files:**
- Create: `crates/core/src/reply_suggestions.rs`
- Modify: `crates/core/src/lib.rs` (add `pub mod reply_suggestions;`)

**Interfaces:**
- Consumes: `crate::models::ChatMessage`, `crate::questions::extract_questions_from_message`
- Produces:
  - `pub enum ReplySuggestionKind { Option, Alternative, Proceed, Confirm }` (`snake_case` serde)
  - `pub enum ReplyLanguage { Vi, En }` (`snake_case` serde)
  - `pub enum ReplySuggestionCategory { ListedOptions, InlineChoice, Proceed, YesNo }` (`snake_case` serde)
  - `pub struct ReplySuggestion { pub id: String, pub label: String, pub text: String, pub kind: ReplySuggestionKind }` (`camelCase` serde)
  - `pub struct ReplySuggestionResult { pub language: ReplyLanguage, pub category: ReplySuggestionCategory, pub suggestions: Vec<ReplySuggestion> }` (`camelCase` serde)
  - `pub fn detect_reply_language(text: &str) -> ReplyLanguage`
  - `pub fn extract_reply_suggestions(content: &str) -> Option<ReplySuggestionResult>`
  - `pub fn get_reply_suggestions_for_messages(messages: &[ChatMessage]) -> Option<ReplySuggestionResult>`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/reply_suggestions.rs`**

Cover:
- `listed_options` (EN numbered `1. / 2.`, lettered `A) / B)`, titled `Option A:` / `Hướng 1:` / `Phương án 1:` with explicit choice tail; rejects 1 item or >5 items; truncates long labels to ~40 chars with `…`).
- `inline_choice` (EN `"Send immediately or fill the input box?"`, VI `"Gửi thẳng hay điền vào ô chat?"`; rejects binary tails like `"or not?"` / `"hay không?"`).
- `proceed` (EN `"Ready to proceed?"`, soft `"Let me know if you'd like me to proceed."`, VI `"Bạn thấy ổn thì báo mình triển khai nhé."` → `["Có, tiếp tục", "Không"]` / `["Yes, proceed", "No"]`).
- `yes_no` (EN `"Should I run the tests?"`, VI `"Bạn có muốn mình commit luôn không?"` → `["Có", "Không"]` / `["Yes", "No"]`).
- Anti-false-positive & Review Focus tests:
  - open-ended `what`/`how`/`gì`/`nào` → `None`
  - completed-work numbered list + `"Should I commit?"` → `YesNo` (not `ListedOptions`)
  - completed-work numbered list + plain closing sentence → `None`
  - fenced code block with `1. foo\n2. bar\nShould I?` inside fences → `None`
  - change-seeking EN (`"Is there anything you'd like to change?"`) and VI (`"Có điểm nào cần sửa thêm không?"`) → `None`
  - `get_reply_suggestions_for_messages`: empty slice, last role `"user"`, empty content, structured `ask_question` tool message → all `None`.

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p agent-desk-core reply_suggestions`
Expected: FAIL (module not found / missing items).

- [ ] **Step 3: Implement `crates/core/src/reply_suggestions.rs` and export in `crates/core/src/lib.rs`**

Keep the analyzer pure Rust with zero new dependencies:
- Constants: `MAX_ANALYZED_CHARS = 3000`, `MAX_LABEL_LEN = 40`, `MIN_LIST_OPTIONS = 2`, `MAX_LIST_OPTIONS = 5`.
- Helper pipeline: `strip_fenced_code_blocks` → `tail_char_window` → `extract_tail_prompt` → `detect_reply_language` → `try_listed_options` → `try_inline_choice` → `try_proceed` → `try_yes_no`.
- Port the exact VN/EN word lists and classification guards from `../agent-manager/web/src/lib/replySuggestions.ts` (read-only reference).
- Export `pub mod reply_suggestions;` in `crates/core/src/lib.rs`.

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p agent-desk-core reply_suggestions`
Expected: PASS (all unit tests green).

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/reply_suggestions.rs crates/core/src/lib.rs
git commit -m "feat(core): add deterministic reply suggestions analyzer"
```

---

### Task 2: Expose `replySuggestions` in `crates/server`

**Files:**
- Modify: `crates/server/src/routes.rs` (`MessagesResponse` and `get_session_messages`, lines ~2895–2935)

**Interfaces:**
- Consumes: `agent_desk_core::reply_suggestions::{ReplySuggestionResult, get_reply_suggestions_for_messages}`
- Produces: JSON field `replySuggestions` (omitted when `None`) on `GET /api/sessions/{id}/messages` responses when `before_step` is absent.

- [ ] **Step 1: Write failing server tests in `crates/server/src/routes.rs` (`#[cfg(test)]`)**

Test:
- `messages_response_includes_reply_suggestions_only_on_tail_fetch`: calling `get_session_messages` (or building `MessagesResponse`) without `before_step` when the last assistant message asks `"Should I commit?"` serializes `replySuggestions` with `category: "yes_no"`; with `before_step` set, `replySuggestions` is omitted (`None`).

- [ ] **Step 2: Run test to verify RED**

Run: `cargo test -p agent-desk-server reply_suggestions`
Expected: FAIL (missing field on `MessagesResponse`).

- [ ] **Step 3: Add `reply_suggestions: Option<ReplySuggestionResult>` to `MessagesResponse` and compute in `get_session_messages`**

```rust
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MessagesResponse {
    session: Session,
    messages: Vec<ChatMessage>,
    has_more: bool,
    next_before_step: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_suggestions: Option<ReplySuggestionResult>,
}
```
Compute before pagination:
```rust
let reply_suggestions = if before_step.is_none() {
    get_reply_suggestions_for_messages(&loaded)
} else {
    None
};
```

- [ ] **Step 4: Run test to verify GREEN**

Run: `cargo test -p agent-desk-server reply_suggestions`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/server/src/routes.rs
git commit -m "feat(server): attach replySuggestions to tail messages response"
```

---

### Task 3: Desktop GPUI Reply Suggestion Bar (`crates/app`)

**Files:**
- Modify: `crates/app/src/state.rs` (add `dismissed_reply_suggestion_keys: std::collections::HashMap<String, String>` + helper methods `reply_suggestion_message_key`, `dismiss_reply_suggestions`, `is_reply_suggestions_dismissed`)
- Modify: `crates/app/src/chat_view.rs` (compute visible suggestions, render compact chip bar directly above `self.render_composer_bar(...)`, wire click → `self.submit_prompt(text, window, cx)`)

**Interfaces:**
- Consumes: `agent_desk_core::reply_suggestions::{ReplySuggestion, ReplySuggestionResult, get_reply_suggestions_for_messages}`, `self.submit_prompt(prompt: String, window: &mut Window, cx: &mut Context<Self>)`
- Produces: Pure state helpers on `WorkspaceState` + GPUI `render_reply_suggestion_bar` helper in `chat_view.rs`.

- [ ] **Step 1: Write failing unit tests in `crates/app/src/state.rs` (`#[cfg(test)]`)**

Test:
- `dismiss_reply_suggestions_only_hides_matching_message_key`: dismissing `sess-1:msg-1:3` hides suggestions for `sess-1:msg-1:3`, while a new turn `sess-1:msg-2:4` is visible again.
- `active_reply_suggestions_respects_visibility_guards`: returns `Some` when session is `idle`, draft empty, no queue/permission/workflow lock/checkpoint/subagent mode; returns `None` when status is `running`, draft is non-empty, queue is non-empty, or pending permission exists.

- [ ] **Step 2: Run test to verify RED**

Run: `cargo test -p agent-desk-app reply_suggestion`
Expected: FAIL (methods not defined).

- [ ] **Step 3: Implement state helpers in `crates/app/src/state.rs` and chip bar in `crates/app/src/chat_view.rs`**

- In `state.rs`: store `dismissed_reply_suggestion_keys: HashMap<String, String>` (session_id → message_key), initialized empty in `Default` / constructors. Key format: `format!("{}:{}:{}", session_id, msg.id, msg.step_index)`.
- Add pure helper `active_reply_suggestions(&self, session: &Session, messages: &[ChatMessage]) -> Option<(String, ReplySuggestionResult)>` checking all spec visibility guards (not `ChatViewMode::Subagent`, `session.status == "idle"`, no waiting subagents, no pending permission, `composer_eligibility()` allows sending, draft empty, no queued messages, no active mention/skill picker, no voice listening, not dismissed for message key).
- In `chat_view.rs`: render `render_reply_suggestion_bar` directly above `self.render_composer_bar(...)` with `ThemeTokens`, wrapped horizontal chip buttons (subtle border, hover accent, single-line ellipsis with tooltip/full text sent), and a trailing dismiss (`×`) button. On click, call `this.submit_prompt(text, window, cx)`.

- [ ] **Step 4: Run test to verify GREEN**

Run: `cargo test -p agent-desk-app reply_suggestion`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/state.rs crates/app/src/chat_view.rs
git commit -m "feat(app): render reply suggestion chips above GPUI composer"
```

---

### Task 4: Web PWA Reply Suggestion Bar (`web/`)

**Files:**
- Modify: `web/src/types.ts` (add `ReplySuggestion*` types + `replySuggestions?: ReplySuggestionResult | null` on `MessagesResponse`)
- Create: `web/src/components/ReplySuggestionBar.tsx`
- Modify: `web/src/styles.css` (add `.reply-suggestion-bar`, `.reply-suggestion-chip`, `.reply-suggestion-dismiss` using existing semantic CSS variables)
- Modify: `web/src/components/SessionDetail.tsx` (store `replySuggestions` from latest tail `getSessionMessages`, clear on session switch / streaming, apply visibility guards, render `<ReplySuggestionBar />` directly above `.chat-composer`, wire `onSelect` → `void handleSend(s.text)`)
- Create: `web/tests/ReplySuggestionBar.test.tsx`

**Interfaces:**
- Consumes: `MessagesResponse.replySuggestions` from Task 2
- Produces: `ReplySuggestionBar` component with props `{ suggestions: ReplySuggestion[]; disabled?: boolean; onSelect: (suggestion: ReplySuggestion) => void; onDismiss: () => void }`

- [ ] **Step 1: Write failing Vitest tests in `web/tests/ReplySuggestionBar.test.tsx`**

Test:
- Renders chips with `role="group"`, `aria-label="Suggested replies"`, `title={s.text}`.
- Clicking a chip calls `onSelect(s)`.
- Clicking dismiss button (`aria-label="Dismiss suggestions"`) calls `onDismiss`.
- Returns `null` when `suggestions` is empty.
- Disabled chips ignore clicks.

- [ ] **Step 2: Run test to verify RED**

Run: `cd web && npm test -- ReplySuggestionBar`
Expected: FAIL (module not found).

- [ ] **Step 3: Implement types, `ReplySuggestionBar.tsx`, styles, and `SessionDetail.tsx` wiring**

- Match Go's `ReplySuggestionBar.tsx` accessibility attributes and structure.
- In `SessionDetail.tsx`:
  - Save `res.replySuggestions ?? null` when tail `getSessionMessages` (`limit: 30`, no `beforeStep`) completes; reset to `null` when `session.id` changes.
  - Derive `lastMsg = messages[messages.length - 1]`, `suggestionMessageKey = lastMsg ? `${session.id}:${lastMsg.id}:${lastMsg.stepIndex}` : ""`.
  - Render `<ReplySuggestionBar />` directly above `.chat-composer` only when: `session.status === "idle"`, no pending permissions / `ask_question`, not `workflowLocked`, no inline workflow checkpoint, `!sending`, queued messages empty, `!draft.trim() && !attachDraft`, not listening, `!mentionOpen`, not dismissed for `suggestionMessageKey`, and `replySuggestions.suggestions.length > 0`.
  - `onSelect={(s) => void handleSend(s.text)}`.
- Add theme-safe CSS in `web/src/styles.css` using existing CSS variables.

- [ ] **Step 4: Run web tests and build + full Rust verification gate**

Run:
```bash
cd web && npm test && npm run build
```
and from repo root:
```bash
cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --bin agent-desk
```
Expected: All pass with 0 errors and 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add web/src/types.ts web/src/components/ReplySuggestionBar.tsx web/src/components/SessionDetail.tsx web/src/styles.css web/tests/ReplySuggestionBar.test.tsx
git commit -m "feat(web): render reply suggestion chips above PWA composer"
```
