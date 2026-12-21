# Coding Agent Settings & Proactive Model Discovery Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add persistent per-agent settings (default agent, enable/disable with guardrails, per-agent default model) synchronized across Desktop GPUI and Mobile PWA, and fix proactive model discovery (including Antigravity's piped TSV `agy models` bug, startup background refresh, per-agent error/status reporting, and safe ACP `session/new` fallback without sending prompts).

**Architecture:** Introduce `crates/core/src/coding_agents.rs` to hold `CodingAgentSettings`, `AgentDiscoveryStatus`, `ModelDiscoverySource`, and pure guardrail/resolution logic persisted in `~/.agent-desk/state.db`. Upgrade `model_catalog.rs`, `acp/manager.rs`, `codex/manager.rs`, `agent_runtime.rs`, and `handoff.rs` so discovery reports per-agent status/errors and falls back to prompt-free ACP `session/new` (tombstoning any probed Antigravity session ID in `deleted_session`). Wire settings and discovery statuses through `crates/server` (HTTP/WS, startup refresh, prompt/workflow/automation enforcement), `crates/app` (GPUI Settings tab, composer guard, model/agent picker), and `web/` (Mobile PWA `SettingsSheet`, `NewSessionSheet`, `SessionDetail`, `WorkflowsView`, `AutomationSchedulesTab`).

**Tech Stack:** Rust Edition 2024 (Cargo workspace: `agent-desk-core`, `agent-desk-server`, `agent-desk-app`), SQLite (`rusqlite`), Tokio/Axum, GPUI, React/TypeScript (Vite). No new external crate or npm dependencies.

**Spec:** `docs/superpowers/specs/2026-12-21-coding-agent-settings-and-model-discovery-design.md`

*(Note: the real struct name in `crates/core/src/handoff.rs` is `HandoffDispatchRequest`, referred to as `DispatchSessionPromptRequest` in the spec.)*

## Global Constraints

