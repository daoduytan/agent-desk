# Script Runner & Script Library Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a shared 0-token shell script runner and inline script library stored in `state.db`, wired into manual project execution (with explicit "Nhờ agent sửa" error handoff), `WorkflowStepKind::RunScript`, and `AutomationActionKind::Script`.

**Architecture:** A new `crates/core/src/scripts/` module owns `ScriptDefinition`, `ScriptRunRequest`, `ScriptRunResult`, `kv_records` CRUD via `SettingsStore`, and bounded-output/timeout subprocess execution via `sh -c`. Workflow and Automation engines invoke the same `run_script` function off-mutex without spawning LLM sessions. `crates/server/` gets minimal exhaustive-match compatibility updates, and `crates/app/` adds pure `scripts_state.rs` + GPUI `scripts_view.rs` plus step/action pickers.

**Tech Stack:** Rust Edition 2024, `serde`/`serde_json`, `rusqlite` via `SettingsStore`, `std::process::Command` with reader threads and timeout polling, GPUI (`agent-desk-app`).

**Spec:** [2026-12-26-script-runner-design.md](../specs/2026-12-26-script-runner-design.md)

## Global Constraints

- Rust Edition `2024`, Cargo Workspace `resolver = "2"`, zero new external dependencies.
- `crates/core` MUST NOT depend on `gpui` or HTTP/WebSocket crates (`axum`, `hyper`, ...).
- Store inline definitions in `state.db` `kv_records` under bucket `"script_definitions"`; `workspace_path == ""` means global, non-empty means project-scoped.
- Default timeout is `60` seconds, clamped to `1..=3600`.
- Cap each of `stdout` and `stderr` to `32 KiB` (`32 * 1024` bytes), keeping the tail and setting `truncated = true` if exceeded.
- Never insert script output into chat timeline automatically and never call an LLM automatically on failure.
- Preserve existing `WorkflowStepKind::EvaluateResult` behavior and backward compatibility for legacy JSON payloads missing new fields.
- Avoid `unwrap()`/`expect()` in production code (tests only); use saturating arithmetic for counters/indices.
- Final gate: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` (0 errors, 0 warnings).

## Review Focus

1. **Large noisy output causing pipe deadlock or OOM** — A script writing > 128 KiB to both `stdout` and `stderr` simultaneously must not deadlock the child process and must return only the last `32 KiB` per stream with `truncated == true` (pinned in Task 2).
2. **Non-UTF-8 bytes in command output** — A script emitting arbitrary invalid UTF-8 bytes must not panic; output is decoded lossily via `from_utf8_lossy` and tail-sliced on UTF-8 char boundaries (pinned in Task 2).
3. **Timeout with hanging command** — A script running `sleep 10` with `timeout_secs: 1` must be killed, reaped, and return `ScriptRunStatus::TimedOut` without blocking the caller beyond ~2s (pinned in Task 2).
4. **Legacy JSON payloads missing script fields** — Deserializing pre-existing `WorkflowStepSpec` and `AutomationAction` JSON without `scriptId`/`scriptCommand`/`scriptTimeoutSecs` must succeed with empty/default values (pinned in Tasks 3 & 4).
5. **Missing or deleted `script_id` reference** — Running a Workflow step or Automation action referencing a deleted `script_id` with empty `script_command` must fail cleanly with a descriptive error instead of panicking or silently passing (pinned in Tasks 3 & 4).

---

## File Structure

- **Create:** `crates/core/src/scripts/mod.rs` — Module re-exports and `ScriptError`.
- **Create:** `crates/core/src/scripts/models.rs` — `ScriptDefinition`, `ScriptRunRequest`, `ScriptRunStatus`, `ScriptRunResult`, normalization, `format_agent_handoff_prompt`.
- **Create:** `crates/core/src/scripts/store.rs` — `kv_records` CRUD via `SettingsStore` (`SCRIPT_DEFINITIONS_BUCKET = "script_definitions"`).
- **Create:** `crates/core/src/scripts/runner.rs` — `run_script(&ScriptRunRequest) -> ScriptRunResult` with bounded tail buffers, dual reader threads, timeout kill/reap, and `resolve_command`.
- **Modify:** `crates/core/src/lib.rs` — Export `pub mod scripts;`.
- **Modify:** `crates/core/src/workflow/models.rs` — Add `WorkflowStepKind::RunScript` and `script_id`, `script_command`, `script_timeout_secs` on `WorkflowStepSpec`.
- **Modify:** `crates/core/src/workflow/engine.rs` — Execute `WorkflowStepKind::RunScript` off-mutex using `scripts::run_script`.
- **Modify:** `crates/core/src/workflow/controls.rs`, `crates/core/src/workflow/dag.rs`, `crates/core/src/workflow/store.rs` — Handle `WorkflowStepKind::RunScript` in exhaustive matches.
- **Modify:** `crates/core/src/automation/models.rs` — Add `AutomationActionKind::Script` and `script_id`, `script_command`, `script_timeout_secs` on `AutomationAction`.
- **Modify:** `crates/core/src/automation/engine.rs` — Execute `AutomationActionKind::Script` without creating an LLM session and record outcome on `AutomationRun`.
- **Modify:** `crates/server/src/workflow_bridge.rs`, `crates/server/src/feature_routes.rs`, `crates/server/src/runtime.rs` — Update exhaustive matches for `RunScript` and `Script`.
- **Create:** `crates/app/src/scripts_state.rs` — Pure state for script library, workspace filter, editor form, active run state, last `ScriptRunResult`, and handoff prompt trigger.
- **Create:** `crates/app/src/scripts_view.rs` — GPUI view for listing/running/creating/editing/deleting scripts and displaying run output with **"Nhờ agent sửa"** button on failure.
- **Modify:** `crates/app/src/main.rs` (or module registry) and existing navigation/spotlight hooks in `crates/app/src/view.rs` / `state.rs` — Wire `Scripts` panel/modal access.
- **Modify:** `crates/app/src/workflow_state.rs`, `crates/app/src/workflow_view.rs`, `crates/app/src/dag_canvas_state.rs`, `crates/app/src/automation_state.rs`, `crates/app/src/automation_view.rs` — Add `RunScript` / `Script` pickers and inline command inputs.

---

### Task 1: Core Script Models & SQLite Store (`crates/core/src/scripts/`)

**Files:**
- Create: `crates/core/src/scripts/mod.rs`
- Create: `crates/core/src/scripts/models.rs`
- Create: `crates/core/src/scripts/store.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: `crate::settings_store::SettingsStore`, `crate::models::CoreError`.
- Produces:
  - `pub const SCRIPT_DEFINITIONS_BUCKET: &str = "script_definitions";`
  - `pub const DEFAULT_SCRIPT_TIMEOUT_SECS: u64 = 60;`
  - `pub const MIN_SCRIPT_TIMEOUT_SECS: u64 = 1;`
  - `pub const MAX_SCRIPT_TIMEOUT_SECS: u64 = 3600;`
  - `pub const MAX_SCRIPT_OUTPUT_BYTES: usize = 32 * 1024;`
  - `pub struct ScriptDefinition { pub id: String, pub name: String, pub description: String, pub command: String, pub workspace_path: String, pub timeout_secs: u64, pub env: BTreeMap<String, String>, pub created_at: String, pub updated_at: String }`
  - `impl ScriptDefinition { pub fn normalize(&self) -> Result<Self, ScriptError>; pub fn is_global(&self) -> bool; pub fn matches_workspace(&self, workspace_path: &str) -> bool; }`
  - `pub enum ScriptRunStatus { Succeeded, Failed, TimedOut, SpawnError }`
  - `pub struct ScriptRunRequest { pub script_id: Option<String>, pub command_override: Option<String>, pub cwd: PathBuf, pub timeout_secs: u64, pub extra_env: BTreeMap<String, String> }`
  - `pub struct ScriptRunResult { pub script_id: String, pub command: String, pub cwd: String, pub status: ScriptRunStatus, pub exit_code: Option<i32>, pub stdout: String, pub stderr: String, pub truncated: bool, pub duration_ms: u64, pub started_at: String, pub finished_at: String }`
  - `impl ScriptRunResult { pub fn is_success(&self) -> bool; pub fn format_agent_handoff_prompt(&self, script_name: &str) -> String; }`
  - `pub fn list_scripts(store: &SettingsStore) -> Result<Vec<ScriptDefinition>, ScriptError>`
  - `pub fn list_scripts_for_workspace(store: &SettingsStore, workspace_path: &str) -> Result<Vec<ScriptDefinition>, ScriptError>`
  - `pub fn get_script(store: &SettingsStore, id: &str) -> Result<Option<ScriptDefinition>, ScriptError>`
  - `pub fn upsert_script(store: &SettingsStore, def: &ScriptDefinition) -> Result<ScriptDefinition, ScriptError>`
  - `pub fn delete_script(store: &SettingsStore, id: &str) -> Result<(), ScriptError>`

