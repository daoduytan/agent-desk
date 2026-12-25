# Simple Question Reply Suggestions Design

**Date:** 2026-12-25
**Scope:** Small-to-medium cross-layer feature (`crates/core` shared analyzer + `crates/server` API attachment + `crates/app` GPUI bar + `web/` PWA bar; no SQLite or protocol storage changes)
**Reference:** `../agent-manager/docs/superpowers/specs/2026-12-08-simple-question-reply-suggestions-design.md`

## 1. Intent & Why

When an agent calls the structured `ask_question` / `user_question` tool, Agent Desk already renders interactive options via `crates/core/src/questions.rs`. However, agents frequently end normal text turns (`idle`) with simple questions—yes/no confirmations, proceed/approval prompts, or numbered/lettered options in prose.

This feature brings the Go reference's fast, zero-quota, deterministic reply-suggestion chips to **both** the native **GPUI Desktop app** (`crates/app`) and the **Web PWA** (`web/`), powered by a single Rust analyzer in `crates/core`. Clicking a chip sends that reply immediately through the pane's normal send path—without changing session status (`waiting_permission`), spawning LLM calls, or polluting open-ended brainstorming.

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
- Detect the 4 familiar simple-question categories from the last assistant message, in both **Vietnamese** and **English**:
  1. **Listed options (`listed_options`)** — contiguous 2–5 numbered (`1.`, `1)`), lettered (`A.`, `A)`), or titled (`Option A`, `Approach 1`, `Phương án 1`, `Hướng 1`, `Cách 1`) items when the tail asks the user to choose.
  2. **Inline short alternative choice (`inline_choice`)** — tail `?` question offering 2–3 concise alternatives split by `or` / `hay` / `hay là` / `hoặc`.
  3. **Proceed / approval prompt (`proceed`)** — explicit `?` or soft non-`?` proceed/approve prompts (e.g., *"Ready to proceed?"*, *"Let me know if you'd like me to proceed."*, *"Bạn thấy ổn thì báo mình triển khai nhé."*).
  4. **Yes/No confirmation (`yes_no`)** — binary confirmation questions (e.g., *"Should I run the tests?"*, *"Bạn có muốn mình commit luôn không?"*).
- Match the message language (`vi` or `en`) for both chip `label` and sent `text`.
- One-tap send via the existing normal prompt submission path on both Desktop GPUI and Web PWA.
- Single source of truth in `crates/core/src/reply_suggestions.rs` shared by `crates/app` and `crates/server`.
- Instant (<1ms) execution with zero LLM/quota cost.

### Non-Goals
- Suggesting arbitrary "next step" prompts when the agent ends with a normal declarative statement (no question / proceed prompt).
- Calling any LLM, spawning local CLIs, or injecting hidden prompts.
- Persisting suggestions in SQLite or changing session status / push notifications.
- Adding Settings UI toggles or user-defined static reply templates.
- Replacing or modifying `ask_question` / `user_question` cards.
- Adding an "insert into composer without sending" mode or multi-select chips.

### Anti-Goals
- **No false positives on open-ended questions:** open `wh-` / exploratory questions (*"What should this feature do?"*, *"Bạn muốn tính năng này trông như thế nào?"*) must return `None`.
- **No false positives on completed-work lists:** numbered summaries of completed changes followed by a yes/no question classify as `yes_no`, not `listed_options`; followed by a plain closing sentence, return `None`.
- **No ambiguous `"Yes"`/`"Có"` chips on change-seeking questions:** questions like *"Is there anything you'd like to change?"* or *"Có điểm nào cần sửa thêm không?"* must never emit a bare `"Yes"` / `"Có"` chip.
- **No stale or competing chips:** never show while running, waiting permission/subagents, errored, workflow-locked, showing an inline workflow checkpoint, submitting, having queued messages, having a non-empty draft / attached workflow, having open pickers / active voice listening, or viewing a read-only subagent pane.

## 3. Constraints

- **Dependency boundaries (`AGENTS.md`):**
  - `crates/core/src/reply_suggestions.rs` must remain pure Rust (no `gpui`, no `axum`/`hyper`).
  - Both `crates/app` and `crates/server` depend on `agent-desk-core`.
