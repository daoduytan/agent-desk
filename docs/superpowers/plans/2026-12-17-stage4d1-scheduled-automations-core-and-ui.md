# Stage 4D-1 — Scheduled Automations (Core Scheduler, Server API/Push & Core UI) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the shared `AutomationEngine` scheduler in `crates/core`, safe read-only `hub.db` overlay + writable `state.db` persistence, full REST/WS/Push & session-delete guards in `crates/server`, and the `Schedules` tab + core Create/Edit job UI on both Desktop GPUI (`crates/app`) and Mobile PWA (`web/`).

**Architecture:** `agent-desk-core` owns all automation models, local-time schedule math (`LocalCalendar` backed by `libc` on macOS and `FixedOffsetCalendar` in tests), `state.db`/`hub.db` overlay storage, and a pure-Rust `AutomationEngine` (`std::thread` + `Mutex` + `Condvar`) that delegates workflow runs and follow-up chains directly to `WorkflowEngine`. `agent-desk-server` owns the single `Arc<AutomationEngine>` inside `EmbeddedServerHandle`, wires ACP/Hook/AutoApprove/Push/WS bridges, exposes `/api/automations*`, and shares the engine instance with `agent-desk-app` (GPUI) while serving the rebuilt `web/dist/` PWA.

**Tech Stack:** Rust 2024 workspace (`agent-desk-core`, `agent-desk-server`, `agent-desk-app`), `rusqlite`, `serde`/`serde_json`, `libc` (already locked at `0.2.191`), `axum`, `tokio`, `gpui 0.2.2`, React 19 + TypeScript + Vite (`web/`), Node 24 built-in `node --test`.

**Spec:** [docs/superpowers/specs/2026-12-17-stage4d1-scheduled-automations-core-and-ui-design.md](../specs/2026-12-17-stage4d1-scheduled-automations-core-and-ui-design.md)

## Global Constraints

- **Zero new external downloads:** Do NOT add any crate outside `Cargo.lock` or any npm package outside `web/package-lock.json`. Reuse `libc = "0.2"` (already locked at `0.2.191` in `Cargo.lock`) in `[workspace.dependencies]` and `crates/core/Cargo.toml`.
- **Strict crate boundaries:** `crates/core` MUST NOT depend on `tokio`, `axum`, `reqwest`, `chrono`, or `gpui`; `crates/server` MUST NOT depend on `gpui`.
- **Read-only legacy DB:** Never write to `~/.agent-manager/hub.db`. Every write, tombstone, run record, and startup reconciliation goes strictly to `~/.agent-desk/state.db`.
- **Single engine instance:** Only `EmbeddedServerHandle` owns/runs `AutomationEngine`; Desktop GPUI consumes `server_handle.automation_engine()` and shows an unavailable notice when `server_handle.is_none()`.
- **Lock safety & error handling:** Never hold `AutomationEngine` mutex across `AutomationSessionRunner`, `AutomationWorkflowStarter`, `AutomationNotifier`, or `AutoApproveManager` sweep calls. No `.unwrap()`/`.expect()` in production code; use saturating/checked arithmetic.
- **UI constraints:** No `window.confirm()`/`window.prompt()` in `web/`; preserve Vietnamese IME composition handling in GPUI modals; keep pure UI state testable without GPU.
- **macOS Xcode note:** Prefix `cargo` commands with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if `xcode-select` points to CommandLineTools, and run socket/cargo tests with `BypassSandbox: true` if sandbox blocks localhost TCP or `/var/db/xcode_select_link`.

## Review Focus

1. **Stale `Dispatching` runs in read-only `hub.db`:** Must coerce in memory on read to `Failed` (`"Interrupted in legacy hub.db"`) without writing to `state.db` or clearing `imported_from_hub = true`, so `DELETE /api/sessions/{id}` is never permanently locked. *(Pinned in Task 3 & Task 5)*
2. **Long job name (107–120 chars) + `titleTimestamp = true` launching a Workflow:** Must truncate `StartRunInput.name` to `120` chars (`MAX_WORKFLOW_NAME_CHARS`) while capping `session_title` at `200` chars (`MAX_WORKFLOW_SESSION_TITLE_CHARS`) so `WorkflowEngine::start_run` never fails with `invalid_run_name`. *(Pinned in Task 1 & Task 4)*
3. **Editing a legacy/API job with advanced fields in the 4D-1 core form:** Updating basic fields (name, primary time, prompt) must preserve extra `timesOfDay`/`runAts`, `skipWeekdays`, `skipDates`, `followUpTemplateIds`, and `followUpSteps` rather than wiping them. *(Pinned in Task 6 & Task 8)*
4. **Transient auto-approve refcount on `Session (Existing)`:** Must never touch persisted `AutoApproveConfig.sessions`, must roll back immediately if `send_prompt` fails, and must clear cleanly when `handle_session_turn_finished` fires after ACP turn completion/stop. *(Pinned in Task 4 & Task 5)*
5. **Calendar boundary cases in `next_occurrence`:** Monthly day `31` across Feb/Apr and leap years, `Interval` landing on a skipped weekday/date jumping to `00:00` local time on the next allowed day, and 731-day exhaustion returning `schedule_no_future_occurrence`. *(Pinned in Task 2)*

---

## File Map

| Crate / Dir | Create | Modify |
| :--- | :--- | :--- |
| Workspace root | — | `Cargo.toml` |
| `crates/core` | `src/automation/{mod.rs,models.rs,schedule.rs,store.rs,engine.rs}` | `Cargo.toml`, `src/lib.rs`, `src/time_parse.rs`, `src/hub_reader.rs` |
| `crates/server` | `src/automation_bridge.rs` | `src/lib.rs`, `src/runtime.rs`, `src/routes.rs`, `tests/http_ws_api.rs` |
| `crates/app` | `src/automation_state.rs`, `src/automation_view.rs` | `src/main.rs`, `src/state.rs`, `src/workflow_state.rs`, `src/workflow_view.rs`, `src/view.rs` |
| `web/` | `src/lib/automations.ts`, `tests/automations.test.ts`, `src/components/AutomationSchedulesTab.tsx`, `src/components/AutomationJobSheet.tsx` | `src/types.ts`, `src/api.ts`, `src/components/WorkflowsView.tsx`, `src/App.tsx`, `src/styles.css`, rebuilt `dist/` |
| `docs/` | — | `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md` |