- [ ] **Step 1: Write failing unit tests in `models.rs` and `store.rs`**
  - Test `normalize` rejects empty `name` or empty `command`, defaults `timeout_secs == 0` to `60`, and clamps `timeout_secs > 3600` to `3600`.
  - Test `format_agent_handoff_prompt` includes script name, `cwd`, `exit_code`, command, `stdout`, and `stderr`.
  - Test `store` CRUD on a temp `SettingsStore`: `upsert_script`, `get_script`, `list_scripts`, `list_scripts_for_workspace` (returns global + matching workspace only), and `delete_script`.

- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo test -p agent-desk-core scripts::`
  - Expected: FAIL (module does not exist).

- [ ] **Step 3: Implement `mod.rs`, `models.rs`, `store.rs` and export `pub mod scripts;` in `crates/core/src/lib.rs`**
  - Follow `serde(rename_all = "camelCase", default)` convention used in `automation/models.rs` and `workflow/models.rs`.
  - `list_scripts` sorts deterministically by `(is_global descending, name lowercase, id)`.
  - `upsert_script` validates via `normalize()` and generates a unique `id` if empty.

- [ ] **Step 4: Run tests to verify pass**
  - Run: `cargo test -p agent-desk-core scripts::`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  - `git add crates/core/src/scripts/mod.rs crates/core/src/scripts/models.rs crates/core/src/scripts/store.rs crates/core/src/lib.rs`
  - `git commit -m "feat(core): add script definition models and kv_records store"`

---

### Task 2: Bounded Subprocess Script Runner (`crates/core/src/scripts/runner.rs`)

**Files:**
- Create: `crates/core/src/scripts/runner.rs`
- Modify: `crates/core/src/scripts/mod.rs`

**Interfaces:**
- Consumes: `ScriptRunRequest`, `ScriptRunResult`, `ScriptRunStatus`, `ScriptDefinition`, `MAX_SCRIPT_OUTPUT_BYTES`, `MIN_SCRIPT_TIMEOUT_SECS`, `MAX_SCRIPT_TIMEOUT_SECS`, `DEFAULT_SCRIPT_TIMEOUT_SECS`.
- Produces:
  - `pub fn run_script(req: &ScriptRunRequest) -> ScriptRunResult`
  - `pub fn resolve_script_request(store: &SettingsStore, script_id: &str, command_override: &str, cwd: &Path, timeout_override: Option<u64>) -> Result<(ScriptRunRequest, String), ScriptError>`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/scripts/runner.rs`**
  - `run_script_succeeds_and_captures_stdout`: runs `printf "ok"` → `Succeeded`, `exit_code == Some(0)`, `stdout == "ok"`, `truncated == false`.
  - `run_script_failure_captures_exit_code_and_stderr`: runs `echo boom >&2; exit 7` → `Failed`, `exit_code == Some(7)`, `stderr.contains("boom")`.
  - `run_script_timeout_kills_process`: runs `sleep 10` with `timeout_secs: 1` → `TimedOut`, completes in `< 4s`.
  - `run_script_caps_large_output_and_keeps_tail`: emits `> 128 KiB` to stdout + stderr ending with `MARKER_END` → does not deadlock, `stdout.len() <= MAX_SCRIPT_OUTPUT_BYTES`, `stdout.ends_with("MARKER_END")`, `truncated == true`.
  - `run_script_handles_invalid_utf8_without_panic`: runs `printf '\xff\xfeok'` → `Succeeded`, `stdout.contains("ok")`.
  - `run_script_invalid_cwd_returns_spawn_error`: nonexistent `cwd` → `SpawnError`, `exit_code == None`.
  - `resolve_script_request_missing_id_returns_error`: nonexistent `script_id` with empty `command_override` → `Err(ScriptError::NotFound(_))`.

- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo test -p agent-desk-core scripts::runner::`
  - Expected: FAIL (module not defined).

- [ ] **Step 3: Implement `runner.rs` and export from `scripts/mod.rs`**
  - Use a `TailBuffer` (`VecDeque<u8>` or sliding `Vec<u8>` capped at `MAX_SCRIPT_OUTPUT_BYTES`) read on two dedicated `std::thread::spawn` reader threads so pipes never fill and deadlock.
  - Poll `child.try_wait()` with short sleep (`25ms`) until `deadline`; on timeout call `child.kill()` then `child.wait()`.
  - Apply `req.extra_env` via `.envs(&req.extra_env)`.
  - Decode tail bytes with `String::from_utf8_lossy` and report `truncated = stdout_trunc || stderr_trunc`.

- [ ] **Step 4: Run tests to verify pass**
  - Run: `cargo test -p agent-desk-core scripts::`
  - Expected: PASS (remember `NotificationTimeoutSeconds` and `BypassSandbox: false` first).

- [ ] **Step 5: Commit**
  - `git add crates/core/src/scripts/runner.rs crates/core/src/scripts/mod.rs`
  - `git commit -m "feat(core): add bounded timeout script runner"`

---

### Task 3: Workflow Integration (`WorkflowStepKind::RunScript`)

**Files:**
- Modify: `crates/core/src/workflow/models.rs`
- Modify: `crates/core/src/workflow/engine.rs`
- Modify: `crates/core/src/workflow/controls.rs`
- Modify: `crates/core/src/workflow/dag.rs`
- Modify: `crates/core/src/workflow/store.rs`

**Interfaces:**
- Consumes: `crate::scripts::{resolve_script_request, run_script, ScriptRunResult}`.
- Produces:
  - `WorkflowStepKind::RunScript` (`as_str() -> "run_script"`, serde `"run_script"`)
  - Fields on `WorkflowStepSpec`: `pub script_id: String`, `pub script_command: String`, `pub script_timeout_secs: Option<u64>` (all `serde(default)`).

- [ ] **Step 1: Write failing unit tests**
  - Serde round-trip test for `WorkflowStepKind::RunScript` and new `WorkflowStepSpec` fields.
  - Backward-compatibility test deserializing legacy `WorkflowStepSpec` JSON without `scriptId`/`scriptCommand`/`scriptTimeoutSecs`.
  - Validation test rejecting `RunScript` when both `script_id` and `script_command` are empty.
  - Engine test executing a `RunScript` step (both success passing stdout summary and failure / missing `script_id` marking step failed without calling an LLM runner).

- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo test -p agent-desk-core workflow::models::`
  - Expected: FAIL (`RunScript` variant not found).