- One-way dependency boundaries: `agent-desk-core` must not depend on `gpui` or `axum`/`hyper`; `agent-desk-server` must not depend on `gpui`.
- Zero new external crates or npm packages.
- All new writable state goes into `~/.agent-desk/state.db` (`kv_records`); never mutate `~/.agent-manager/hub.db`.
- Preserve backward compatibility for `availableModels`, `defaultModelId`, `modelsCatalog` in `GET /api/state`, `WsServerMessage::Hello`, `WsServerMessage::ModelsCatalogUpdated`, and `POST /api/models/refresh`.
- Every CLI/RPC model discovery subprocess enforces `DEFAULT_MODEL_DISCOVERY_TIMEOUT` (15s).
- Mock TCP servers in unit tests must use non-blocking accept with a deadline per `AGENTS.md`.
- Never send a prompt or expose a junk session in Inbox when probing models.
- Never let `refresh_models` overwrite user-selected `default_models` in `CodingAgentSettings`.
- Verification gate before finishing: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`, and `web/` build/tests. On macOS, prefix `cargo` with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if needed.

## Review Focus

1. **Piped TSV vs single-space prose in `agy models`:** `gemini-4-neon-high\tGemini Neon (High)` must parse cleanly, while `Fetching available models...` (single spaces) must still be ignored — tested in Task 2.
2. **Corrupt or inconsistent `coding_agent_settings_v1` JSON in `state.db`:** invalid JSON, unknown agent keys, duplicate `disabled_agents`, or `default_agent` appearing inside `disabled_agents` must normalize safely without panicking or locking out all agents — tested in Task 1.
3. **Antigravity ACP `session/new` probe tombstone:** when `agy models` fails and Antigravity falls back to `session/new`, the returned `probed_session_id` must be tombstoned in `deleted_session` so `conversation_summaries.db` never surfaces an empty session in Inbox — tested in Task 3.
4. **Disabled-agent enforcement for queued prompts & existing idle sessions:** a prompt sent to an idle session of a disabled agent returns `409 agent_disabled`, and a prompt queued *before* the agent was disabled is cleanly dropped instead of dispatched when dequeued — tested in Task 5 & Task 6.
5. **Cross-agent returning handoff preserves `model_by_agent`:** switching `Antigravity → Codex (custom) → Antigravity → Codex` with no explicit model must reuse the session's remembered Codex model instead of overwriting it with `CodingAgentSettings.default_models["codex"]` — tested in Task 4.

---

## File Structure

- **Create:** `crates/core/src/coding_agents.rs` — `INTEGRATED_CODING_AGENTS`, `CodingAgentSettings`, `CodingAgentSettingError`, `ModelDiscoverySource`, `AgentDiscoveryStatus`, `RefreshModelsResult`, validation/normalization/guardrails, effective default resolution.
- **Modify:** `crates/core/src/lib.rs` — export `pub mod coding_agents;`.
- **Modify:** `crates/core/src/settings_store.rs` — `get_coding_agent_settings` / `set_coding_agent_settings` under `("setting", "coding_agent_settings_v1")`.
- **Modify:** `crates/core/src/model_catalog.rs` — fix `split_agy_model_line` to accept `\t` as well as `>= 2` whitespace chars.
- **Modify:** `crates/core/src/acp/manager.rs` — `binary_path()`, `AcpProbeModelsResult`, `probe_models_via_acp_session_new`, `discover_models_detailed` with ACP fallback.
- **Modify:** `crates/core/src/codex/manager.rs` — `binary_path()`, `discover_models_detailed` reporting `Rpc` / `CacheFile` / error.
- **Modify:** `crates/core/src/agent_runtime.rs` — `discovery_statuses`, `refresh_models_with_options`, `refresh_models_for_agent`, Antigravity probe tombstone via `SettingsStore`.
- **Modify:** `crates/core/src/handoff.rs` — add `settings_default_model: Option<String>` to `HandoffDispatchRequest` with priority `explicit -> session remembered -> settings_default_model -> None`.
- **Modify:** `crates/server/src/live.rs` — `coding_agent_settings`, `agent_discovery_statuses`, `apply_coding_agent_settings`, `apply_models_catalog_with_statuses`, WS message fields/variant.
- **Modify:** `crates/server/src/runtime.rs` — load settings/statuses on startup, spawn single background startup refresh, add handle update methods.
- **Modify:** `crates/server/src/routes.rs` — `GET`/`POST /api/settings/coding-agents`, enhanced `POST /api/models/refresh`, `StateResponse` fields, `ServerUiEvent` updates, `create_session` / `send_session_prompt` / queue / workflow / automation enforcement.
- **Modify:** `crates/server/src/workflow_bridge.rs` & `crates/server/src/automation_bridge.rs` — reject disabled Antigravity and apply Antigravity's Settings default model when step/job model is empty.
- **Modify:** `crates/app/src/state.rs` & `crates/app/src/remote_access_state.rs` — pure state for `coding_agent_settings`, `agent_discovery_statuses`, `refreshing_agent`, `open_agent_model_picker`, `agent_settings_error`, draft default agent, disable guardrails.
- **Modify:** `crates/app/src/remote_access_view.rs` — interactive Coding Agents settings tab.
- **Modify:** `crates/app/src/view.rs` & `crates/app/src/main.rs` — startup load/fallback refresh, handlers, composer disabled-agent banner/guard, agent/model picker updates, Branch/Sub-session/Workflow/Automation guards, `settings_default_model` handoff wiring.
- **Modify:** `web/src/types.ts`, `web/src/api.ts`, `web/src/lib/agents.ts`, `web/tests/agents.test.ts` — types, API client, pure helpers & unit tests.
- **Modify:** `web/src/App.tsx`, `web/src/components/SettingsSheet.tsx`, `web/src/components/NewSessionSheet.tsx`, `web/src/components/SessionDetail.tsx`, `web/src/components/WorkflowsView.tsx`, `web/src/components/AutomationSchedulesTab.tsx` — Mobile PWA settings, realtime sync, disabled-agent guards, default model labels.

---

### Task 1: `CodingAgentSettings` & `SettingsStore` Persistence

**Files:**
- Create: `crates/core/src/coding_agents.rs`
- Modify: `crates/core/src/lib.rs`
- Modify: `crates/core/src/settings_store.rs`

**Interfaces:**
- Produces:
  - `pub const INTEGRATED_CODING_AGENTS: [AgentType; 6]` (`Antigravity, OpenCode, Codex, Cline, Cursor, Devin`)
  - `pub struct CodingAgentSettings { pub default_agent: AgentType, pub disabled_agents: Vec<AgentType>, pub default_models: BTreeMap<String, String> }`
  - `pub enum CodingAgentSettingError { InvalidAgent(String), AgentDisabled(AgentType), CannotDisableDefault(AgentType), HasActiveSessions { agent: AgentType, count: usize } }`
  - `pub enum ModelDiscoverySource { None, Cli, Rpc, AcpSessionProbe, CacheFile, Cached }`
  - `pub struct AgentDiscoveryStatus { pub agent_type: AgentType, pub installed: bool, pub binary_path: Option<String>, pub source: ModelDiscoverySource, pub last_error: Option<String>, pub updated_at_ms: Option<i64> }`
  - `pub struct RefreshModelsResult { pub catalog: AgentModelCatalog, pub statuses: Vec<AgentDiscoveryStatus> }`
  - Methods on `CodingAgentSettings`: `normalize(&mut self)`, `is_enabled(&self, &AgentType) -> bool`, `effective_default_agent(&self) -> AgentType`, `default_model_for(&self, &AgentType) -> Option<&str>`, `resolve_effective_default_model(&self, &AgentModelCatalog, &AgentType) -> Option<String>`, `set_default_agent(&mut self, AgentType) -> Result<(), CodingAgentSettingError>`, `set_agent_enabled(&mut self, AgentType, bool, usize) -> Result<(), CodingAgentSettingError>`, `set_default_model(&mut self, &AgentType, Option<&str>) -> Result<(), CodingAgentSettingError>`.
  - Methods on `SettingsStore`: `get_coding_agent_settings(&self) -> Result<CodingAgentSettings, CoreError>`, `set_coding_agent_settings(&self, &CodingAgentSettings) -> Result<(), CoreError>`.

- [ ] **Step 1: Write failing unit tests in `crates/core/src/coding_agents.rs` and `crates/core/src/settings_store.rs`**
  - Test `normalize_fixes_invalid_default_dedupes_disabled_and_drops_empty_models`: sets `default_agent` to `Other("foo")`, puts `Antigravity` and duplicate `Cline` in `disabled_agents`, puts `("unknown", "m1")` and `("codex", "  ")` in `default_models`; asserts normalized result has `default_agent == Antigravity`, `disabled_agents == [Cline]`, `default_models.is_empty()`.
  - Test `set_default_agent_rejects_disabled_and_invalid`.
  - Test `set_agent_enabled_rejects_default_and_active_sessions`.
  - Test `resolve_effective_default_model_prefers_user_override_over_catalog_default`.
  - Test `settings_store_roundtrips_and_recovers_from_corrupt_coding_agent_settings` (in `settings_store.rs`).

- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo test -p agent-desk-core coding_agents`
  - Expected: compile error / module not found.

