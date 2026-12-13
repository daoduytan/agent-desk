# Stage 1 — Read-Only Data Layer & 3-Column GPUI UI Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the read-only data layer in `crates/core` (reading `~/.agent-manager/hub.db`, `~/.gemini/antigravity/conversation_summaries.db`, and `transcript.jsonl`) and upgrade `crates/app` to a pure-GPUI 3-column desktop viewer (`Sidebar | Session Inbox | Chat Stream`) with macOS menu/shortcuts.

**Architecture:** Stage 1 splits cleanly into **Phase 1A (`crates/core`, Tasks 1–4)** and **Phase 1B (`crates/app`, Tasks 5–7)**. `crates/core` adds `rusqlite` (`bundled`, opened strictly read-only with a 5s busy timeout), `serde`, and `serde_json` to merge `hub.db` overlays with Antigravity summaries and lazily load messages per selected session. `crates/app` keeps all filtering, partitioning, selection, and pagination logic in a pure Rust `WorkspaceState` struct (`state.rs`) tested headlessly, while `view.rs` and `main.rs` render the 3-column GPUI layout and bind macOS shortcuts.

**Tech Stack:** Rust (`rustc 1.95+`, edition `2024`), Cargo Workspace (`resolver = "2"`), `rusqlite = "0.32"` (`bundled`), `serde = "1"`, `serde_json = "1"`, `gpui = "0.2.2"`.

**Spec:** [2026-12-09-stage1-data-and-3col-ui-design.md](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/docs/superpowers/specs/2026-12-09-stage1-data-and-3col-ui-design.md)

## Global Constraints