- [ ] **Step 3: Implement `RunScript` in `workflow/models.rs`, `engine.rs`, `controls.rs`, `dag.rs`, `store.rs`**
  - Execute `run_script` on the background worker **after releasing** the engine mutex.
  - Do not touch `WorkflowStepKind::EvaluateResult` behavior.

- [ ] **Step 4: Run tests to verify pass**
  - Run: `cargo test -p agent-desk-core workflow::`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  - `git add crates/core/src/workflow/`
  - `git commit -m "feat(core): add RunScript step kind to workflow engine"`

---

### Task 4: Automation Integration (`AutomationActionKind::Script`)

**Files:**
- Modify: `crates/core/src/automation/models.rs`
- Modify: `crates/core/src/automation/engine.rs`

**Interfaces:**
- Consumes: `crate::scripts::{resolve_script_request, run_script, ScriptRunResult}`.
- Produces:
  - `AutomationActionKind::Script` (`as_str() -> "script"`, serde `"script"`)
  - Fields on `AutomationAction`: `pub script_id: String`, `pub script_command: String`, `pub script_timeout_secs: Option<u64>` (all `serde(default)`).

- [ ] **Step 1: Write failing unit tests**
  - Serde round-trip for `AutomationActionKind::Script`.
  - Backward-compatibility test deserializing legacy `AutomationAction` JSON without script fields.
  - Validation test rejecting `Script` action when both `script_id` and `script_command` are empty.
  - Engine dispatch test: `AutomationActionKind::Script` succeeds (no LLM session created, run status succeeded + output summary recorded) and fails cleanly on non-zero exit / missing `script_id`.

- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo test -p agent-desk-core automation::models::`
  - Expected: FAIL (`Script` variant not found).

- [ ] **Step 3: Implement `AutomationActionKind::Script` in `automation/models.rs` and `automation/engine.rs`**
  - Resolve `cwd` from `action.workspace_path` and execute `scripts::run_script` off-mutex without spawning an agent session.
  - Write formatted status/exit_code/tail output to `AutomationRun`.

- [ ] **Step 4: Run tests to verify pass**
  - Run: `cargo test -p agent-desk-core automation::`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  - `git add crates/core/src/automation/`
  - `git commit -m "feat(core): add Script action kind to automation engine"`

---

### Task 5: Server Exhaustive-Match Compatibility (`crates/server/`)

**Files:**
- Modify: `crates/server/src/workflow_bridge.rs`
- Modify: `crates/server/src/feature_routes.rs`
- Modify: `crates/server/src/runtime.rs`
- Modify: `crates/core/src/feature/compiler.rs`, `crates/core/src/feature/manager.rs` (if exhaustive matches exist)

**Interfaces:**
- Consumes: `WorkflowStepKind::RunScript`, `AutomationActionKind::Script`.
- Produces: Clean compilation and accurate `"run_script"` / `"script"` serialization across `agent-desk-server`.

- [ ] **Step 1: Check compiler errors in `agent-desk-server` and `agent-desk-core`**
  - Run: `cargo check -p agent-desk-server --all-targets`
  - Expected: Reports any non-exhaustive matches on `WorkflowStepKind` or `AutomationActionKind`.

- [ ] **Step 2: Update all affected matches minimally (no new HTTP/PWA routes)**
  - Preserve existing API contracts; handle `RunScript` and `Script` with clear display/pass-through behavior.

- [ ] **Step 3: Verify `agent-desk-server` builds and passes tests**
  - Run: `cargo test -p agent-desk-server`
  - Expected: PASS with 0 errors.

- [ ] **Step 4: Commit**
  - `git add crates/server/ crates/core/src/feature/`
  - `git commit -m "chore(server): handle RunScript and Script enum variants"`

---

### Task 6: GPUI Script Library UI, Pickers & Final Verification (`crates/app/`)

**Files:**
- Create: `crates/app/src/scripts_state.rs`
- Create: `crates/app/src/scripts_view.rs`
- Modify: `crates/app/src/main.rs` (module registration)
- Modify: `crates/app/src/view.rs`, `crates/app/src/state.rs` (panel/modal toggle & Spotlight action + "Nhờ agent sửa" handoff into active session composer)
- Modify: `crates/app/src/workflow_state.rs`, `crates/app/src/workflow_view.rs`, `crates/app/src/dag_canvas_state.rs` (add `RunScript` kind option + script selector / inline command input)
- Modify: `crates/app/src/automation_state.rs`, `crates/app/src/automation_view.rs` (add `Script` action kind option + script selector / inline command input)

**Interfaces:**
- Consumes: `agent_desk_core::scripts::*`, `WorkflowStepKind::RunScript`, `AutomationActionKind::Script`.
- Produces:
  - Pure `ScriptsState` struct in `scripts_state.rs` (testable without GPU): script list, workspace filter, form state (create/edit/delete), running flag, last `ScriptRunResult`, `build_fix_handoff_prompt(&self) -> Option<String>`.
  - `ScriptsView` renderer in `scripts_view.rs` wired into `AgentDeskView`.

- [ ] **Step 1: Write failing unit tests in `crates/app/src/scripts_state.rs`**
  - Filter returns global + current workspace scripts only.
  - Form validation catches empty name/command.
  - `build_fix_handoff_prompt()` returns `None` on `Succeeded` and `Some(prompt)` containing `exit_code` and `stderr` on `Failed`/`TimedOut`.

- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo test -p agent-desk-app scripts_state::`
  - Expected: FAIL (module not defined).

- [ ] **Step 3: Implement `scripts_state.rs` and `scripts_view.rs`, wire into `AgentDeskView`, Workflow, and Automation UIs**
  - Follow `AGENTS.md`: pure state struct separate from `gpui::Render`.
  - On failure (`!result.is_success()`), show **"Nhờ agent sửa"** button which populates the active session composer with `format_agent_handoff_prompt` (user decides whether to send).
  - Run scripts on background thread so GPUI UI stays responsive.

- [ ] **Step 4: Run full workspace verification gate**
  - Run:
    ```bash
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace
    cargo build --bin agent-desk
    ```
  - Expected: 0 errors, 0 warnings across all 4 commands.

- [ ] **Step 5: Commit**
  - `git add crates/app/`
  - `git commit -m "feat(app): add GPUI script library runner and workflow/automation pickers"`