- [ ] **Step 3: Implement `crates/core/src/coding_agents.rs`, export in `crates/core/src/lib.rs`, and add `SettingsStore` helpers**
  - Store under `SETTING_BUCKET = "setting"`, `CODING_AGENT_SETTINGS_KEY = "coding_agent_settings_v1"`.
  - Call `normalize()` in both `get_coding_agent_settings` (on loaded payload) and `set_coding_agent_settings` (before serializing). On corrupt JSON in `get_coding_agent_settings`, log warning to stderr and return `Ok(CodingAgentSettings::default())`.
  - Serialize enums/structs with `#[serde(rename_all = "camelCase")]` / `#[serde(rename_all = "snake_case")]` for `ModelDiscoverySource` (`none`, `cli`, `rpc`, `acp_session_probe`, `cache_file`, `cached`).

- [ ] **Step 4: Run tests to verify pass**
  - Run: `cargo test -p agent-desk-core coding_agents settings_store`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  - `git add crates/core/src/coding_agents.rs crates/core/src/lib.rs crates/core/src/settings_store.rs`
  - `git commit -m "feat(core): add CodingAgentSettings model, guardrails, and state.db persistence"`

---

### Task 2: Fix `agy models` Piped TSV Parser

**Files:**
- Modify: `crates/core/src/model_catalog.rs`

**Interfaces:**
- Consumes: existing `parse_agy_models_output` and `split_agy_model_line`.
- Produces: `split_agy_model_line` accepts `has_tab || ws_count >= 2` while still rejecting single-space prose lines.

- [ ] **Step 1: Write failing unit tests in `crates/core/src/model_catalog.rs`**
  - Test `parse_agy_models_output_parses_piped_tsv_and_ignores_single_space_prose`: input contains spinner `\r\x1b[2KFetching available models...\r`, header `ID\tNAME`, TSV lines `gemini-4-neon-high\tGemini Neon (High)` and `gemini-4-carbon-medium\tGemini Carbon (Medium)`, single-space line `Fetching available models...`, and duplicate `gemini-4-neon-high\tDuplicate`; asserts exactly 2 models returned with exact IDs and names.
  - Keep existing `parse_agy_models_output_handles_ansi_spinner_headers_and_dupes` passing.

- [ ] **Step 2: Run test to verify failure**
  - Run: `cargo test -p agent-desk-core parse_agy_models_output_parses_piped_tsv`
  - Expected: FAIL (returns `[]` because `ws_count` is `1` for `\t`).

- [ ] **Step 3: Update `split_agy_model_line` in `crates/core/src/model_catalog.rs`**
  - Track `let mut has_tab = false;` while scanning whitespace after `id`, set `has_tab = true` when `ch == '\t'`, and change the guard from `if ws_count < 2` to `if !has_tab && ws_count < 2`.

- [ ] **Step 4: Run test to verify pass**
  - Run: `cargo test -p agent-desk-core model_catalog`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  - `git add crates/core/src/model_catalog.rs`
  - `git commit -m "fix(core): parse tab-separated agy models output in non-TTY mode"`

---

### Task 3: Detailed Per-Agent Model Discovery, ACP Fallback & Antigravity Probe Tombstone

**Files:**
- Modify: `crates/core/src/acp/manager.rs`
- Modify: `crates/core/src/codex/manager.rs`
- Modify: `crates/core/src/agent_runtime.rs`

**Interfaces:**
- Consumes: `ModelDiscoverySource`, `AgentDiscoveryStatus`, `RefreshModelsResult`, `INTEGRATED_CODING_AGENTS` from Task 1.
- Produces:
  - `AcpManager::binary_path(&self) -> Option<&Path>`
  - `pub struct AcpProbeModelsResult { pub models: Vec<AgentModelInfo>, pub probed_session_id: Option<String> }`
  - `AcpManager::discover_models_detailed(&self, probe_workspace: Option<&str>) -> Result<(Vec<AgentModelInfo>, ModelDiscoverySource, Option<String>), CoreError>`
  - `CodexManager::binary_path(&self) -> Option<&Path>`
  - `CodexManager::discover_models_detailed(&self) -> Result<(Vec<AgentModelInfo>, ModelDiscoverySource), CoreError>`
  - `AgentRuntime::discovery_statuses(&self) -> Vec<AgentDiscoveryStatus>`
  - `AgentRuntime::refresh_models_with_options(&self, probe_workspace: Option<&str>, target_agent: Option<&AgentType>, enabled_agents: Option<&HashSet<AgentType>>) -> RefreshModelsResult`
  - `AgentRuntime::refresh_models_for_agent(&self, agent: &AgentType, probe_workspace: Option<&str>) -> RefreshModelsResult`
  - Keep existing `AcpManager::discover_models`, `CodexManager::discover_models`, and `AgentRuntime::refresh_models` as thin wrappers.