- Platform: macOS (GPUI `0.2.2` Metal/AppKit; pass `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if `xcode-select` points to CommandLineTools; never hardcode it in `.cargo/config.toml`).
- Dependency boundaries (`AGENTS.md`): `crates/core` must not depend on `gpui` or HTTP crates; `crates/server` stays unchanged in Stage 1; `crates/app` depends on `gpui`, `agent-desk-core`, `agent-desk-server`.
- Allowed new workspace dependencies: `rusqlite = { version = "0.32", features = ["bundled"] }`, `serde = { version = "1", features = ["derive"] }`, `serde_json = "1"`. Do **not** add `chrono`, `time`, `tokio`, `axum`, or `gpui-component`.
- Strictly **read-only** SQLite access (`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`, `busy_timeout(5s)`). Never execute `DELETE`/`INSERT`/`UPDATE` on user databases.
- Never read all `transcript.jsonl` files on startup; load messages lazily for the active session only.
- Do not modify any files or data in `../agent-manager`.
- Verification gate before final completion (`AGENTS.md`): `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` with 0 errors and 0 warnings.

## Review Focus

1. Concurrent SQLite read while `agent-manager` Go is actively writing (`database is locked (5)`) → open with `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` and `busy_timeout(Duration::from_secs(5))` — pinned in Task 2 & Task 3.
2. SQL `LIKE` wildcard characters (`_`, `%`, `\`) inside a `session_id` passed to `load_hub_messages` → escape wildcards with `ESCAPE '\'` so messages from sibling sessions never leak — pinned in Task 2.
3. Missing `hub.db` / `conversation_summaries.db` or malformed/future-schema JSON payloads in `kv_records` → degrade gracefully to `warnings` + empty/partial results without panicking or failing healthy rows — pinned in Task 1, Task 2, Task 3, Task 4.
4. Stale `"running"` non-multi-agent Antigravity rows in `hub.db` or crashed Antigravity summaries with `not_fully_idle = true` older than 10 minutes (`600_000 ms`) → `conversation_summaries.db` supersedes non-multi-agent Antigravity `hub.db` rows and applies the 10-minute cutoff — pinned in Task 3 & Task 4.
5. `transcript.jsonl` mid-session `step_index` resets and `<truncated N bytes>` / `truncated_fields: ["content"]` entries → `effectiveStepTracker` offsets resets monotonically and sibling `transcript_full.jsonl` recovers full content — pinned in Task 3.

---

## Phase 1A — `crates/core` Read-Only Data Layer

### Task 1: Workspace Dependencies, Domain Models & Timestamp Parser

**Files:**
- Modify: `Cargo.toml`
- Modify: `crates/core/Cargo.toml`
- Create: `crates/core/src/time_parse.rs`
- Create: `crates/core/src/models.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: none
- Produces:
  - In `agent_desk_core::time_parse`:
    - `pub fn parse_rfc3339_to_millis(raw: &str) -> Option<i64>`
    - `pub fn parse_flexible_timestamp_ms(raw: &str) -> Option<i64>` (supports RFC3339, Unix seconds `>= 1e9`, Unix millis `>= 1e12`)
  - In `agent_desk_core::models`:
    - `pub enum CoreError { Io(std::io::Error), Sqlite(String) }` (`Display`, `std::error::Error`)
    - `pub enum AgentType { Antigravity, OpenCode, Codex, Cline, Cursor, Devin, Other(String) }` with `pub fn as_str(&self) -> &str` and `pub fn display_name(&self) -> &str` (`Cursor` → `"Grok Build"`)
    - `pub enum SessionStatus { Running, WaitingPermission, Idle, Error }` (`Default = Idle`)
    - `pub enum SessionLifecycleState { Active, OnHold, Complete, Dropped }` (`Default = Active`)
    - `pub struct Project { pub id: String, pub name: String, pub path: String, pub node_id: String, pub source: String, pub created_at_ms: i64 }`
    - `pub struct SessionLabel { pub id: String, pub name: String, pub color: String }`
    - `pub struct SessionGroup { pub id: String, pub project_id: String, pub name: String }`
    - `pub struct PromptAttachment { pub id: String, pub kind: String, pub name: String, pub rel_path: String, pub mime_type: String, pub size_bytes: i64, pub is_image: bool }`
    - `pub struct Session { pub id: String, pub node_id: String, pub agent_type: AgentType, pub workspace_path: String, pub project_name: String, pub title: String, pub status: SessionStatus, pub summary: String, pub activity: String, pub parent_session_id: String, pub label_ids: Vec<String>, pub group_id: String, pub pinned_at_ms: Option<i64>, pub lifecycle_state: SessionLifecycleState, pub model: String, pub last_completed_at_ms: Option<i64>, pub updated_at_ms: i64 }`
    - `pub struct ChatMessage { pub id: String, pub session_id: String, pub step_index: i64, pub role: String, pub content: String, pub attachments: Vec<PromptAttachment>, pub thinking: String, pub tool_name: String, pub tool_args: String, pub agent_type: Option<AgentType>, pub model: String, pub is_branch_context: bool, pub created_at_ms: i64 }`
    - `pub struct WorkspaceSnapshot { pub projects: Vec<Project>, pub labels: Vec<SessionLabel>, pub groups: Vec<SessionGroup>, pub sessions: Vec<Session>, pub warnings: Vec<String> }`

- [ ] **Step 1: Add `rusqlite`, `serde`, `serde_json` to root `Cargo.toml` and `crates/core/Cargo.toml`**

Add to `[workspace.dependencies]` in `Cargo.toml`:
```toml
rusqlite = { version = "0.32", features = ["bundled"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
```
Reference `rusqlite.workspace = true`, `serde.workspace = true`, `serde_json.workspace = true` in `crates/core/Cargo.toml`.

- [ ] **Step 2: Write failing unit tests in `crates/core/src/time_parse.rs` and `crates/core/src/models.rs`, and wire `pub mod models; pub mod time_parse;` in `crates/core/src/lib.rs`**

In `crates/core/src/time_parse.rs`:
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc3339_utc_fractional_and_offsets() {
        assert_eq!(parse_rfc3339_to_millis("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_to_millis("2026-12-09T11:30:00.500Z"),
            Some(1_796_815_800_500)
        );
        assert_eq!(
            parse_rfc3339_to_millis("2026-12-09T18:30:00+07:00"),
            Some(1_796_815_800_000)
        );
        assert_eq!(
            parse_rfc3339_to_millis("2024-02-29T00:00:00Z"),
            Some(1_709_164_800_000)
        );
        assert_eq!(parse_rfc3339_to_millis("0001-01-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_to_millis("not-a-date"), None);
    }

    #[test]
    fn parses_flexible_epoch_seconds_millis_and_iso() {
        assert_eq!(parse_flexible_timestamp_ms("1796815800"), Some(1_796_815_800_000));
        assert_eq!(parse_flexible_timestamp_ms("1796815800123"), Some(1_796_815_800_123));
        assert_eq!(
            parse_flexible_timestamp_ms("2026-12-09T11:30:00Z"),
            Some(1_796_815_800_000)
        );
        assert_eq!(parse_flexible_timestamp_ms("0"), None);
        assert_eq!(parse_flexible_timestamp_ms(""), None);
    }
}
```

In `crates/core/src/models.rs`:
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_type_parses_all_six_and_unknown_strings() {
        let cases = [
            ("\"antigravity\"", AgentType::Antigravity, "Antigravity"),
            ("\"opencode\"", AgentType::OpenCode, "OpenCode"),
            ("\"codex\"", AgentType::Codex, "Codex"),
            ("\"cline\"", AgentType::Cline, "Cline"),
            ("\"cursor\"", AgentType::Cursor, "Grok Build"),
            ("\"devin\"", AgentType::Devin, "Devin"),
            ("\"future-bot\"", AgentType::Other("future-bot".into()), "future-bot"),
        ];
        for (raw, expected, label) in cases {
            let parsed: AgentType = serde_json::from_str(raw).unwrap();
            assert_eq!(parsed, expected);
            assert_eq!(parsed.display_name(), label);
        }
    }

    #[test]
    fn session_and_message_tolerate_missing_and_extra_json_fields() {
        let raw_sess = r#"{"id":"s1","agentType":"cursor","title":"Hello","unknownField":123}"#;
        let sess: Session = serde_json::from_str(raw_sess).unwrap();
        assert_eq!(sess.id, "s1");
        assert_eq!(sess.agent_type, AgentType::Cursor);
        assert_eq!(sess.status, SessionStatus::Idle);
        assert_eq!(sess.lifecycle_state, SessionLifecycleState::Active);

        let raw_msg = r#"{
            "id":"m1","sessionId":"s1","stepIndex":3,"role":"user","content":"hi",
            "attachments":[{"id":"a1","kind":"upload","name":"spec.png","isImage":true}],
            "isBranchContext":true,"createdAt":"2026-12-09T11:30:00Z"
        }"#;
        let msg: ChatMessage = serde_json::from_str(raw_msg).unwrap();
        assert_eq!(msg.attachments.len(), 1);
        assert_eq!(msg.attachments[0].name, "spec.png");
        assert!(msg.is_branch_context);
        assert_eq!(msg.created_at_ms, 1_796_815_800_000);
    }
}
```

- [ ] **Step 3: Run test to verify it fails**

Run: `cargo test -p agent-desk-core`
Expected: FAIL with missing functions/types (`parse_rfc3339_to_millis`, `AgentType`, `Session`, `ChatMessage`).

- [ ] **Step 4: Implement `time_parse.rs` and `models.rs`**

- In `time_parse.rs`: implement Howard Hinnant's civil-from-days / days-from-civil integer formula for `parse_rfc3339_to_millis` (rejecting Go zero time year `<= 1` and invalid month/day/hour/min/sec; parsing optional fractional seconds truncated/padded to 3 digits and `Z` / `±HH:MM` offsets); implement `parse_flexible_timestamp_ms` accepting numeric strings (`>= 1e12` ms, `>= 1e9` sec) or RFC3339.
- In `models.rs`: define `CoreError`, `AgentType` (custom `Deserialize` mapping known lowercase variants and preserving unknown non-empty strings as `Other(String)`, empty string as `Antigravity`), `SessionStatus`, `SessionLifecycleState`, `Project`, `SessionLabel`, `SessionGroup`, `PromptAttachment`, `Session`, `ChatMessage`, `WorkspaceSnapshot`, with `#[serde(rename_all = "camelCase", default)]` and custom serde deserializers mapping RFC3339 `createdAt`/`updatedAt`/`pinnedAt`/`lastCompletedAt` fields into `*_ms` (`i64` / `Option<i64>`).

- [ ] **Step 5: Run tests to verify they pass**

Run: `cargo test -p agent-desk-core`
Expected: PASS (`6 passed; 0 failed` in `agent-desk-core`).

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml Cargo.lock crates/core/Cargo.toml crates/core/src/lib.rs crates/core/src/time_parse.rs crates/core/src/models.rs
git commit -m "feat(core): add Stage 1 domain models and timestamp parser"
```

---

### Task 2: `HubStoreReader` (`crates/core/src/hub_reader.rs`)

**Files:**
- Create: `crates/core/src/hub_reader.rs`
- Modify: `crates/core/src/lib.rs` (add `pub mod hub_reader;`)

**Interfaces:**
- Consumes: `agent_desk_core::models::*`, `agent_desk_core::time_parse::*`
- Produces (in `agent_desk_core::hub_reader`):
  - `pub struct SessionProjectOverride { pub workspace_path: String, pub project_name: String }`
  - `pub struct HubData` containing maps/sets for `projects`, `hidden_projects`, `sessions`, `session_titles`, `session_projects`, `session_pins`, `labels`, `session_labels`, `groups`, `session_groups`, `session_lifecycles`, `session_parents`, `session_completed_at`, `deleted_sessions`, `multi_agent_sessions`, `peer_owner`, `warnings`
  - `pub fn open_sqlite_readonly(path: &Path) -> Result<rusqlite::Connection, CoreError>` (uses `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` + `busy_timeout(Duration::from_secs(5))`)
  - `pub fn read_hub_data(db_path: &Path) -> Result<HubData, CoreError>`
  - `pub fn load_hub_messages(db_path: &Path, session_id: &str) -> Result<Vec<ChatMessage>, CoreError>`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/hub_reader.rs`**

Write tests using temporary SQLite files created with `rusqlite::Connection::open(...)` inside `std::env::temp_dir()` (cleaned up via `Drop` guard):
1. `missing_hub_db_returns_empty_data_with_warning`: non-existent path returns `Ok(data)` with empty collections and 1 warning.
2. `reads_needed_buckets_and_ignores_permission_and_corrupt_rows`: inserts valid rows for `project`, `hidden_project`, `session`, `session_title`, `session_project`, `session_pin`, `session_label_def`, `session_labels`, `session_group_def`, `session_group`, `session_lifecycle`, `session_parent`, `session_completed_at`, `deleted_session`, `session_agent_meta` (with `peerSessions`), PLUS a corrupt `permission` row (must NOT produce a warning because `permission` is excluded by `WHERE bucket IN (...)`) and a corrupt `session` row (produces 1 warning without aborting other valid rows).
3. `load_hub_messages_escapes_like_wildcards_and_prepends_branch_snapshots`: creates sessions `"s_1"` and `"sa1"` and `"s%1"`, inserts messages in `bucket = 'message'` (`s_1:0`, `s_1:2`, `sa1:0`, `s%1:0`) and `bucket = 'session_branch'` for `"s_1"` with 1 snapshot message; asserts `load_hub_messages(db, "s_1")` returns snapshot first followed by `"s_1"`'s 2 messages in ascending `step_index` order, with zero leakage from `"sa1"`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p agent-desk-core hub_reader`
Expected: FAIL with missing `read_hub_data` / `load_hub_messages`.

- [ ] **Step 3: Implement `open_sqlite_readonly`, `read_hub_data`, and `load_hub_messages` in `crates/core/src/hub_reader.rs`**

- `open_sqlite_readonly`: `Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)` + `conn.busy_timeout(Duration::from_secs(5))`.
- `read_hub_data`: if `!db_path.exists()`, return empty `HubData` with a warning; query `SELECT bucket, id, payload FROM kv_records WHERE bucket IN (...)` for the 15 buckets; parse each bucket's JSON payload matching Go's `internal/store/sqlite.go` shapes (`session_pin` → `{pinnedAt}`, `session_title` → `{title}`, `session_project` → `{workspacePath, projectName}`, `session_labels` → `{labelIds}`, `session_group` → `{groupId}`, `session_lifecycle` → `{state}`, `session_parent` → `{parentSessionId}`, `session_completed_at` → `{completedAt}`, `session_agent_meta` → `{peerSessions}`); record malformed payloads in `warnings`.
- `load_hub_messages`: escape `\`, `%`, `_` in `session_id` before appending `:%` with `ESCAPE '\'`; fetch `session_branch` row (if any, deserializing `snapshotMessages` with `is_branch_context = true`) and prepend before live `message` rows sorted by `step_index`. Skip legacy clipboard system messages (`role == "system"` containing `"Đã copy tin nhắn vào Clipboard trên Mac"`).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p agent-desk-core`
Expected: PASS (all existing tests + 3 new `hub_reader` tests).

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/lib.rs crates/core/src/hub_reader.rs
git commit -m "feat(core): add read-only hub.db reader and lazy message loader"
```

---

### Task 3: `AntigravityReader` — Summaries & Transcript Parser (`crates/core/src/antigravity.rs`)

**Files:**
- Create: `crates/core/src/antigravity.rs`
- Modify: `crates/core/src/lib.rs` (add `pub mod antigravity;`)

**Interfaces:**
- Consumes: `agent_desk_core::models::*`, `agent_desk_core::time_parse::*`, `agent_desk_core::hub_reader::open_sqlite_readonly`
- Produces (in `agent_desk_core::antigravity`):
  - `pub const STALE_NOT_FULLY_IDLE_WINDOW_MS: i64 = 10 * 60 * 1000;`
  - `pub struct ConversationSummary { pub conversation_id: String, pub title: String, pub primary_workspace_path: String, pub primary_project_name: String, pub status: SessionStatus, pub updated_at_ms: i64 }`
  - `pub fn parse_workspace_uris(raw: &str) -> (Vec<String>, String, String)`
  - `pub fn derive_summary_status(status: &str, not_fully_idle: bool, killed: bool, updated_at_ms: i64, now_ms: i64) -> SessionStatus`
  - `pub fn load_conversation_summaries(db_path: &Path, limit: usize, now_ms: i64) -> Result<Vec<ConversationSummary>, CoreError>`
  - `pub fn parse_transcript(transcript_path: &Path, session_id: &str) -> Result<Vec<ChatMessage>, CoreError>`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/antigravity.rs`**

Write 4 focused unit tests:
1. `parse_workspace_uris_decodes_file_urls_and_percent_encoding`: `["file:///Users/dev/My%20Project/"]` → `primary_workspace_path = "/Users/dev/My Project"`, `primary_project_name = "My Project"`.
2. `derive_summary_status_matches_go_rules_and_stale_window`: verifies `killed = true` → `Idle`, `CASCADE_RUN_STATUS_RUNNING` → `Running`, `CASCADE_RUN_STATUS_IDLE` + `not_fully_idle = true` at `now_ms - 5m` → `Running`, same at `now_ms - 11m` → `Idle`, `CASCADE_RUN_STATUS_ERROR` → `Error`, plain idle → `Idle`.
3. `load_conversation_summaries_supports_modern_and_legacy_schema_and_filters_subagents`: builds temp DBs with both 10-column (with `project_id`) and 9-column legacy schemas, includes a subagent row (`parent_conversation_id = "p1"`, `nesting_depth = 1`), asserts only top-level rows return sorted by `last_modified_time DESC`.
4. `parse_transcript_handles_user_request_step_reset_truncation_recovery_and_tools`: creates temp `transcript.jsonl` + sibling `transcript_full.jsonl` containing:
   - `USER_INPUT` with `<USER_REQUEST>hello world</USER_REQUEST>` (step 1)
   - `PLANNER_RESPONSE` with `thinking`, `content` truncated (`truncated_fields: ["content"]` + `<truncated 20 bytes>`) recovered from `transcript_full.jsonl`, and `tool_calls: [{"name": "read_file", "args": {"Path": "/tmp/foo.rs"}}]` (step 2)
   - `GENERIC` and `SYSTEM` rows (skipped)
   - A later `PLANNER_RESPONSE` whose raw `step_index` resets to `0` → effective step becomes `3` (does not overwrite step 1 or 2).

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p agent-desk-core antigravity`
Expected: FAIL with missing functions/types in `antigravity`.

- [ ] **Step 3: Implement `crates/core/src/antigravity.rs`**

Implement `parse_workspace_uris` (percent-decoding `%XX` hex bytes cleanly), `derive_summary_status`, `load_conversation_summaries` (handling integer/float/text columns for `not_fully_idle`, `killed`, `last_modified_time` via `rusqlite::types::ValueRef`), and `parse_transcript` (streaming lines with `BufReader`, `EffectiveStepTracker`, sibling `transcript_full.jsonl` recovery pass when any step is truncated, `<USER_REQUEST>` extraction, tool summary fallback when `content` is empty and `tool_name` is set).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p agent-desk-core`
Expected: PASS (all previous tests + 4 new `antigravity` tests).

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/lib.rs crates/core/src/antigravity.rs
git commit -m "feat(core): add read-only Antigravity summaries and transcript parser"
```

---

### Task 4: `WorkspaceLoader` — Merge Engine & Lazy Message Loader (`crates/core/src/workspace.rs`)

**Files:**
- Create: `crates/core/src/workspace.rs`
- Modify: `crates/core/src/lib.rs` (add `pub mod workspace;`)

**Interfaces:**
- Consumes: `agent_desk_core::{AppInfo, models::*, hub_reader::*, antigravity::*}`
- Produces (in `agent_desk_core::workspace`):
  - `pub struct WorkspacePaths { pub hub_db: PathBuf, pub antigravity_summaries_db: PathBuf, pub antigravity_brain_dir: PathBuf }`
  - `impl WorkspacePaths { pub fn from_home(home_dir: &Path) -> Self }`
  - `pub fn load_workspace_snapshot(paths: &WorkspacePaths, now_ms: i64) -> Result<WorkspaceSnapshot, CoreError>`
  - `pub fn load_session_messages(paths: &WorkspacePaths, session: &Session) -> Result<Vec<ChatMessage>, CoreError>`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/workspace.rs`**

Write 3 tests against temporary `WorkspacePaths`:
1. `merges_hub_and_summaries_with_precedence_overlays_and_filters`:
   - `hub.db` has: a stale `"running"` non-multi-agent Antigravity session `s-agy`, a multi-agent Antigravity session `s-multi` (listed in `session_agent_meta` with `peerSessions: ["s-peer"]`), a `cursor` (Grok Build) session `s-grok`, a deleted session `s-del`, a hidden project `"secret-proj"` with session `s-hidden`, a duplicate `agy-dup` matching `s-agy`'s `(project, title)`, plus overlays (`session_title`, `session_pin`, `session_labels`, `session_lifecycle`, `session_completed_at`) targeting `s-agy`.
   - `conversation_summaries.db` has `s-agy` as `CASCADE_RUN_STATUS_IDLE` (fresh title & idle status) and a summary-only session `s-new`.
   - Asserts: `s-agy` gets `Idle` status from summary + custom title/pin/label/lifecycle/completed_at overlays from `hub.db`; `s-multi` and `s-grok` survive; `s-peer`, `s-del`, `s-hidden`, `agy-dup` are excluded; `projects` includes merged non-hidden projects sorted by name.
2. `load_session_messages_prefers_transcript_for_antigravity_and_falls_back_to_hub`:
   - Antigravity session with `transcript.jsonl` returns parsed transcript messages.
   - Antigravity session without `transcript.jsonl` falls back to `hub.db` messages.
   - OpenCode/Cursor/Devin session reads directly from `hub.db`.
3. `load_workspace_snapshot_handles_missing_both_databases_gracefully`: empty temp dir returns `Ok(snapshot)` with empty `sessions`/`projects` and non-empty `warnings`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p agent-desk-core workspace`
Expected: FAIL with missing `WorkspacePaths` / `load_workspace_snapshot`.

- [ ] **Step 3: Implement `crates/core/src/workspace.rs`**

Implement `WorkspacePaths::from_home` (`home.join(".agent-manager").join("hub.db")`, `home.join(".gemini/antigravity/conversation_summaries.db")`, `home.join(".gemini/antigravity/brain")`), `load_workspace_snapshot` following exact spec merge precedence (Section 5.1), and `load_session_messages`.

- [ ] **Step 4: Run full workspace tests**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace`
Expected: PASS across all crates (`agent-desk-core` tests all green, `agent-desk-server` 4 green, `agent-desk-app` 2 green).

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/lib.rs crates/core/src/workspace.rs
git commit -m "feat(core): add unified read-only workspace snapshot and lazy message loader"
```

---

## Phase 1B — `crates/app` 3-Column Pure-GPUI Desktop UI

### Task 5: Pure UI State (`crates/app/src/state.rs`)

**Files:**
- Create: `crates/app/src/state.rs`
- Modify: `crates/app/src/main.rs` (add `mod state;`)

**Interfaces:**
- Consumes: `agent_desk_core::models::*`
- Produces (in `crates/app/src/state.rs`):
  - `pub const DEFAULT_VISIBLE_MESSAGES: usize = 30;`
  - `pub struct ProjectEntry { pub name: String, pub session_count: usize }`
  - `pub struct PartitionedSessions<'a> { pub pinned: Vec<&'a Session>, pub active: Vec<&'a Session>, pub recent: Vec<&'a Session> }`
  - `pub struct WorkspaceState`:
    - `pub fn new(snapshot: WorkspaceSnapshot) -> Self`
    - `pub fn from_error(message: String) -> Self`
    - `pub fn replace_snapshot(&mut self, snapshot: WorkspaceSnapshot)` (clears `messages_by_session`, preserves valid selection or picks default)
    - `pub fn project_entries(&self) -> Vec<ProjectEntry>`
    - `pub fn lifecycle_counts(&self) -> [(SessionLifecycleState, usize); 4]` (scoped to `selected_project`)
    - `pub fn label_counts(&self) -> Vec<(&SessionLabel, usize)>` (scoped to `selected_project`)
    - `pub fn has_active_filters(&self) -> bool`
    - `pub fn filtered_sessions(&self) -> Vec<&Session>`
    - `pub fn partitioned_sessions(&self) -> PartitionedSessions<'_>` (pinned by `pinned_at_ms` desc; active [`Running`/`WaitingPermission`] by `updated_at_ms` desc; recent by `updated_at_ms` desc)
    - `pub fn select_default_session(&mut self)`
    - `pub fn select_session(&mut self, session_id: String)` (resets `visible_message_limit` to `DEFAULT_VISIBLE_MESSAGES`)
    - `pub fn active_session(&self) -> Option<&Session>`
    - `pub fn set_messages(&mut self, session_id: String, messages: Vec<ChatMessage>)`
    - `pub fn visible_messages(&self) -> (&[ChatMessage], usize)` (returns tail slice up to `visible_message_limit` + hidden older count)
    - `pub fn load_more_messages(&mut self)` (`saturating_add(DEFAULT_VISIBLE_MESSAGES)`)
    - `pub fn select_project(&mut self, project: Option<String>)`
    - `pub fn toggle_lifecycle(&mut self, lc: SessionLifecycleState)`
    - `pub fn toggle_label(&mut self, label_id: String)`
    - `pub fn toggle_only_active(&mut self)`
    - `pub fn toggle_sidebar(&mut self)`
    - `pub fn clear_filters(&mut self)`
    - `pub fn toggle_thinking(&mut self, message_id: &str)`
    - `pub fn toggle_tool(&mut self, message_id: &str)`
    - `pub fn toggle_all_thinking(&mut self)`
    - `pub fn is_thinking_expanded(&self, message_id: &str) -> bool`
    - `pub fn is_tool_expanded(&self, message_id: &str) -> bool`
  - `pub fn format_relative_time(timestamp_ms: i64, now_ms: i64) -> String`