- **Performance:** cap analyzed prose (after stripping fenced code blocks ```` ```...``` ````) to the last 3,000 characters so analysis stays sub-millisecond even on long transcripts.
- **Theme compatibility:** reuse existing `ThemeTokens` in GPUI (`crates/app`) and existing semantic CSS variables in `web/src/styles.css` across light/dark themes.
- **Safe Rust:** no `unwrap()`/`expect()` in production code; safe arithmetic (`saturating_*`) on indices/counts; `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test --workspace`, and `cargo build --bin agent-desk` must pass with 0 warnings.

## 4. Approaches Considered

| Approach | Summary | Tradeoffs |
|---|---|---|
| **1. Single parser in `crates/core`, exposed by `crates/server` to `web/` (Chosen)** | Put `crates/core/src/reply_suggestions.rs` in core (same pattern as `questions.rs`). `crates/app` calls it directly; `crates/server` computes and attaches `replySuggestions` on-the-fly in `MessagesResponse` for `web/`. | One source of truth; Desktop and Web always produce identical suggestions; rule tweaks happen in one place. Touches `crates/server` response payload and `web/src/types.ts` (additive, optional field). |
| 2. Rust parser for Desktop + TS port from Go for `web/` | Implement `crates/core/src/reply_suggestions.rs` for GPUI, and port `replySuggestions.ts` + `ReplySuggestionBar.tsx` from `../agent-manager/web/src/`. | Zero `crates/server` changes and reuses existing Go TS code directly, but maintains two separate regex/classification implementations that can drift over time. |

**Decision:** **Approach 1** — cleanest architecture matching `crates/core/src/questions.rs`, zero duplication, and consistent behavior across Desktop GPUI and Web PWA.

## 5. Architecture & Key Decisions

### 5.1 Core Analyzer (`crates/core/src/reply_suggestions.rs`)