---

### Task 1: `crates/core` Automation Models, Validation & Title Formatting

**Files:**
- Modify: `Cargo.toml` (add `libc = "0.2"` under `[workspace.dependencies]`)
- Modify: `crates/core/Cargo.toml` (add `libc.workspace = true`)
- Modify: `crates/core/src/time_parse.rs` (expose `pub(crate)` `days_in_month`, `days_from_civil`; add `pub(crate) fn civil_from_days(z: i64) -> (i32, u8, u8)` and `pub(crate) fn add_civil_days(year: i32, month: u8, day: u8, offset_days: i64) -> (i32, u8, u8)`)
- Create: `crates/core/src/automation/mod.rs`
- Create: `crates/core/src/automation/models.rs`
- Modify: `crates/core/src/lib.rs` (add `pub mod automation;`)

**Interfaces:**
- Consumes: `crate::models::{AgentType, CoreError, deserialize_null_default, deserialize_opt_agent_type, deserialize_opt_timestamp_ms, deserialize_timestamp_ms}`, `crate::workflow::{WorkflowStepKind, WorkflowStepSpec, WorkflowSessionMode, MAX_WORKFLOW_NAME_CHARS, MAX_WORKFLOW_SESSION_TITLE_CHARS, truncate_chars}`, `crate::time_parse::parse_flexible_timestamp_ms`.
- Produces:
  - `AutomationError` (`NotFound`, `InvalidInput`, `Conflict`, `RunnerUnavailable`, `Storage`, `pub fn code(&self) -> Option<&'static str>`).
  - Constants: `MAX_AUTOMATION_INTERVAL_MINUTES = 43_200`, `MAX_AUTOMATION_TIMES_OF_DAY = 24`, `MAX_AUTOMATION_RUN_ATS = 20`, `MAX_AUTOMATION_SKIP_DATES = 365`, `MAX_AUTOMATION_FOLLOW_UP_TEMPLATES = 5`, `MAX_AUTOMATION_FOLLOW_UP_STEPS = 10`, `MAX_STORED_AUTOMATION_RUNS = 200`, `MAX_AUTOMATION_RUNS_IN_STATE = 40`, `MAX_AUTOMATION_NAME_CHARS = 120`, `MAX_AUTOMATION_RUN_MESSAGE_CHARS = 500`, `MAX_SCHEDULE_SEARCH_DAYS = 731`.
  - Enums: `AutomationTriggerKind`, `AutomationScheduleKind`, `AutomationActionKind`, `AutomationSessionMode`, `AutomationRunStatus`, `AutomationTriggerSource`.
  - Structs: `AutomationSchedule`, `AutomationAction`, `AutomationJob` (`should_append_title_timestamp(&self) -> bool`), `AutomationRun`.
  - Functions:
    - `pub fn parse_time_of_day(raw: &str) -> Result<(u8, u8), AutomationError>`
    - `pub fn parse_skip_date(raw: &str) -> Result<String, AutomationError>`
    - `pub fn normalize_automation_schedule(sc: AutomationSchedule) -> Result<AutomationSchedule, AutomationError>`
    - `pub fn normalize_automation_action(act: AutomationAction, enforce_antigravity_only: bool) -> Result<AutomationAction, AutomationError>`
    - `pub fn format_automation_run_title(job: &AutomationJob, month: u8, day: u8, hour: u8, minute: u8, max_chars: usize) -> String`
    - `pub fn generate_automation_id(prefix: &str, now_ms: i64) -> String`

- [ ] **Step 1: Add `libc` workspace dependency and expose civil helpers in `time_parse.rs`**

In `Cargo.toml`, add `libc = "0.2"` under `[workspace.dependencies]`. In `crates/core/Cargo.toml`, add `libc.workspace = true`. In `crates/core/src/time_parse.rs`, change `days_in_month` and `days_from_civil` to `pub(crate)`, and add Howard Hinnant's inverse `pub(crate) fn civil_from_days(z: i64) -> (i32, u8, u8)` and `pub(crate) fn add_civil_days(year: i32, month: u8, day: u8, offset_days: i64) -> (i32, u8, u8)` plus a unit test verifying leap-year round-trips (`2024-02-28 + 1 == 2024-02-29`, `2026-02-28 + 1 == 2026-03-01`, `1970-01-01 == day 0`).

- [ ] **Step 2: Write failing unit tests in `crates/core/src/automation/models.rs`**

Create `crates/core/src/automation/mod.rs` (with `AutomationError` and `pub mod models;`) and `crates/core/src/automation/models.rs` with failing tests covering:
- `deserializes_go_rfc3339_and_agent_desk_epoch_ms_automation_job`: decodes a JSON payload matching Go `hub.db` (RFC3339 `runAt`, `runAts`, `nextRunAt`, `createdAt`, `updatedAt`, `titleTimestamp: null`, empty `agentType: ""`) into epoch-ms fields, and round-trips serialization with `camelCase` keys.
- `normalizes_all_five_schedule_kinds_and_strips_inactive_fields`: validates `Once` (dedupes + truncates sub-second `runAts`, sorts ascending, sets `runAt = Some(runAts[0])`, enforces max `20`), `Daily` (dedupes/sorts `timesOfDay`, rejects 7 `skipWeekdays`, validates `skipDates` calendar validity like rejecting `2026-02-29`), `Weekly` (requires `weekdays` 0..=6, strips `skipWeekdays`), `Monthly` (requires `daysOfMonth` 1..=31), `Interval` (`1..=43_200`).
- `normalizes_session_and_workflow_actions_and_enforces_antigravity_only`: defaults `sessionMode` to `New`, trims prompts, rejects empty prompt / missing `sessionId` / missing `templateId` / `update_task_status` in `followUpSteps`, rejects `AgentType::OpenCode` with code `"unsupported_agent"` when `enforce_antigravity_only == true` while allowing it when `false`.
- `formats_automation_run_title_respecting_max_chars_for_workflow_and_session`: pins **Review Focus #2** — a 120-char Vietnamese job name with `titleTimestamp = None` (default true) produces `<= 120` chars when called with `MAX_WORKFLOW_NAME_CHARS` (`120`) ending in `" · 12/17 09:30"`, and `<= 200` chars when called with `MAX_WORKFLOW_SESSION_TITLE_CHARS` (`200`); returns `""` when `titleTimestamp == Some(false)`.