- [ ] **Step 1: Write failing unit tests in `crates/app/src/state.rs` and add `mod state;` in `crates/app/src/main.rs`**

Write 4 tests covering:
1. `projects_lifecycle_and_label_counts_scope_to_selected_project`
2. `partitions_pinned_active_and_recent_in_descending_order_and_selects_default`
3. `message_pagination_slices_tail_and_loads_more_with_saturation`
4. `toggles_filters_thinking_tools_and_formats_relative_time` (covering `0`, future timestamps, seconds → `"Vừa xong"`, minutes → `"5p"`, hours → `"2g"`, days → `"3 ngày"`).

- [ ] **Step 2: Run test to verify it fails**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app state`
Expected: FAIL with missing `WorkspaceState` / `format_relative_time`.

- [ ] **Step 3: Implement `crates/app/src/state.rs`**

Implement `WorkspaceState` and `format_relative_time` cleanly without any `gpui` imports.

- [ ] **Step 4: Run tests to verify they pass**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app`
Expected: PASS (all `state` tests + existing Stage 0 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/main.rs crates/app/src/state.rs
git commit -m "feat(app): add pure WorkspaceState for 3-column filtering and pagination"
```

---

### Task 6: 3-Column Pure-GPUI View (`crates/app/src/view.rs`)

**Files:**
- Modify: `crates/app/src/view.rs`
- Modify: `crates/app/src/main.rs` (update `cx.open_window` constructor call to `AgentDeskView::new(paths, window, cx)`)

**Interfaces:**
- Consumes: `agent_desk_core::{AppInfo, models::*, workspace::*}`, `crate::state::*`, `gpui` (`0.2.2`)
- Produces (in `crates/app/src/view.rs`):
  - `pub struct AgentDeskView` with:
    - `pub fn new(paths: WorkspacePaths, window: &mut Window, cx: &mut Context<Self>) -> Self` (creates `focus_handle: cx.focus_handle()`, focuses it via `window.focus(&focus_handle)`, loads initial `WorkspaceSnapshot` + active session messages lazily)
    - `pub fn reload(&mut self, cx: &mut Context<Self>)`
    - `pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>)`
    - `impl Render for AgentDeskView` rendering the 3-column layout (`Sidebar 240px` | `Inbox 320px` | `Chat Stream flex_1`) with independent `ScrollHandle`s and `.track_focus(&self.focus_handle)`.

- [ ] **Step 1: Write unit tests for pure view helpers (`label_color_rgb`, `status_badge_meta`, `tool_summary_text`) in `crates/app/src/view.rs`**

Test:
- All 8 label colors (`blue`, `red`, `purple`, `amber`, `green`, `teal`, `pink`, `slate`) plus unknown fallback color.
- All 4 `SessionStatus` labels (`Đang chạy`, `Cần duyệt`, `Sẵn sàng`, `Lỗi`).
- `tool_summary_text(tool_name, tool_args)` truncating long JSON args safely by UTF-8 char boundary (Vietnamese text must never panic on byte-slice!).

- [ ] **Step 2: Run test to verify it fails**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app view::tests`
Expected: FAIL with missing helper functions.