- [ ] **Step 1: Write failing tests**
  - In `crates/core/src/acp/manager.rs`:
    - Test `discover_models_detailed_returns_error_when_binary_missing`.
    - Test `discover_models_detailed_falls_back_to_acp_session_new_without_emitting_session_created` (mock ACP server handles `session/new` returning models + `sessionId: "probe-sid-1"`; asserts `ModelDiscoverySource::AcpSessionProbe`, `probed_session_id == Some("probe-sid-1")`, and no `AcpEvent::SessionCreated` emitted, `loaded_sessions` unaffected).
  - In `crates/core/src/codex/manager.rs`:
    - Test `discover_models_detailed_reports_rpc_then_cache_file_then_error`.
  - In `crates/core/src/agent_runtime.rs`:
    - Test `refresh_models_with_options_records_errors_preserves_cache_and_tombstones_antigravity_probe` (with attached `SettingsStore` and failing Antigravity CLI falling back to ACP `session/new` returning `"probe-ag-1"`; asserts `deleted_session` tombstone exists for `"probe-ag-1"`, failing peer keeps old cached models with `last_error: Some(...)`, and `refresh_models_for_agent` only probes the target agent).

- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo test -p agent-desk-core discover_models_detailed refresh_models_with_options`
  - Expected: FAIL (methods not defined).

- [ ] **Step 3: Implement `binary_path`, `probe_models_via_acp_session_new`, `discover_models_detailed` in `acp/manager.rs` & `codex/manager.rs`**
  - In `probe_models_via_acp_session_new`: call `ensure_process` + `session/new`, apply `forces_auto_approve_off()` and `enforce_devin_safe_mode()`, parse models via `parse_acp_models(&res)`, return `{ models, probed_session_id }`. Never emit `SessionCreated`, never insert into `loaded_sessions`/`active_turns`/`session_projects`, never send a prompt.
  - Antigravity: `discover_antigravity_models` (`Cli`) → fallback `probe_models_via_acp_session_new` (`AcpSessionProbe`) if `probe_workspace` present.
  - OpenCode: `discover_opencode_models` (`Cli`) → fallback `probe_models_via_acp_session_new` (`AcpSessionProbe`).
  - Cursor: `cursor/list_available_models` (`Rpc`) → fallback `probe_models_via_acp_session_new` (`AcpSessionProbe`).
  - Devin: `_cognition.ai/session/defaultConfigOptions` (`Rpc`) → fallback `probe_models_via_acp_session_new` (`AcpSessionProbe`).
  - Cline: `probe_models_via_acp_session_new` (`AcpSessionProbe`). Return clear error if `probe_workspace` is missing.
  - Codex: `model/list` (`Rpc`) → fallback `~/.codex/models_cache.json` (`CacheFile`) → clear `Err` if both fail/empty.

- [ ] **Step 4: Implement `discovery_statuses`, `refresh_models_with_options`, and `refresh_models_for_agent` in `agent_runtime.rs`**
  - Initialize `discovery_statuses` for all 6 agents using each manager's `binary_path()`. When `seed_models_catalog` populates a slice, mark its `source = ModelDiscoverySource::Cached` if currently `None`.
  - When `Antigravity` returns a `probed_session_id: Some(sid)` from `AcpSessionProbe` and `settings_store` is attached, write tombstone `store.set_kv("deleted_session", &sid, &format!(r#"{{"deletedAt":{now_ms}}}"#))`.
  - Serialize refreshes with `model_refresh_mu`; run multi-agent probes concurrently with `thread::scope`; preserve prior cached slices on failure/empty and record `last_error`.

- [ ] **Step 5: Run tests to verify pass**
  - Run: `cargo test -p agent-desk-core acp::manager codex::manager agent_runtime`
  - Expected: PASS.

- [ ] **Step 6: Commit**
  - `git add crates/core/src/acp/manager.rs crates/core/src/codex/manager.rs crates/core/src/agent_runtime.rs`
  - `git commit -m "feat(core): add per-agent discovery status, ACP session/new fallback, and probe tombstoning"`

---

### Task 4: Handoff `settings_default_model` Priority Alignment

**Files:**
- Modify: `crates/core/src/handoff.rs`

**Interfaces:**
- Consumes: existing `HandoffDispatchRequest` & `dispatch_session_prompt`.
- Produces: new field `pub settings_default_model: Option<String>` on `HandoffDispatchRequest` (update existing struct literals in `crates/core`, `crates/server`, `crates/app` to pass `settings_default_model: None` or the resolved value).

- [ ] **Step 1: Write failing test in `crates/core/src/handoff.rs`**
  - Test `dispatch_session_prompt_prefers_remembered_model_over_settings_default_and_uses_settings_on_first_peer_turn`:
    1. First handoff to Codex with `model: None` and `settings_default_model: Some("gpt-5-settings")` sends `"gpt-5-settings"`.
    2. Explicit handoff to Codex with `model: Some("gpt-5-custom")` remembers `"gpt-5-custom"` in `model_by_agent`.
    3. Switching to Antigravity and back to Codex with `model: None` and `settings_default_model: Some("gpt-5-settings")` reuses `"gpt-5-custom"` (not `"gpt-5-settings"`).
    4. Same-agent prompt when `session.model` is empty and `model: None` uses `settings_default_model`.

- [ ] **Step 2: Run test to verify failure**
  - Run: `cargo test -p agent-desk-core dispatch_session_prompt_prefers_remembered_model`
  - Expected: FAIL (`settings_default_model` field does not exist).

- [ ] **Step 3: Add `settings_default_model` to `HandoffDispatchRequest` and apply priority order in `dispatch_session_prompt`**
  - Priority:
    1. `req.model` (trimmed non-empty)
    2. `existing_meta.model_for_agent(&target_agent)` (or `req.session.model` when staying on same agent and non-empty)
    3. `req.settings_default_model` (trimmed non-empty)
    4. `None`
  - For non-multi-agent same-agent branch: pass `explicit_model.or(session_empty_fallback)` into `SendPromptOptions.model` (so when `session.model` is already set, it is not needlessly overwritten).

- [ ] **Step 4: Run tests to verify pass**
  - Run: `cargo test -p agent-desk-core handoff`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  - `git add crates/core/src/handoff.rs` (plus any workspace callers updated for the new struct field if compiled in this step)
  - `git commit -m "feat(core): add settings_default_model fallback to HandoffDispatchRequest"`

---

### Task 5: Server Live State, Startup Refresh, API & WS Sync

**Files:**
- Modify: `crates/server/src/live.rs`
- Modify: `crates/server/src/runtime.rs`
- Modify: `crates/server/src/routes.rs`

**Interfaces:**
- Consumes: `CodingAgentSettings`, `AgentDiscoveryStatus`, `INTEGRATED_CODING_AGENTS` (Task 1); `AgentRuntime::discovery_statuses`, `refresh_models_with_options`, `refresh_models_for_agent` (Task 3).
- Produces:
  - `LiveRuntimeState`: fields `coding_agent_settings: CodingAgentSettings`, `agent_discovery_statuses: Vec<AgentDiscoveryStatus>`, methods `apply_coding_agent_settings(&mut self, CodingAgentSettings)`, `apply_models_catalog_with_statuses(&mut self, AgentModelCatalog, Vec<AgentDiscoveryStatus>)`.
  - `WsServerMessage::Hello` adds `coding_agent_settings` & `agent_discovery_statuses`.
  - `WsServerMessage::ModelsCatalogUpdated` adds `#[serde(default)] agent_discovery_statuses: Vec<AgentDiscoveryStatus>`.
  - `WsServerMessage::CodingAgentSettingsUpdated { coding_agent_settings: CodingAgentSettings, default_model_id: Option<String> }`.
  - `ServerUiEvent::CodingAgentSettingsUpdated(CodingAgentSettings)` and `ServerUiEvent::ModelsCatalogUpdated { catalog: AgentModelCatalog, statuses: Vec<AgentDiscoveryStatus> }`.
  - `EmbeddedServerHandle::update_coding_agent_settings(&self, CodingAgentSettings)` and `update_models_catalog_with_statuses(&self, AgentModelCatalog, Vec<AgentDiscoveryStatus>)`.
  - Endpoints:
    - `GET /api/settings/coding-agents` -> `{ settings, statuses, activeSessionCounts }`
    - `POST /api/settings/coding-agents` -> accepts `{ defaultAgent?, agentEnabled?: { agentType, enabled }, defaultModel?: { agentType, modelId } }`, validates guardrails, persists to `state.db`, broadcasts WS + `ServerUiEvent`, returns `{ settings, statuses, activeSessionCounts }`
    - `POST /api/models/refresh` -> accepts optional `{ agentType? }`, returns `#[serde(flatten)] catalog` + `statuses`

- [ ] **Step 1: Write failing integration tests in `crates/server/tests/http_ws_api.rs` (or module tests in `crates/server/src/routes.rs`)**
  - Test `coding_agents_settings_get_post_guardrails_and_ws_broadcast`:
    - `GET /api/settings/coding-agents` returns defaults + 6 statuses.
    - Disabling default agent returns `409 cannot_disable_default_agent`.
    - Setting a disabled agent as default returns `409 agent_disabled`.
    - Setting `defaultModel` persists across `GET /api/state` and updates `defaultModelId` for Antigravity.
    - Disabling an agent with a running session (or Antigravity with an active Workflow run) returns `409 agent_has_active_sessions`.
  - Test `refresh_models_accepts_empty_and_targeted_body_and_returns_statuses`.

- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo test -p agent-desk-server coding_agents_settings_get_post`
  - Expected: FAIL (routes/types not defined).

- [ ] **Step 3: Implement `live.rs`, `runtime.rs`, and `routes.rs` changes**
  - Resolve `probe_workspace` fallback chain in `server`: `first workspace project path → store.get_default_workspace_dir() → home_dir`.
  - In `start_embedded_server` (`runtime.rs`): load `CodingAgentSettings` from `state.db`, seed `LiveRuntimeState` + `agent_discovery_statuses`, and spawn 1 non-blocking background thread that refreshes enabled agents, saves cache to `state.db`, updates `LiveRuntimeState`, and broadcasts `WsServerMessage::ModelsCatalogUpdated` + `ServerUiEvent::ModelsCatalogUpdated`.
  - Compute `activeSessionCounts` by counting non-deleted, non-peer sessions in `Running`/`WaitingPermission` plus active Workflow runs (`status.is_active()`) and active Automation runs (`status == Dispatching`) for `AgentType::Antigravity`.
  - Update `StateResponse` in `GET /api/state` with `codingAgentSettings` and `agentDiscoveryStatuses`.

- [ ] **Step 4: Run tests to verify pass**
  - Run: `cargo test -p agent-desk-server coding_agents_settings refresh_models`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  - `git add crates/server/src/live.rs crates/server/src/runtime.rs crates/server/src/routes.rs crates/server/tests/http_ws_api.rs`
  - `git commit -m "feat(server): add coding agent settings API, startup refresh, and WS sync"`

---

### Task 6: Server Enforcement in Sessions, Queue, Workflows & Automations

**Files:**
- Modify: `crates/server/src/routes.rs`
- Modify: `crates/server/src/workflow_bridge.rs`
- Modify: `crates/server/src/automation_bridge.rs`

**Interfaces:**
- Consumes: `CodingAgentSettings` in `LiveRuntimeState` / `SettingsStore` (Task 5), `HandoffDispatchRequest.settings_default_model` (Task 4).
- Produces: strict runtime enforcement across HTTP creation, prompts, queued dequeue, workflows, and automations.

- [ ] **Step 1: Write failing integration tests**
  - Test `create_session_uses_default_agent_and_default_model_and_rejects_disabled_agent`:
    - When `defaultAgent` is `codex` and `body.agentType` omitted, creates a Codex session.
    - When `body.model` omitted and `defaultModels["codex"]` set, passes that model to backend.
    - When target agent is disabled (including branch/sub-session when Antigravity is disabled), returns `409 agent_disabled`.
  - Test `send_prompt_blocks_idle_disabled_agent_and_drops_queued_prompt_if_disabled_before_dequeue`.
  - Test `workflow_and_automation_reject_disabled_antigravity_and_apply_default_model`.

- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo test -p agent-desk-server create_session_uses_default_agent send_prompt_blocks_idle_disabled workflow_and_automation_reject_disabled`
  - Expected: FAIL.

- [ ] **Step 3: Wire enforcement into `routes.rs`, `workflow_bridge.rs`, and `automation_bridge.rs`**
  - `create_session`: default empty `agent_type` to `effective_default_agent()` (except branch/sub-session which keep `Antigravity`), reject disabled agent with `409` (`code: "agent_disabled"`, message `"Coding agent is disabled in Settings"`), apply `default_model_for(&agent)` when `body.model` is empty.
  - `send_session_prompt` & queue dequeue: check `is_enabled(&target_agent)` for both handoffs and same-agent idle replies; return `409 agent_disabled` upfront, and drop cleanly with notice on dequeue if disabled while queued. Pass `req.model` (explicit only) and `settings_default_model: settings.default_model_for(&target_agent)`.
  - `workflow_bridge.rs` & `automation_bridge.rs` (+ HTTP start/run-now handlers in `routes.rs`): reject with `409 agent_disabled` when Antigravity is disabled (and skip/record clear failure on scheduled automation ticks). When `model` is empty/whitespace and Antigravity is enabled, substitute `settings.default_model_for(&AgentType::Antigravity)` into `WorkflowSendPromptParams.model`.

- [ ] **Step 4: Run tests to verify pass**
  - Run: `cargo test -p agent-desk-server`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  - `git add crates/server/src/routes.rs crates/server/src/workflow_bridge.rs crates/server/src/automation_bridge.rs`
  - `git commit -m "feat(server): enforce coding agent settings across sessions, queue, workflows, and automations"`

---

### Task 7: Desktop GPUI Pure State & Guardrails (`state.rs`, `remote_access_state.rs`)

**Files:**
- Modify: `crates/app/src/state.rs`
- Modify: `crates/app/src/remote_access_state.rs`

**Interfaces:**
- Consumes: `CodingAgentSettings`, `AgentDiscoveryStatus`, `INTEGRATED_CODING_AGENTS` (Task 1).
- Produces:
  - Fields on `WorkspaceState`: `coding_agent_settings: CodingAgentSettings`, `agent_discovery_statuses: Vec<AgentDiscoveryStatus>`, `refreshing_agent: Option<AgentType>`.
  - Helpers on `WorkspaceState`: `is_agent_enabled(&self, &AgentType) -> bool`, `enabled_agents(&self) -> Vec<AgentType>`, `active_session_count_for_agent(&self, &AgentType) -> usize` (counts Workflow/Automation active runs for Antigravity), `can_disable_agent(&self, &AgentType) -> Result<(), String>`, `discovery_status_for(&self, &AgentType) -> Option<&AgentDiscoveryStatus>`, `apply_coding_agent_settings(&mut self, CodingAgentSettings)`, `apply_models_catalog_with_statuses(&mut self, AgentModelCatalog, Vec<AgentDiscoveryStatus>)`, updated `default_model_id_for_agent`, updated `begin_new_session_draft`.
  - Fields on `RemoteAccessModalState`: `open_agent_model_picker: Option<AgentType>`, `agent_settings_error: Option<String>`.

- [ ] **Step 1: Write failing unit tests in `crates/app/src/state.rs`**
  - Test `default_model_id_for_agent_prefers_coding_agent_settings_override`.
  - Test `begin_new_session_draft_uses_effective_default_agent`.
  - Test `can_disable_agent_blocks_default_running_session_and_active_workflow`.
  - Test `apply_models_catalog_with_statuses_preserves_user_default_models`.

- [ ] **Step 2: Run tests to verify failure**
  - Run: `cargo test -p agent-desk-app default_model_id_for_agent_prefers_coding_agent_settings`
  - Expected: FAIL.

- [ ] **Step 3: Implement the state fields and pure helpers in `state.rs` and `remote_access_state.rs`**
  - Keep `effective_model_for_active` returning the effective model for display while adding `explicit_model_for_active(&self) -> Option<String>` so Desktop `dispatch_session_prompt` only sends user-selected overrides in `req.model` and passes `coding_agent_settings.default_model_for(&target_agent)` via `settings_default_model`.

- [ ] **Step 4: Run tests to verify pass**
  - Run: `cargo test -p agent-desk-app state::`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  - `git add crates/app/src/state.rs crates/app/src/remote_access_state.rs`
  - `git commit -m "feat(app): add coding agent settings state, discovery status, and guardrails"`

---

### Task 8: Desktop GPUI UI, Handlers & Startup Sync

**Files:**
- Modify: `crates/app/src/remote_access_view.rs`
- Modify: `crates/app/src/view.rs`
- Modify: `crates/app/src/main.rs`

**Interfaces:**
- Consumes: Task 5 `EmbeddedServerHandle` / `ServerUiEvent`, Task 7 `WorkspaceState` & `RemoteAccessModalState` helpers.
- Produces: full interactive Coding Agents tab, composer/agent/model picker updates, disabled-agent enforcement across Desktop actions, startup loading & fallback refresh.

- [ ] **Step 1: Wire `main.rs` & `view.rs` startup load, `ServerUiEvent` handling, and handlers**
  - Load `coding_agent_settings` from `SettingsStore` and `agent_discovery_statuses` from `AgentRuntime` in `AgentDeskView::new`.
  - If `server_handle` is `None`, trigger one background `refresh_models_with_options` on Desktop startup (using fallback chain `active workspace → first project → default_workspace_dir → home_dir`); otherwise rely on the server's startup refresh via `ServerUiEvent::ModelsCatalogUpdated`.
  - Handle `ServerUiEvent::CodingAgentSettingsUpdated` and updated `ServerUiEvent::ModelsCatalogUpdated { catalog, statuses }`.
  - Add handlers: `handle_set_default_agent`, `handle_toggle_agent_enabled`, `handle_set_agent_default_model`, `handle_refresh_models_for_agent` (each persists to `SettingsStore`, updates `self.state`, and pushes to `server_handle`).
  - Update `dispatch_session_prompt` calls to pass `explicit_model_for_active()` as `model` and `coding_agent_settings.default_model_for(&target_agent)` as `settings_default_model`.
  - Guard draft submission, idle/busy session send, queue dequeue, Branch, Sub-session, Workflow start, and Automation run against disabled agents (showing clear inline error/banner).

- [ ] **Step 2: Upgrade `append_agents_tab` in `crates/app/src/remote_access_view.rs`**
  - Header summary (enabled count / installed count) + **Refresh All** button.
  - Inline error banner when `agent_settings_error` is `Some`.
  - For each of the 6 integrated agents:
    - Main row: logo, name, `Default` badge or `Set Default` button, per-agent Refresh icon button, enable/disable toggle (locked with short reason when blocked by `can_disable_agent`).
    - Status row: status dot (positive = installed & models > 0, warning = installed & empty/error, muted = CLI not found), shortened binary path (`~` prefix) or `CLI not found`, model count, and `last_error` line if present.
    - Default model row: dropdown button showing `Auto (Agent default)` or selected model name (plus `(saved)` if absent from current catalog), expanding an inline scrollable list of `Auto (Agent default)` + discovered models (with provider badge).

- [ ] **Step 3: Update `render_unified_agent_model_popover` & composer banner in `crates/app/src/view.rs`**
  - Show only enabled agents in the picker tab bar (while keeping a disabled current session's agent clearly labeled so the user can switch out).
  - Show disabled-agent warning banner above composer and disable sending when the effective target agent is disabled.
  - Show the resolved effective default model name on the `Default` row inside the model picker.

- [ ] **Step 4: Build & test `agent-desk-app`**
  - Run: `cargo test -p agent-desk-app && cargo build --bin agent-desk`
  - Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**
  - `git add crates/app/src/remote_access_view.rs crates/app/src/view.rs crates/app/src/main.rs`
  - `git commit -m "feat(app): add interactive Coding Agents settings tab and disabled-agent guards"`

---

### Task 9: Mobile PWA Types, Helpers, Settings & Guards (`web/`)

**Files:**
- Modify: `web/src/types.ts`
- Modify: `web/src/api.ts`
- Modify: `web/src/lib/agents.ts`
- Modify: `web/tests/agents.test.ts`
- Modify: `web/src/App.tsx`
- Modify: `web/src/components/SettingsSheet.tsx`
- Modify: `web/src/components/NewSessionSheet.tsx`
- Modify: `web/src/components/SessionDetail.tsx`
- Modify: `web/src/components/WorkflowsView.tsx`
- Modify: `web/src/components/AutomationSchedulesTab.tsx`

**Interfaces:**
- Consumes: Task 5 API/WS payloads (`codingAgentSettings`, `agentDiscoveryStatuses`, `POST /api/settings/coding-agents`, `POST /api/models/refresh` with optional `{ agentType }`).
- Produces: Mobile PWA parity for Coding Agent settings, per-agent discovery status/refresh, and disabled-agent enforcement.

- [ ] **Step 1: Write failing unit tests in `web/tests/agents.test.ts`**
  - Test `defaultModelIdForAgent` prefers `codingAgentSettings.defaultModels[agentType]` over catalog `isDefault` and legacy fallback.
  - Test `isAgentEnabled`, `effectiveDefaultAgent`, and `enabledAgentOptions` handle disabled default fallback cleanly.

- [ ] **Step 2: Run web tests to verify failure**
  - Run: `cd web && npm test` (or the test script in `web/package.json`)
  - Expected: FAIL.

- [ ] **Step 3: Implement types, API client, and `lib/agents.ts` helpers**
  - Add `ModelDiscoverySource`, `AgentDiscoveryStatus`, `CodingAgentSettings`, `CodingAgentsSettingsResponse` to `types.ts`, and extend `StateResponse` / `WsServerMessage`.
  - Add `getCodingAgentSettings()`, `updateCodingAgentSettings(patch)`, and update `refreshModels(agentType?: SelectableAgentType)` in `api.ts`.
  - Implement `isAgentEnabled`, `effectiveDefaultAgent`, `enabledAgentOptions`, and extend `defaultModelIdForAgent` in `lib/agents.ts`.

- [ ] **Step 4: Wire `App.tsx`, `SettingsSheet.tsx`, `NewSessionSheet.tsx`, `SessionDetail.tsx`, `WorkflowsView.tsx`, and `AutomationSchedulesTab.tsx`**
  - `App.tsx`: hydrate and realtime-update `codingAgentSettings` and `agentDiscoveryStatuses` from `/api/state` and WS (`hello`, `codingAgentSettingsUpdated`, `modelsCatalogUpdated`).
  - `SettingsSheet.tsx`: add **Coding Agents** section with Refresh All button + 6 agent rows (default badge/button, enable/disable toggle with lock reason, binary status + model count + error text, per-agent Refresh button, default model `<select>` with `Tự động (mặc định của agent)` and `(saved)` fallback option).
  - `NewSessionSheet.tsx`: initialize `agentType` from `effectiveDefaultAgent(codingAgentSettings)` for new non-sub-sessions; show only enabled agents; display effective default model.
  - `SessionDetail.tsx`: show disabled-agent banner and block submit when target agent is disabled; hide/disable Branch & Sub-session when Antigravity is disabled; show only enabled agents in handoff picker (keeping current disabled agent visible as indicator).
  - `WorkflowsView.tsx` & `AutomationSchedulesTab.tsx`: disable start/run triggers with short note when Antigravity is disabled; `defaultModelId` already mirrors Antigravity's Settings default so `Mặc định (${defaultModelId})` stays consistent.

- [ ] **Step 5: Run web tests and build**
  - Run: `cd web && npm test && npm run build`
  - Expected: PASS with 0 errors.

- [ ] **Step 6: Commit**
  - `git add web/`
  - `git commit -m "feat(web): add Coding Agents settings, per-agent model refresh, and disabled guards"`

---

### Task 10: Final Full-Workspace Verification Gate

- [ ] **Step 1: Run full Rust verification suite**
  - Run:
    ```bash
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace
    cargo build --bin agent-desk
    ```
    *(Prefix with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if `xcode-select` points to CommandLineTools.)*
  - Expected: 0 errors, 0 warnings, all tests green.

- [ ] **Step 2: Smoke-verify `agy models` discovery against real installed binary (optional manual check)**
  - Run `agent-desk` (or unit check with real `agy models` output) and verify Antigravity loads all discovered models in Settings → Coding Agents without sending any message.