Public types (camelCase JSON serialization for `crates/server` → `web/`):
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplySuggestionKind {
    Option,
    Alternative,
    Proceed,
    Confirm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyLanguage {
    Vi,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplySuggestionCategory {
    ListedOptions,
    InlineChoice,
    Proceed,
    YesNo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplySuggestion {
    pub id: String,
    pub label: String,
    pub text: String,
    pub kind: ReplySuggestionKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplySuggestionResult {
    pub language: ReplyLanguage,
    pub category: ReplySuggestionCategory,
    pub suggestions: Vec<ReplySuggestion>,
}
```

Public functions:
- `pub fn detect_reply_language(text: &str) -> ReplyLanguage`
- `pub fn extract_reply_suggestions(content: &str) -> Option<ReplySuggestionResult>`
- `pub fn get_reply_suggestions_for_messages(messages: &[ChatMessage]) -> Option<ReplySuggestionResult>`

**Message selection:**
- Return `None` if `messages` is empty, the last message is not `role == "assistant"`, `extract_questions_from_message(last)` is non-empty, or `last.content.trim()` is empty.

**Classification pipeline (first confident match wins):**
1. Strip fenced code blocks, take bounded tail window (`MAX_ANALYZED_CHARS = 3000`), extract tail paragraph / final 1–2 sentences with outer markdown emphasis stripped.
2. Detect language (`vi` if Vietnamese diacritics or unambiguous Vietnamese ASCII markers present; else `en`).
3. `listed_options` (requires explicit choice-question tail + last contiguous group of 2–5 numbered/lettered/titled items; builds concise `label` capped at ~40 chars and unambiguous natural `text`).
4. `inline_choice` (tail `?`, not open-ended, splits into 2–3 concise alternatives on `or` / `hay` / `hay là` / `hoặc`; rejects binary tails like `or not?` / `hay không?`).
5. `proceed` (explicit `?` or soft non-`?` proceed/approval prompts; guards against change-seeking phrases; emits `["Có, tiếp tục", "Không"]` or `["Yes, proceed", "No"]`).
6. `yes_no` (binary confirmation questions with no open-ended interrogatives and no change-seeking phrases; emits `["Có", "Không"]` or `["Yes", "No"]`).
7. Fallback: `None`.

Export `pub mod reply_suggestions;` from `crates/core/src/lib.rs`.

### 5.2 Server Integration (`crates/server/src/routes.rs`)

- Add optional field to `MessagesResponse`:
  ```rust
  #[serde(skip_serializing_if = "Option::is_none")]
  reply_suggestions: Option<ReplySuggestionResult>,
  ```
- In `get_session_messages`:
  - Only compute when `before_step.is_none()` (latest tail fetch, not historical pagination).
  - Compute `agent_desk_core::reply_suggestions::get_reply_suggestions_for_messages(&loaded)`.
  - Zero SQLite changes, zero new routes.

### 5.3 Desktop GPUI Integration (`crates/app`)

- **State:** Add `dismissed_reply_suggestion_keys: HashSet<String>` (or single per-session map `HashMap<String, String>`) on `AgentDeskState` keyed by `"{session_id}:{msg_id}:{step_index}"` so dismissing stays local to that specific message and automatically clears on a new turn.
- **Visibility rules** (all must hold):
  - Not in `ChatViewMode::Subagent`.
  - Active session status is `idle` (not running / waiting permission / waiting subagents / error).
  - No pending inline permission or `ask_question` card.
  - Not workflow-locked, no pending inline workflow checkpoint card, agent enabled.
  - Composer draft is empty, no attached workflow/attachments in progress, no queued messages, no active submission, no open mention/skill picker, no active voice listening.
  - Not dismissed for the current message key.
  - `get_reply_suggestions_for_messages(&messages)` returns `Some(res)` with non-empty `res.suggestions`.
- **Rendering & send wiring:**
  - Render compact horizontal-wrap chip strip directly above `self.render_composer_bar(...)` in `crates/app/src/chat_view.rs` using `ThemeTokens`.
  - Subtle dismiss (`×`) button at the trailing edge.
  - Clicking a chip calls the existing normal send-prompt handler with `suggestion.text` so overrides, optimistic state, and error handling behave identically to typing and pressing Enter.

### 5.4 Web PWA Integration (`web/`)

- **`web/src/types.ts`:** Add matching `ReplySuggestionKind`, `ReplyLanguage`, `ReplySuggestionCategory`, `ReplySuggestion`, `ReplySuggestionResult` interfaces and `replySuggestions?: ReplySuggestionResult | null` on `MessagesResponse`.
- **`web/src/components/ReplySuggestionBar.tsx`:** Stateless compact chip bar matching Go's component contract (`suggestions`, `disabled`, `onSelect`, `onDismiss`) with `role="group"`, `aria-label="Suggested replies"`, and `aria-label="Dismiss suggestions"`.
- **`web/src/components/SessionDetail.tsx`:**
  - Store `replySuggestions` from the latest `getSessionMessages` response (cleared when `sessionId` changes or a new turn begins / while streaming).
  - Render `<ReplySuggestionBar />` directly above `.chat-composer` (alongside `WorkflowAttachBar`) when all visibility guards hold (session `idle`, no pending permission/`ask_question`, no `WorkflowCheckpointCard`, empty draft, no attached workflow, no queue, not submitting, not listening, not dismissed for current message key).
  - Clicking a chip sends `suggestion.text` through the existing send handler.
- **`web/src/styles.css`:** Add `.reply-suggestion-bar` and `.reply-suggestion-chip` using existing semantic CSS variables.

## 6. Left to the Builder

- Exact regex/helper decomposition inside `crates/core/src/reply_suggestions.rs`, validated with unit tests ported from Go's edge-case matrix (VN & EN confirmations, proceed prompts, numbered/lettered/headed options, inline `or`/`hay` choices, code blocks, completed-work lists, open-ended brainstorming, change-seeking questions).
- Exact chip padding, truncation width, and subtle hover/active styles in GPUI and `web/src/styles.css`.
- Whether change-seeking proceed questions (*"Any changes before I proceed?"* / *"Có gì cần sửa không?"*) return `None` or a single safe negative-approval chip (never emit an ambiguous bare `"Yes"`/`"Có"`).
- Note on `crates/core` dependencies: check if `regex` is already in `[workspace.dependencies]`; if not, prefer pure string/char parsing or add `regex` only if needed (keep it minimal per `AGENTS.md`).