- [ ] **Step 3: Implement `AgentDeskView` 3-column GPUI layout and helpers in `crates/app/src/view.rs`, and update window creation in `crates/app/src/main.rs`**

- Replace Stage 0 counter view with `AgentDeskView { paths, state, focus_handle, sidebar_scroll, inbox_scroll, chat_scroll }`.
- Helper `now_epoch_ms() -> i64` using `SystemTime::now().duration_since(UNIX_EPOCH)`.
- `ensure_active_session_messages(&mut self)`: loads via `load_session_messages(&self.paths, session)` only when `active_session` is not yet in `self.state.messages_by_session`.
- `render_sidebar`: `240px` dark rail (`#18181b`, right border `#27272a`), `52px` header (`Agent Desk` + `Tải lại` button), independent `overflow_y_scroll().track_scroll(&self.sidebar_scroll)`, sections: `Tất cả phiên`, `Dự án`, `Vòng đời` (`active`/`on_hold`/`complete`/`dropped`), `Nhãn` (color dot + name + count).
- `render_inbox`: `320px` column (`#111113`, right border `#27272a`), `52px` header (sidebar expand button when collapsed, `Tất cả` | `Đang chạy` buttons, `Xóa lọc` when filtered), independent `overflow_y_scroll().track_scroll(&self.inbox_scroll)`, 3 sections (`Đã ghim`, `Đang hoạt động`, `Gần đây`), session cards showing title, project, agent `display_name()`, status pill, relative time, and label chips.
- `render_chat`: `flex_1()` column (`#09090b`), `52px` header (title, `project · agent · model`, lifecycle badge, `Thinking` global toggle), warning/error strip when non-empty, independent `overflow_y_scroll().track_scroll(&self.chat_scroll)`:
  - Empty states for no selected session / no messages.
  - `Tải thêm tin nhắn cũ (N)` button when `hidden_older > 0`.
  - Message bubbles distinguishing `user` / `assistant` / `system`, attachment filename chips (`[file] name`), per-message collapsible `Thinking` block, and compact `[Tool] <name>` card expanding raw `tool_args` on click.