- [ ] **Step 3: Run tests to verify RED**

Run: `cargo test -p agent-desk-core automation::models`
Expected: FAIL (unimplemented functions/types).

- [ ] **Step 4: Implement `AutomationError` and `automation/models.rs`**

Implement all types, custom `deserialize_vec_timestamp_ms` (accepting `null` or array of RFC3339/epoch sec/ms), `parse_time_of_day`, `parse_skip_date`, `normalize_automation_schedule`, `normalize_automation_action`, `format_automation_run_title`, and `generate_automation_id`. Export `pub mod automation;` in `crates/core/src/lib.rs`.

- [ ] **Step 5: Run tests to verify GREEN**

Run: `cargo test -p agent-desk-core time_parse` and `cargo test -p agent-desk-core automation::models`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add Cargo.toml crates/core/Cargo.toml crates/core/src/lib.rs crates/core/src/time_parse.rs crates/core/src/automation/
git commit -m "feat(core): add scheduled automation models, validation, and title formatting"
```

---

### Task 2: `crates/core` Local Calendar & `next_occurrence` Scheduler Math

**Files:**
- Create: `crates/core/src/automation/schedule.rs`
- Modify: `crates/core/src/automation/mod.rs` (add `pub mod schedule; pub use schedule::*;`)

**Interfaces:**
- Consumes: `crate::automation::models::{AutomationSchedule, AutomationScheduleKind, MAX_SCHEDULE_SEARCH_DAYS, normalize_automation_schedule, parse_time_of_day}`, `crate::time_parse::{add_civil_days, civil_from_days, days_from_civil}`, `libc::{localtime_r, mktime, time_t, tm}`.
- Produces:
  - `pub struct LocalDateTime { pub year: i32, pub month: u8, pub day: u8, pub hour: u8, pub minute: u8, pub second: u8, pub weekday: u8 }`
  - `pub trait LocalCalendar: Send + Sync { fn utc_ms_to_local(&self, utc_ms: i64) -> LocalDateTime; fn local_to_utc_ms(&self, year: i32, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> Option<i64>; }`
  - `pub struct SystemLocalCalendar;`
  - `pub struct FixedOffsetCalendar { pub offset_secs: i32 }` (`pub const fn new(offset_secs: i32) -> Self`)
  - `pub fn next_occurrence(sc: &AutomationSchedule, after_ms: i64, calendar: &dyn LocalCalendar) -> Result<Option<i64>, AutomationError>`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/automation/schedule.rs`**

Write deterministic tests using `FixedOffsetCalendar::new(7 * 3600)` (UTC+7) and `FixedOffsetCalendar::new(-5 * 3600)` (UTC-5) plus a smoke test on `SystemLocalCalendar`:
- `next_occurrence_once_picks_next_future_timestamp_or_none`: multiple `runAts` where first is past, second equals `after_ms`, third is future → returns third; all elapsed → `Ok(None)`.
- `next_occurrence_daily_handles_multi_times_skip_weekdays_and_skip_dates`: `timesOfDay = ["08:00", "17:30"]`, skips weekend (`[0, 6]`) and a specific Monday holiday `skipDates` → lands on Tuesday `08:00` local converted to UTC ms.
- `next_occurrence_weekly_respects_weekdays_and_skip_dates`: picks next matching weekday slot strictly after `after_ms` and skips excluded date.
- `next_occurrence_monthly_skips_short_months_and_respects_leap_year`: pins **Review Focus #5** — `daysOfMonth = [31]` starting `2026-01-31 10:00` with `timeOfDay = "09:00"` skips Feb (`28` days) and lands on `2026-03-31 09:00`; `daysOfMonth = [29]` in Feb 2024 (leap) hits `2024-02-29`, in Feb 2026 skips to `2026-03-29`.
- `next_occurrence_interval_truncates_subseconds_and_jumps_skipped_days`: pins **Review Focus #5** — verifies `after_ms = ...999ms` does not pull `next <= after_ms`; when `after + interval` falls on a `skipWeekday` or `skipDate`, jumps to `00:00:00` local of the next allowed day.
- `next_occurrence_errors_when_no_occurrence_within_731_days`: monthly `daysOfMonth = [31]` with `skipDates` blocking all 31st dates across 2+ years or impossible combo returns `InvalidInput { code: "schedule_no_future_occurrence", .. }`.
- `system_local_calendar_round_trips_reasonable_timestamp`: checks `SystemLocalCalendar` `utc_ms_to_local` → `local_to_utc_ms` matches within 1 second (accounting for any DST edge) and returns valid `weekday` `0..=6`.

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p agent-desk-core automation::schedule`
Expected: FAIL.

- [ ] **Step 3: Implement `LocalCalendar`, `SystemLocalCalendar`, `FixedOffsetCalendar`, and `next_occurrence`**

For `SystemLocalCalendar`: initialize `libc::tm` with `std::mem::zeroed()`, call `libc::localtime_r(&secs, &mut out)` for `utc_ms_to_local`, and set `tm_isdst = -1` before calling `libc::mktime(&mut tm_val)` for `local_to_utc_ms` (keeping `unsafe` minimal and checked). For `FixedOffsetCalendar`: compute `weekday` via `(days_from_civil(y, m, d) + 4).rem_euclid(7) as u8` (since 1970-01-01 was Thursday = 4). Implement `next_occurrence` matching §4.3 of the spec exactly.

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p agent-desk-core automation::schedule`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/automation/mod.rs crates/core/src/automation/schedule.rs
git commit -m "feat(core): implement local calendar and 5-kind next_occurrence scheduler"
```

---

### Task 3: `crates/core` Read-Only `hub.db` Reader & Safe `state.db` Overlay Store

**Files:**
- Modify: `crates/core/src/hub_reader.rs` (add `'automation_job'`, `'automation_run'` to `HUB_BUCKETS_SQL`; add `HUB_AUTOMATION_BUCKETS_SQL`, `pub fn read_hub_automation_data(hub_db_path: &Path) -> Result<(HashMap<String, AutomationJob>, HashMap<String, AutomationRun>), CoreError>`, and `automation_jobs`/`automation_runs` on `HubData`)
- Create: `crates/core/src/automation/store.rs`
- Modify: `crates/core/src/automation/mod.rs` (add `pub mod store; pub use store::*;`)

**Interfaces:**
- Consumes: `crate::hub_reader::read_hub_automation_data`, `crate::settings_store::{SettingsStore, SettingsTx}`, `crate::workspace::WorkspacePaths`, `crate::automation::models::{AutomationJob, AutomationRun, AutomationRunStatus, MAX_STORED_AUTOMATION_RUNS}`.
- Produces:
  - Constants: `BUCKET_AUTOMATION_JOB = "automation_job"`, `BUCKET_AUTOMATION_RUN = "automation_run"`, `BUCKET_DELETED_AUTOMATION_JOB = "deleted_automation_job"`, `BUCKET_DELETED_AUTOMATION_RUN = "deleted_automation_run"`.
  - Functions:
    - `pub fn list_automation_jobs(paths: &WorkspacePaths, store: &SettingsStore) -> Result<Vec<AutomationJob>, AutomationError>`
    - `pub fn get_automation_job(paths: &WorkspacePaths, store: &SettingsStore, id: &str) -> Result<Option<AutomationJob>, AutomationError>`
    - `pub fn upsert_automation_job(store: &SettingsStore, job: &AutomationJob) -> Result<(), AutomationError>`
    - `pub fn delete_automation_job(paths: &WorkspacePaths, store: &SettingsStore, id: &str, now_ms: i64) -> Result<bool, AutomationError>`
    - `pub fn list_automation_runs(paths: &WorkspacePaths, store: &SettingsStore, job_id: Option<&str>, limit: Option<usize>) -> Result<Vec<AutomationRun>, AutomationError>`
    - `pub fn list_state_automation_runs(store: &SettingsStore) -> Result<Vec<AutomationRun>, AutomationError>` *(used by `reconcile_on_startup` to inspect only `state.db` runs without touching `hub.db`)*
    - `pub fn get_automation_run(paths: &WorkspacePaths, store: &SettingsStore, id: &str) -> Result<Option<AutomationRun>, AutomationError>`
    - `pub fn upsert_automation_run(store: &SettingsStore, run: &AutomationRun) -> Result<(), AutomationError>`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/automation/store.rs`**

Tests creating a temporary read-only `hub.db` (Go `kv_records` schema) + writable `state.db`:
- `hub_db_jobs_are_coerced_disabled_with_imported_flag_and_stale_dispatching_coerced_to_failed`: pins **Review Focus #1** — inserts an `enabled: true` job with `nextRunAt` and `lastRunStatus: "dispatching"` plus a `status: "dispatching"` run into `hub.db`. Asserts `list_automation_jobs` returns `enabled == false`, `next_run_at_ms == None`, `imported_from_hub == true`, `last_run_status == Some(Failed)`; asserts `list_automation_runs` returns that run as `Failed` with `"Interrupted in legacy hub.db"`; asserts `state.db` remains empty (no premature override written) and `hub.db` is untouched.
- `state_db_upsert_overrides_hub_job_and_clears_imported_flag`: upserting the same job ID into `state.db` with `enabled: true` returns `enabled == true`, `imported_from_hub == false`.
- `list_jobs_sorts_enabled_by_next_run_asc_then_disabled_by_updated_desc`: verifies exact sort order matching Go (`enabled` first by `next_run_at_ms ASC` with `None` last then `id ASC`, disabled by `updated_at_ms DESC` then `id ASC`).
- `delete_job_cascades_runs_and_tombstones_hub_records_without_modifying_hub_db`: deleting a job present in `hub.db` + `state.db` hides both the job and all its runs across both DBs while leaving `hub.db` unmodified.
- `upsert_run_prunes_oldest_terminal_runs_beyond_200_exempting_dispatching`: inserts `205` runs (including `3` `Dispatching` oldest runs); asserts `state.db` retains `200` runs total, all `3` `Dispatching` runs survive, and the `5` oldest non-`Dispatching` runs were pruned.

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p agent-desk-core automation::store`
Expected: FAIL.

- [ ] **Step 3: Extend `hub_reader.rs` and implement `automation/store.rs`**

Mirror `workflow/store.rs` and `read_hub_workflow_data` cleanly. Ensure `upsert_automation_job` always stores `imported_from_hub = false` and clears any prior `deleted_automation_job` tombstone in the same transaction. Ensure `list_automation_runs` excludes runs belonging to tombstoned jobs or tombstoned run IDs.

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p agent-desk-core hub_reader` and `cargo test -p agent-desk-core automation::store`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/hub_reader.rs crates/core/src/automation/mod.rs crates/core/src/automation/store.rs
git commit -m "feat(core): add read-only hub.db reader and safe state.db overlay store for automations"
```

---

### Task 4: `crates/core` `AutomationEngine` (CRUD, Reconcile, Ticker, Dispatch, Auto-Approve & Session Guard)

**Files:**
- Create: `crates/core/src/automation/engine.rs`
- Modify: `crates/core/src/automation/mod.rs` (add `pub mod engine; pub use engine::*;`)

**Interfaces:**
- Consumes: `crate::automation::{models::*, schedule::*, store::*}`, `crate::workflow::{DEFAULT_WORKFLOW_NODE_ID, StartRunInput, WorkflowEngine, WorkflowRun, WorkflowRunStatus, WorkflowSessionMode, WorkflowSessionRef, WorkflowStepKind, WorkflowStepSpec, WorkflowTemplate, MAX_WORKFLOW_NAME_CHARS, MAX_WORKFLOW_SESSION_TITLE_CHARS}`.
- Produces:
  - `pub struct AutomationPushAlert { pub title: String, pub body: String, pub tag: String, pub url: String, pub kind: String, pub session_id: String }`
  - `pub trait AutomationSessionRunner: Send + Sync` (`validate_workspace_path`, `get_session`, `resolve_group_for_workspace`, `start_new_session`, `send_prompt`)
  - `pub trait AutomationWorkflowStarter: Send + Sync` (`get_template`, `get_run`, `is_session_locked_by_running_step`, `start_run`) + `impl AutomationWorkflowStarter for WorkflowEngine`
  - `pub trait AutomationNotifier: Send + Sync` (`on_state_changed`, `on_push`, `on_session_auto_approve(&self, session_id: &str, enabled: bool, persist: bool)`)
  - `pub struct AutomationJobInput` & `pub struct AutomationJobPatch` (serde `camelCase`, matching HTTP request payloads)
  - `pub struct AutomationEngineConfig`
  - `pub struct AutomationEngine` with public methods:
    - `new(cfg: AutomationEngineConfig) -> Self`
    - `reconcile_on_startup(&self)`
    - `start(self: &Arc<Self>)`
    - `close(&self)`
    - `tick(&self, now_ms: i64)`
    - `list_jobs(&self) -> Result<Vec<AutomationJob>, AutomationError>`
    - `get_job(&self, id: &str) -> Result<Option<AutomationJob>, AutomationError>`
    - `list_runs(&self, job_id: Option<&str>, limit: Option<usize>) -> Result<Vec<AutomationRun>, AutomationError>`
    - `create_job(&self, input: AutomationJobInput) -> Result<AutomationJob, AutomationError>`
    - `update_job(&self, id: &str, patch: AutomationJobPatch) -> Result<AutomationJob, AutomationError>`
    - `delete_job(&self, id: &str) -> Result<bool, AutomationError>`
    - `run_now(&self, id: &str) -> Result<AutomationRun, AutomationError>`
    - `transient_auto_approve_sessions(&self) -> HashSet<String>`
    - `handle_session_turn_finished(&self, session_id: &str)`
    - `has_active_automation_for_session(&self, session_id: &str) -> (bool, Vec<String>)`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/automation/engine.rs`**

Build lightweight in-memory mock `MockRunner`, `MockWorkflowStarter`, `MockNotifier` (recording calls and supporting barrier channels for in-flight concurrency tests) and write tests for:
- `create_update_delete_job_and_preserve_countdown_on_non_schedule_patch`: tests CRUD, `once` must be future when enabled, non-schedule patch keeps existing `next_run_at_ms`, action target change clears `last_session_id`/`last_workflow_run_id`, enabling a `hub.db` job computes `next_run_at_ms` and clears `imported_from_hub`.
- `reconcile_on_startup_fails_stuck_dispatching_and_records_missed_runs`: marks stuck `state.db` `Dispatching` runs as `Failed("Server restarted while triggering")`, populates missing `next_run_at_ms`, skips overdue enabled jobs (`> 2 min`) with `skip_reason = "missed"`, and advances `next_run_at_ms` without dispatching.
- `tick_dispatches_due_job_skips_missed_and_skips_overlap_cases`: verifies (a) valid due job dispatches and advances `next_run_at_ms`, (b) overdue `> grace` records `skipped/missed`, (c) in-flight / active workflow / busy session / workflow-locked session each record `skipped/overlap`.
- `run_now_triggers_disabled_job_without_changing_schedule_and_rejects_legacy_non_antigravity_sync`: runs disabled job, verifies `enabled == false` and `next_run_at_ms == None` unchanged; pins `400 unsupported_agent` sync rejection on a `hub.db` `OpenCode` job with zero runs created and no push sent.
- `dispatch_session_with_followups_wraps_into_workflow_and_caps_workflow_name_at_120_chars`: pins **Review Focus #2** — 120-char job with `Session (New)` + `followUpTemplateIds` + `followUpSteps` invokes `WorkflowStarter::start_run` with `name.chars().count() <= 120`, `session_title.chars().count() <= 200`, step 1 = prompt, followed by template steps and custom follow-up steps.
- `dispatch_existing_session_transient_auto_approve_rolls_back_on_error_and_clears_on_turn_finish`: pins **Review Focus #4** — verifies `transient_auto_approve_sessions()` includes `sid` during run (`persist == false`), clears on `handle_session_turn_finished(sid)`, and rolls back immediately if `send_prompt` returns an error.
- `dispatch_new_session_persists_auto_approve_and_failure_sends_error_push`: verifies `on_session_auto_approve(sid, true, true)` on success, and `AutomationPushAlert` (`tag: "aut-err-..."`, `url: "/#/workflows?tab=schedules"`, `kind: "error"`) on dispatch error.
- `delete_job_while_dispatch_in_flight_does_not_resurrect_job`: uses a barrier in `MockRunner` so `delete_job` runs mid-dispatch; after dispatch finishes, `get_job` stays `None` and `list_runs` has no resurrected run.
- `has_active_automation_for_session_checks_enabled_jobs_and_active_dispatching_runs`: returns `(true, names)` for enabled `existing` action or `followUpSteps` target or active `Dispatching` run, and `(false, [])` for disabled jobs or coerced `hub.db` stale runs.

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p agent-desk-core automation::engine`
Expected: FAIL.

- [ ] **Step 3: Implement `crates/core/src/automation/engine.rs` and wire `impl AutomationWorkflowStarter for WorkflowEngine`**

Keep strict lock discipline: never hold `mu` while invoking `runner`, `workflow`, or `notifier`. Use `Arc<Self>` on `start()` so the ticker thread holds a `Weak<Self>` or stops cleanly on `close()`. Wait for `active_dispatches == 0` via `Condvar` inside `close()`. Wait: ensure `prepare_dispatch` updates `job` in `state.db` BEFORE inserting the `Dispatching` run.

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p agent-desk-core automation`
Expected: PASS (all `models`, `schedule`, `store`, `engine` tests green).

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/automation/mod.rs crates/core/src/automation/engine.rs
git commit -m "feat(core): implement AutomationEngine scheduler, overlap/missed guards, and follow-up dispatch"
```

---

### Task 5: `crates/server` Automation Bridge, Runtime Lifecycle, REST API & Session Guard

**Files:**
- Create: `crates/server/src/automation_bridge.rs`
- Modify: `crates/server/src/lib.rs` (add `mod automation_bridge;`)
- Modify: `crates/server/src/runtime.rs` (instantiate `AutomationEngine`, combine dynamic auto-approve provider, reconcile+start, ACP turn finish/stop transient auto-approve hook, close on shutdown, expose `pub fn automation_engine(&self) -> Arc<AutomationEngine>`)
- Modify: `crates/server/src/routes.rs` (add `pub automation_engine: Option<Arc<AutomationEngine>>` on `AppServerState`, add `automationJobs`/`automationRuns` to `/api/state`, add `/api/automations*` handlers, add `ensure_session_not_in_automation` to `delete_session_handler`)
- Modify: `crates/server/tests/http_ws_api.rs` (add integration tests)

**Interfaces:**
- Consumes: `agent_desk_core::automation::*`, `crate::workflow_bridge::{AcpBridgeSync, ServerWorkflowRunner}`, `crate::routes::{validate_workspace_dir, canonical_workspace_matches_project, load_merged_snapshot_blocking, sweep_pending_permissions_for_auto_approve, emit_metadata_resync_parts}`.
- Produces:
  - `EmbeddedServerHandle::automation_engine(&self) -> Arc<AutomationEngine>`
  - HTTP endpoints:
    - `GET /api/automations?enabled=&project=` → `200 { "jobs": [...] }`
    - `POST /api/automations` → `201 AutomationJob`
    - `GET /api/automations/runs?jobId=&limit=` → `200 { "runs": [...] }`
    - `GET /api/automations/{id}` → `200 { "job": ..., "runs": [...] }`
    - `PATCH /api/automations/{id}` → `200 AutomationJob`
    - `DELETE /api/automations/{id}` → `200 { "ok": true }`
    - `POST /api/automations/{id}/run` → `202 AutomationRun`
  - `GET /api/state` extended with `automationJobs` & `automationRuns` (max 40).
  - `DELETE /api/sessions/{id}` returns `409 Conflict` (`code: "session_in_automation"`) when referenced by active automation.

- [ ] **Step 1: Write failing integration tests in `crates/server/tests/http_ws_api.rs`**

Add integration tests exercising the live router/server:
- `automations_crud_filters_state_snapshot_and_run_history`: tests `POST /api/automations`, `GET /api/automations?enabled=true&project=...`, `GET /api/automations/{id}`, `PATCH /api/automations/{id}`, `GET /api/automations/runs`, `GET /api/state` containing `automationJobs` & `automationRuns`, and `DELETE /api/automations/{id}` (plus `401` without auth token when PIN is set).
- `delete_session_blocked_by_active_automation_and_allowed_when_disabled_or_stale_hub_run`: pins **Review Focus #1** — creating an enabled `existing`-session automation blocks `DELETE /api/sessions/{id}` with `409` and `code == "session_in_automation"`; disabling it allows deletion; a stale `Dispatching` run in read-only `hub.db` does NOT block deletion.
- `run_now_rejects_legacy_non_antigravity_hub_job_with_400_unsupported_agent`: seeds a `hub.db` `OpenCode` job, verifies `GET /api/automations` returns it with `enabled: false, importedFromHub: true`, and `POST /api/automations/{id}/run` returns `400` with `code == "unsupported_agent"`.
- `dynamic_auto_approve_merges_workflow_and_automation_transient_sessions`: pins **Review Focus #4** — verifies `AutoApproveManager::effective_config()` includes transient automation sessions without mutating `auto_approve.snapshot().sessions`.

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p agent-desk-server --test http_ws_api automations` (with `BypassSandbox: true` if sandbox blocks localhost TCP)
Expected: FAIL.

- [ ] **Step 3: Implement `automation_bridge.rs`, wire `runtime.rs`, and add handlers in `routes.rs`**

In `crates/server/src/routes.rs`, register `/api/automations/runs` BEFORE `/api/automations/{id}` (or verify Axum 0.8 static-vs-param precedence) and map `AutomationError` variants (`NotFound -> 404`, `InvalidInput -> 400`, `Conflict -> 409`, `RunnerUnavailable -> 503`, `Storage -> 500`) preserving `code`. In `runtime.rs`, hook `AcpEvent::TurnCompleted` and session stop to `automation_engine.handle_session_turn_finished(&sid)` and call `automation_engine.close()` on server shutdown.

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p agent-desk-server`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/server/src/ crates/server/tests/http_ws_api.rs
git commit -m "feat(server): wire AutomationEngine bridge, REST endpoints, state snapshot, and session guard"
```

---

### Task 6: `crates/app` Pure State & Editor Logic (`automation_state.rs`)

**Files:**
- Modify: `crates/app/src/workflow_state.rs` (add `WorkflowTab::Schedules`)
- Create: `crates/app/src/automation_state.rs`
- Modify: `crates/app/src/state.rs` (add `pub automations: AutomationUiState` on `WorkspaceState`)
- Modify: `crates/app/src/main.rs` (declare `mod automation_state;`)

**Interfaces:**
- Consumes: `agent_desk_core::automation::*`, `agent_desk_core::models::{Project, Session, SessionGroup}`, `agent_desk_core::workflow::{WorkflowStepSpec, WorkflowTemplate}`.
- Produces:
  - `WorkflowTab::Schedules`
  - `pub enum AutomationEditorField { Name, OnceDateTime, TimeOfDay, DaysOfMonth, IntervalMinutes, Prompt, InputTitle, InputDescription }`
  - `pub struct AutomationJobEditorState` with:
    - `new_create(projects: &[Project], templates: &[WorkflowTemplate], now_ms: i64, calendar: &dyn LocalCalendar) -> Self`
    - `from_existing(job: &AutomationJob, calendar: &dyn LocalCalendar) -> Self`
    - `toggle_weekday(&mut self, day: u8)`
    - `build_schedule(&self, calendar: &dyn LocalCalendar) -> Result<AutomationSchedule, String>`
    - `build_action(&self) -> Result<AutomationAction, String>`
    - `build_create_input(&self, calendar: &dyn LocalCalendar) -> Result<AutomationJobInput, String>`
    - `build_update_patch(&self, calendar: &dyn LocalCalendar) -> Result<AutomationJobPatch, String>`
    - `preview_next_run_label(&self, now_ms: i64, calendar: &dyn LocalCalendar) -> Result<String, String>`
    - `preserved_advanced_summary(&self) -> Option<String>`
  - `pub struct AutomationUiState` (`jobs`, `runs`, `engine_available`, `loading`, `error`, `expanded_history_ids`, `toggling_job_id`, `running_job_id`, `editor`, `confirm_delete_job`, `enabled_count()`, `has_enabled_jobs()`, `runs_for_job(&self, job_id: &str) -> Vec<&AutomationRun>`, `toggle_history(&mut self, job_id: &str)`)
  - `pub fn format_automation_schedule_summary(sc: &AutomationSchedule, calendar: &dyn LocalCalendar) -> String`
  - `pub fn format_local_datetime_short(utc_ms: i64, calendar: &dyn LocalCalendar) -> String`

- [ ] **Step 1: Write failing pure unit tests in `crates/app/src/automation_state.rs`**

Write GPU-free tests covering:
- `editor_builds_valid_create_inputs_for_all_five_schedule_kinds_and_both_actions`: verifies `Once` (`"YYYY-MM-DD HH:MM"` parsed in `FixedOffsetCalendar`), `Daily`, `Weekly`, `Monthly` (`"1, 15"`), `Interval`, `Session (New/Existing)`, `Workflow`.
- `editor_preserves_advanced_fields_when_editing_legacy_job`: pins **Review Focus #3** — loads an `AutomationJob` with `timesOfDay = ["09:00", "18:00"]`, `skipWeekdays = [0, 6]`, `skipDates = ["2026-12-25"]`, `followUpTemplateIds = ["wft-1"]`, `followUpSteps = [checkpoint]`. Changes `name` and primary `time_of_day_input` to `"10:00"`, builds `AutomationJobPatch`, asserts `timesOfDay == ["10:00", "18:00"]`, `skipWeekdays == [0, 6]`, `skipDates == ["2026-12-25"]`, `followUpTemplateIds == ["wft-1"]`, `followUpSteps.len() == 1`, and `preserved_advanced_summary().is_some()`.
- `preview_next_run_label_computes_local_preview_and_surfaces_validation_errors`: validates live preview output on `FixedOffsetCalendar` and returns a clear Vietnamese error message on invalid `HH:MM` or `daysOfMonth`.
- `schedule_summary_and_keep_awake_banner_helpers`: verifies `format_automation_schedule_summary` output and `AutomationUiState::has_enabled_jobs()`.

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p agent-desk-app automation_state`
Expected: FAIL.

- [ ] **Step 3: Implement `crates/app/src/automation_state.rs` and update `workflow_state.rs` & `state.rs`**

Implement all pure editor/state logic using `FixedOffsetCalendar`/`SystemLocalCalendar` cleanly (no direct OS clock assumptions inside pure formatting/preview helpers).

- [ ] **Step 4: Run tests to verify GREEN**

Run: `cargo test -p agent-desk-app automation_state`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/main.rs crates/app/src/state.rs crates/app/src/workflow_state.rs crates/app/src/automation_state.rs
git commit -m "feat(app): add pure Schedules UI state, editor draft, and advanced-field preservation"
```

---

### Task 7: `crates/app` Desktop GPUI Schedules Tab, Modal & Session Delete Guard (`automation_view.rs`, `view.rs`)

**Files:**
- Create: `crates/app/src/automation_view.rs`
- Modify: `crates/app/src/main.rs` (declare `mod automation_view;`)
- Modify: `crates/app/src/workflow_view.rs` (add 3rd tab button `Schedules` with enabled count badge and delegate rendering when `WorkflowTab::Schedules`)
- Modify: `crates/app/src/view.rs` (sync `automations.jobs`/`runs` from `server_handle.automation_engine()`, wire CRUD/toggle/Run Now/delete-confirm/history-jump handlers, wire IME-safe keyboard/input routing for `AutomationJobEditorState`, add `has_active_automation_for_session` guard to Desktop session delete)

**Interfaces:**
- Consumes: `crate::automation_state::*`, `agent_desk_server::EmbeddedServerHandle::automation_engine`.
- Produces: Complete Desktop GPUI Schedules tab, Keep-Awake warning banner (wired to `self.toggle_keep_awake(cx)`), Job Create/Edit modal, inline Delete Confirm modal, and Desktop session-delete automation guard.

- [ ] **Step 1: Add pure helper tests for view integration in `crates/app/src/automation_state.rs` / `view.rs`**

Add unit tests verifying:
- `apply_automation_engine_availability`: mirrors `apply_workflow_engine_availability` so when `server_handle` is `None`, `engine_available == false` and modal closes cleanly.
- `automation_session_delete_guard_message`: formats a clear Vietnamese error message listing blocking job names when `has_active_automation_for_session` returns `(true, names)`.

- [ ] **Step 2: Run tests to verify RED**

Run: `cargo test -p agent-desk-app automation`
Expected: FAIL.

- [ ] **Step 3: Implement `crates/app/src/automation_view.rs` and wire `workflow_view.rs` & `view.rs`**

Match the exact GPUI styling, dark-surface palette, modal overlay, and Vietnamese IME text-input handling (`EntityInputHandler` / `replace_text_in_range` / `Escape` close) used by `workflow_view.rs` and `view.rs`:
- Header tab bar in `workflow_view.rs`: `Runs` | `Templates` | `Schedules (N)`.
- In `automation_view.rs`:
  - Engine-unavailable empty state when `!state.automations.engine_available`.
  - Keep-Awake amber banner when `state.automations.has_enabled_jobs() && !self.keep_awake_enabled` with `"Bật Keep-Awake"` button.
  - Top toolbar with `"+ Tạo lịch mới"` button.
  - Job cards: name, status badges (`Đang bật` / `Đang tắt` / `Từ hub.db — bật để kích hoạt` / `Auto-Approve`), schedule summary, action target summary, `nextRunAt`, `lastRunStatus` + `lastRunMessage`, controls (`Bật/Tắt`, `Chạy ngay`, `Sửa`, `Xóa`, `Lịch sử (N)`).
  - Expandable history rows (up to 10 per job) with clickable jump buttons to open Session (`ChatViewMode::Chat`) or Workflow Run (`WorkflowTab::Runs` + `selected_run_id`).
  - Modal Create/Edit Job with 5 schedule kinds, weekday toggle chips, live next-run preview, Action selector (`Session` `New`/`Existing` or `Workflow`), Project/Group/Session/Template pickers, `Auto-Approve` & `Title Timestamp` toggles, read-only advanced-settings notice when preserved fields exist, and inline Delete Confirm modal.
- In `view.rs`: spawn background tasks to call `automation_engine.{create_job, update_job, delete_job, run_now}` off the UI thread, refresh state on `WorkspaceMetadataChanged`, and check `automation_engine.has_active_automation_for_session(&sid)` before deleting a session.

- [ ] **Step 4: Run app tests and compile binary**

Run: `cargo test -p agent-desk-app` and `cargo build --bin agent-desk`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/
git commit -m "feat(app): add Desktop GPUI Schedules tab, job modal, Keep-Awake banner, and session guard"
```

---

### Task 8: Mobile PWA Helpers, API & Schedules UI (`web/` + rebuild `web/dist/`)

**Files:**
- Modify: `web/src/types.ts` (add `AutomationScheduleKind`, `AutomationActionKind`, `AutomationSessionMode`, `AutomationRunStatus`, `AutomationTriggerSource`, `AutomationSchedule`, `AutomationAction`, `AutomationJob`, `AutomationRun`, `AutomationJobInput`, `AutomationJobPatch`; add `automationJobs?: AutomationJob[]`, `automationRuns?: AutomationRun[]` to `ServerStateResponse`)
- Modify: `web/src/api.ts` (add `listAutomations`, `createAutomation`, `updateAutomation`, `deleteAutomation`, `runAutomationNow`, `listAutomationRuns`)
- Create: `web/src/lib/automations.ts`
- Create: `web/tests/automations.test.ts`
- Create: `web/src/components/AutomationSchedulesTab.tsx`
- Create: `web/src/components/AutomationJobSheet.tsx`
- Modify: `web/src/lib/workflows.ts` (extend `WorkflowTab = "runs" | "templates" | "schedules"`)
- Modify: `web/src/components/WorkflowsView.tsx` (add 3rd `Schedules` tab button + render `AutomationSchedulesTab`)
- Modify: `web/src/App.tsx` (store `automationJobs`/`automationRuns` from `/api/state`, parse `#/workflows?tab=schedules` hash route, wire `AutomationJobSheet`, pass `keepAwake` & `onEnableKeepAwake` to `WorkflowsView`)
- Modify: `web/src/styles.css` (styles for schedule cards, weekday chips, Keep-Awake banner, history rows)
- Rebuild: `web/dist/` (`npm run build`)

**Interfaces:**
- Consumes: REST API `/api/automations*` and `/api/state` from Task 5.
- Produces: Pure helpers in `web/src/lib/automations.ts`, Mobile PWA Schedules tab + Job Sheet, freshly built `web/dist/` embedded into `crates/server`.

- [ ] **Step 1: Write failing unit tests in `web/tests/automations.test.ts`**

Using Node 24's `node:test` + `node:assert/strict`, test:
- `formatAutomationSchedule`: formats all 5 schedule kinds cleanly in Vietnamese, including `(+N khung giờ)` / `(bỏ qua N ngày)` hints when advanced fields exist.
- `computeNextAutomationPreview`: computes accurate next local run Date for `once`, `daily`, `weekly`, `monthly` (day 31 skipping Feb), `interval`, `skipWeekdays`, `skipDates`.
- `buildAutomationJobPayloadPreservingAdvanced`: pins **Review Focus #3** — editing a job with extra `timesOfDay`/`runAts`, `skipWeekdays`, `skipDates`, `followUpTemplateIds`, `followUpSteps` preserves them when schedule kind stays unchanged.
- `parseWorkflowHashTab`: parses `#/workflows?tab=schedules` → `"schedules"`, `#/workflows` → `null`.

- [ ] **Step 2: Run tests to verify RED**

Run: `node --test web/tests/automations.test.ts`
Expected: FAIL (`Cannot find module '../src/lib/automations.ts'`).

- [ ] **Step 3: Implement `web/src/types.ts`, `web/src/api.ts`, and `web/src/lib/automations.ts`**

Implement types matching `crates/core/src/automation/models.rs` (`camelCase`, epoch-ms timestamps), API calls, and all pure helpers.

- [ ] **Step 4: Run web unit tests to verify GREEN**

Run: `node --test web/tests/automations.test.ts` and `node --test web/tests/workflows.test.ts`
Expected: PASS.

- [ ] **Step 5: Implement `AutomationSchedulesTab.tsx`, `AutomationJobSheet.tsx`, and wire `WorkflowsView.tsx`, `App.tsx`, `styles.css`**

Ensure:
- No `window.confirm()` / `window.prompt()` — use inline confirmation modal matching `WorkflowsView`.
- Clicking a Web Push notification with URL `/#/workflows?tab=schedules` opens `WorkflowsView` directly on the `schedules` tab.
- Keep-Awake banner shows when `hasEnabledAutomation(automationJobs) && !keepAwake` with 1-tap `setKeepAwake(true)`.
- Clicking a session or workflow run link in job history navigates directly to that Session or `WorkflowTab = "runs"` with `selectedRunId`.

- [ ] **Step 6: Typecheck & build `web/dist/`**

Run (in `web/`): `npm run typecheck && npm run build`
Expected: 0 TypeScript errors and fresh `web/dist/` bundle generated.

- [ ] **Step 7: Commit**

```bash
git add web/
git commit -m "feat(web): add Mobile PWA Schedules tab, job editor sheet, and rebuild embedded dist"
```

---

### Task 9: Roadmap Doc Update & Full Workspace Verification Gate

**Files:**
- Modify: `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md` (update Stage 4 checklist to mark 4D-1 complete and list 4D-2 as next)

**Interfaces:**
- Consumes: All completed work from Tasks 1–8.
- Produces: Updated roadmap doc + verified green workspace build and test suite.

- [ ] **Step 1: Update roadmap checklist in `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`**

Update Stage 3 REST endpoints list to include `/api/automations*` and split the Stage 4 Scheduled Automations item into:
- `[x]` **Scheduled Automations — Nhịp 4D-1** (lõi `AutomationEngine`, lịch 5 loại + múi giờ cục bộ, overlay an toàn `hub.db` + `state.db`, REST/WS/Push & guard xóa session, tab `Schedules` + form cốt lõi trên Desktop GPUI & Mobile PWA)
- `[ ]` **Scheduled Automations — Nhịp 4D-2** (UI nhiều khung giờ/ngày, nhiều mốc `once`, ngày loại trừ `skipWeekdays`/`skipDates`, trình soạn chuỗi Follow-up Workflows/Steps, nút tắt Schedule trên Template & tích hợp Spotlight `Cmd+K`)

- [ ] **Step 2: Run full mandatory verification gate (0 error, 0 warning)**

Run all commands and confirm clean output:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
And verify web suite:
```bash
node --test web/tests/automations.test.ts web/tests/workflows.test.ts web/tests/subagents.test.ts
cd web && npm run typecheck && npm run build
```
Expected: All commands exit 0 with 0 errors and 0 warnings.

- [ ] **Step 3: Commit**

```bash
git add docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md
git commit -m "docs: mark Stage 4D-1 Scheduled Automations complete in roadmap"
```
