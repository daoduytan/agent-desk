# Stage 5A Project & Editors Management Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement full Project Management & Local Editors integration across `core`, `server`, `web` (Mobile PWA), and `app` (Desktop GPUI) — including `$HOME`-jailed folder browsing, local import/create, direct Git URL cloning with optional ephemeral PAT and live status, unregister/hide/unhide/clean idle overlays in `state.db`, and host-local Editor/Finder launching.

**Architecture:** `crates/core` owns domain types, `ProjectFsService`, `ProjectCloneManager` (with injectable `GitCloneRunner`), `EditorManager` (with injectable `EditorEnv` and 12-editor catalog), and writable project/hide/tombstone overlays in `state.db` (`projects.rs`, `metadata.rs`, `workspace.rs`). `crates/server` exposes 13 protected REST routes with strict `is_local_client_request` host-local guards on editor routes, `allowed_roots` checks, WS `projectCloneJobsUpdated` broadcasts, and `EmbeddedServerHandle` helpers. `web/` adds `ProjectsSheet.tsx`, inbox button, and host-local Editor/Finder actions in `SessionDetail` and `DiffPanel`. `crates/app` adds pure `project_manager_state.rs`, GPUI `project_manager_view.rs`, sidebar/header/diff actions, and 4 Spotlight actions.

**Tech Stack:** Rust 2024, `url` (existing workspace dep), `rusqlite`, `axum`/`tokio`, `gpui = "0.2.2"`, React 19 + TypeScript + Vite (`web/`).

**Spec:** `docs/superpowers/specs/2026-12-19-stage5a-projects-and-editors-design.md`

## Global Constraints
- Only add `url.workspace = true` (already in root `Cargo.toml`) to `crates/core/Cargo.toml`. Zero new crates in root `Cargo.toml`.
- Strict one-way dependency boundaries (`app -> server -> core`).
- Never write to `~/.agent-manager/hub.db`; persist all mutations in `~/.agent-desk/state.db`.
- Never delete project files on disk during unregister / hide / clean idle.
- Mandatory TDD (`RED -> GREEN -> REFACTOR`) across Rust layers.
- Never launch real GUI editors or perform real network `git clone` in unit/integration tests.
- Never leak `EditorsSnapshot` to remote clients over `/ws` or HTTP.
- No `unwrap()`/`expect()` in production code; use `saturating_*`/`checked_*`.

---

### Task 0: Branch, Spec & Plan Docs
- [ ] Create branch `feat/stage5a-projects-and-editors` from `main`.
- [ ] Write spec `docs/superpowers/specs/2026-12-19-stage5a-projects-and-editors-design.md`.
- [ ] Write plan `docs/superpowers/plans/2026-12-19-stage5a-projects-and-editors.md`.
- [ ] Commit docs.

### Task 1: `crates/core` — Domain Models, SettingsStore Helpers, `projectfs.rs`, `editors.rs`
- [ ] Add `url.workspace = true` to `crates/core/Cargo.toml` and expose `editors`, `projectfs`, `projects` in `crates/core/src/lib.rs`.
- [ ] Extend `Project` and add `DirEntry`, `DirListing`, `ProjectCloneStatus`, `ProjectCloneJob`, `EditorInfo`, `EditorsSnapshot`, and `PROJECT_SOURCE_*` constants in `models.rs`.
- [ ] Add `get/set_default_workspace_dir` and `get/set_default_editor` in `settings_store.rs`.
- [ ] Write failing unit tests for `projectfs.rs` and `editors.rs`, verify RED, implement minimal code, verify GREEN.

### Task 2: `crates/core` — Writable Project Overlay (`projects.rs`), `metadata.rs`, `workspace.rs`
- [ ] Add `BUCKET_PROJECT`, `BUCKET_DELETED_PROJECT`, `BUCKET_HIDDEN_PROJECT`, `StateOverrides` extensions, `unhide_project_tx` in `set_session_project`, and shared `tombstone_sessions_tx` helper in `metadata.rs`.
- [ ] Write failing unit tests for `projects.rs` and `workspace.rs` overlay behavior, verify RED, implement `projects.rs` and wire `workspace.rs`, verify GREEN.
- [ ] Commit `crates/core`.

### Task 3: `crates/server` — REST Endpoints, Host-Local Editor Guard, Clone Lifecycle & Runtime Wiring
- [ ] Add `WsServerMessage::ProjectCloneJobsUpdated` and `ServerUiEvent::{ProjectCloneJobsUpdated, EditorsUpdated}`.
- [ ] Add `is_local_client_request`, `StateResponse` extensions, and 13 new protected routes in `routes.rs`.
- [ ] Wire `ProjectFsService`, `ProjectCloneManager`, `EditorManager` and `EmbeddedServerHandle` helpers (+ test helper with mock runner/env) in `runtime.rs`.
- [ ] Write failing integration tests in `crates/server/tests/http_ws_api.rs`, verify RED, implement, verify GREEN.
- [ ] Commit `crates/server`.

### Task 4: `web/` (Mobile PWA) — Types, API Client, `ProjectsSheet`, Local-Only Editor Actions
- [ ] Extend `web/src/types.ts`, `web/src/api.ts`, and `web/src/styles.css`.
- [ ] Add `web/src/components/ProjectsSheet.tsx` (4 tabs: Import, Tạo mới, Clone Git, Quản lý).
- [ ] Wire `App.tsx`, `SessionInbox.tsx`, `SessionDetail.tsx`, and `DiffPanel.tsx`.
- [ ] Run `cd web && npx tsc --noEmit && npm run build` and `cargo test -p agent-desk-server --test http_ws_api`.
- [ ] Commit `web/`.

### Task 5: `crates/app` (Desktop GPUI) — `project_manager_state.rs`, `project_manager_view.rs`, Sidebar, Header, Diff & Spotlight
- [ ] Write failing unit tests for `project_manager_state.rs` and Spotlight actions, verify RED.
- [ ] Implement `project_manager_state.rs`, `project_manager_view.rs`, and wire `state.rs`, `main.rs`, and `view.rs` (including all 7 input focus handles, token cleanup on close, sidebar/header/diff actions, `EditorPicker` popover, `ServerUiEvent` handlers, and 4 Spotlight actions).
- [ ] Verify `cargo test -p agent-desk-app` GREEN and commit `crates/app`.

### Task 6: Roadmap Update, Full Verification Gates & Merge
- [ ] Mark **Quản lý Project & Editors** complete in `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md` (and `README.md` if applicable), check off all items in this plan.
- [ ] Run `cd web && npx tsc --noEmit && npm run build`.
- [ ] Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`.
- [ ] Commit doc sync, merge `feat/stage5a-projects-and-editors` into `main`, verify clean `git status`.