- Update `crates/app/src/main.rs` to resolve `home_dir` (`std::env::var_os("HOME")`, fallback `"."`) into `WorkspacePaths::from_home(&home_dir)` and open the `1280×820` window with `AgentDeskView::new(paths, window, cx)`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace`
Expected: PASS (0 errors, 0 warnings).

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/view.rs crates/app/src/main.rs
git commit -m "feat(app): implement 3-column pure-GPUI workspace view"
```

---

### Task 7: macOS Menu, Keybindings (`Cmd+Q/W/R/B`) & Full Verification (`crates/app/src/main.rs`, `crates/app/src/view.rs`)

**Files:**
- Modify: `crates/app/src/main.rs`
- Modify: `crates/app/src/view.rs` (attach `.key_context("AgentDesk")` and `.on_action(...)` handlers for `ReloadWorkspace`, `ToggleSidebar`, `CloseWindow`)

**Interfaces:**
- Consumes: `crate::view::AgentDeskView`, `gpui` (`actions!`, `KeyBinding`, `Menu`, `MenuItem`)
- Produces: macOS native menu bar and `Cmd+Q` / `Cmd+W` / `Cmd+R` / `Cmd+B` keybindings active immediately on launch.

- [ ] **Step 1: Wire actions, macOS menu bar, and keybindings in `crates/app/src/main.rs` and `crates/app/src/view.rs`**

