# Stage 2F-6 — Multi-Agent Model Catalog & Model Picker Implementation Plan

**Goal:** Add per-agent `AgentModelCatalog`, parallel model discovery with `state.db` cache, `POST /api/models/refresh` + WebSocket sync, and unlock the 6-agent model picker + Refresh button across `core`, `server`, Desktop GPUI, and Mobile PWA.

**Branch:** `feat/stage2f6-multi-agent-models`

## Tasks

- [x] **Task 1 (`crates/core`): Wire & event extensions**
  - Extend `AgentModelInfo` (`Default`, `provider`, `alias = "default"`).
  - Upgrade & expose `pub fn parse_config_option_models` (`category: "model"` priority, recursive nested `options`, `<provider>/<model>` extraction).
  - Extend `AcpEvent::ModelsDiscovered` with `agent_type: Option<AgentType>` (`skip_serializing_if = "Option::is_none"`).
  - Update existing literals/matches across workspace and add unit tests in `acp/wire.rs`.

- [x] **Task 2 (`crates/core`): `model_catalog.rs`**
  - Add `AgentModelCatalog` and helpers (`models_for`, `default_model_id_for`, `find_model`, `set_models_for`, `merge_models_for`, `seed_missing_from`, `merge_model_lists`).
  - Add SQLite cache persistence (`model_catalog` / `default`).
  - Add pure parsers (`strip_ansi_escapes`, `parse_agy_models_output`, `strip_jsonc`, `read_default_opencode_model`, `parse_opencode_models_output`, `parse_cursor_available_models`, `parse_codex_models_list_response`, `read_cached_codex_models`).
  - Add `run_command_with_timeout`, `discover_antigravity_models`, `discover_opencode_models`, `default_codex_models_cache_path`.
  - Add comprehensive unit tests + fake executable tests.

- [x] **Task 3 (`crates/core`): `AcpManager` & `CodexManager` discovery + active model events**
  - Add `home_dir` to `AcpConfig` & `CodexConfig`, `cached_models` to both managers.
  - Emit session-only `ModelsDiscovered` from `ensure_session_model` and Codex `thread/start` / `thread/resume`.
  - Implement `AcpManager::discover_models` and `CodexManager::discover_models`.
  - Add fake-pipe tests covering Cursor, Devin, Cline, Codex discovery and fallback.

- [x] **Task 4 (`crates/core`): `AgentRuntime` catalog & parallel `refresh_models`**
  - Intercept `ModelsDiscovered` in `spawn_forwarder` to update `models_catalog` and tag `agent_type`.
  - Add `models_catalog`, `seed_models_catalog`, `refresh_models` (`std::thread::scope`).
  - Add tests verifying non-clobbering updates and failure cache retention.

- [x] **Task 5 (`crates/server`): `modelsCatalog`, `POST /api/models/refresh` & WS sync**
  - Update `ServerLiveState`, `WsServerMessage`, `StateResponse`, `ServerUiEvent`, `routes.rs`, `runtime.rs`, and `EmbeddedServerHandle::update_models_catalog`.
  - Add unit tests in `live.rs` and integration tests in `http_ws_api.rs`.

- [x] **Task 6 (`crates/app`): Unlock 6-agent model picker & Refresh**
  - Update `state.rs` with `models_catalog`, refresh flags, agent-scoped lookup/labels, and draft reset on switch.
  - Seed cache in `main.rs`.
  - Unlock `agent_model_locked` for all 6 agents, stop stripping model for 5 agents, upgrade `render_model_picker_popover` with Refresh + provider badge, handle `ServerUiEvent::ModelsCatalogUpdated`.

- [x] **Task 7 (`web/`): Unlock 6-agent model picker & Refresh**
  - Update `types.ts`, `api.ts`, `lib/agents.ts`, `tests/agents.test.ts`.
  - Update `App.tsx`, `NewSessionSheet.tsx`, `SessionDetail.tsx`.
  - Run `typecheck`, `node --test web/tests/*.test.ts`, and `build` (`web/dist/`).

- [x] **Task 8: Docs, full verification gates & merge to `main`**
  - Update spec status, roadmap (`2026-12-04-workspace-init-and-roadmap-design.md`), and `README.md`.
  - Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`, and web checks.
  - Fast-forward merge into `main` and delete feature branch.