- Define `gpui::actions!(agent_desk, [Quit, CloseWindow, ReloadWorkspace, ToggleSidebar]);` in `crates/app/src/view.rs` (or `main.rs` and import in `view.rs`).
- Bind `cmd-q` → `Quit`, `cmd-w` → `CloseWindow`, `cmd-r` → `ReloadWorkspace`, `cmd-b` → `ToggleSidebar` via `cx.bind_keys(...)`.
- Register `cx.set_menus(...)` with an `"Agent Desk"` menu (`Reload Workspace`, `Toggle Sidebar`, `MenuItem::separator()`, `Close Window`, `Quit Agent Desk`) and global `cx.on_action(|_: &Quit, cx| cx.quit())`.
- On `AgentDeskView`'s root `div()`, attach `.key_context("AgentDesk")`, `.on_action(cx.listener(|this, _: &ReloadWorkspace, _, cx| this.reload(cx)))`, `.on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))`, and `.on_action(|_: &CloseWindow, window, _| window.remove_window())`.

- [ ] **Step 2: Run all 4 mandatory `AGENTS.md` quality gates**

Run:
```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
```
Expected: ALL 4 commands exit `0` with 0 errors and 0 warnings.

- [ ] **Step 3: Commit**

```bash
git add crates/app/src/main.rs crates/app/src/view.rs
git commit -m "feat(app): add macOS menu bar and Cmd+Q/W/R/B shortcuts"
```
