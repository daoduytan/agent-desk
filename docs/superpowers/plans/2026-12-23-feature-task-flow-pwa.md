# Feature → Tasks Flow (Nhịp 2: Mobile PWA) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver full Mobile PWA support for the `Feature → Tasks` flow (`web/`) with live active-feature progress banners, AI planning, draft editing/confirmation, sequential (`auto`/`confirm`) and single-task execution, checkpoint confirmation cards, hash deep-linking from Web Push, and rebuilt `web/dist/` embedded into `agent-desk`.

**Architecture:** Reuse the existing backend `/api/features*` REST endpoints, `GET /api/state` (`features`), and WebSocket `Resync` events added in Nhịp 1. Mirror `web/src/lib/workflows.ts` and `web/src/components/WorkflowsView.tsx` with pure testable TypeScript helpers (`web/src/lib/features.ts`), a dedicated create sheet (`FeatureCreateSheet.tsx`), a mobile-first screen (`FeaturesView.tsx`), `.feat-*` CSS in `web/src/styles.css`, and navigation wiring in `App.tsx` + `SessionInbox.tsx`.

**Tech Stack:** React 19, TypeScript 5.7 (`tsc --noEmit`), Vite 6, Node built-in test runner (`node --experimental-strip-types --test`), embedded via `rust-embed` (`web/dist/`).

**Spec:** [docs/superpowers/specs/2026-12-23-feature-task-flow-design.md](../specs/2026-12-23-feature-task-flow-design.md) (§7.2 Mobile PWA)

## Global Constraints

- **0 new external dependencies:** Do not modify `web/package.json`, `web/package-lock.json`, `Cargo.toml`, or `Cargo.lock`.
- **FLAT `FeatureView` wire format (`crates/core/src/feature/models.rs:300-305`):** Every `Feature` field sits at the top level of `FeatureView` alongside `progress: FeatureProgress` (never nested under `.feature`).
- **Vietnamese UI copy:** Match `SessionInbox.tsx` & `WorkflowsView.tsx`.
- **No browser dialogs:** Never call `window.confirm()` or `window.prompt()`; use in-app modal state (`ConfirmModalState`).
- **Embedded PWA build:** Run `npm run build` inside `web/` and commit updated `web/dist/` assets (tracked in git) before final Rust gates.
- **Verification gates (0 errors, 0 warnings):**
  - `cd web && npm run typecheck && node --experimental-strip-types --test tests/*.test.ts && npm run build`
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --bin agent-desk`

---

### Task 1: TypeScript Types, API Client & Pure Feature Helpers + Unit Tests

**Files:**
- Modify: `web/src/types.ts`
- Modify: `web/src/api.ts`
- Create: `web/src/lib/features.ts`
- Create: `web/tests/features.test.ts`

**Interfaces:**
- Produces:
  - Types in `web/src/types.ts`: `FeatureAdvanceMode`, `FeatureTaskStatus`, `FeatureStatus`, `FeatureTask`, `FeatureProgress`, `FeatureView` (FLAT), `CreateFeatureInput`, `UpdateFeatureInput`, `CreateTaskInput`, `UpdateTaskInput`, `RunFeatureInput`, `RunTaskInput`, `StateResponse.features?: FeatureView[]`.
  - API functions in `web/src/api.ts` for all 17 `/api/features*` endpoints (`listFeatures`, `createFeature`, `getFeature`, `updateFeature`, `deleteFeature`, `planFeature`, `confirmFeature`, `addFeatureTask`, `updateFeatureTask`, `deleteFeatureTask`, `reorderFeatureTasks`, `runFeature`, `runFeatureTask`, `pauseFeature`, `resumeFeature`, `cancelFeature`, `decideFeatureCheckpoint`).
  - Pure helpers in `web/src/lib/features.ts`: `MAX_FEATURE_TITLE_CHARS`, `MAX_TASK_TITLE_CHARS`, `parseFeatureRouteFromHash`, `hashForFeatures`, `isActiveFeatureStatus`, `computeFeatureBadgeCounts`, `activeFeatureBanners`, `filterFeatures`, `activeCheckpointReviewTaskId`, `canRunTaskRow`, `canEditTaskStatusRow`, `canCancelFeature`, `canPauseFeature`, `canResumeFeature`, `validateNewFeatureDraft`, `validateTaskDraft`, `computeReorderedTaskIds`, `featureStatusLabel`, `featureTaskStatusLabel`, `featureAdvanceModeLabel`.

- [ ] **Step 1:** Write failing unit tests in `web/tests/features.test.ts` covering push deep-link `/#/features?feature=feat-1`, `planning` counted in `activeCount`, banner priority sorting, single active checkpoint vs multiple `review` tasks, `canRunTaskRow` disabling `done`/`doing`, `canEditTaskStatusRow` disabling active checkpoint, `canCancelFeature` ignoring stale `planningRunId`, 160-char Unicode cap, reorder, and flat `FeatureView` assumptions.
- [ ] **Step 2:** Run `cd web && node --experimental-strip-types --test tests/features.test.ts` — verify failure.
- [ ] **Step 3:** Implement `web/src/types.ts`, `web/src/api.ts`, and `web/src/lib/features.ts`.
- [ ] **Step 4:** Run `cd web && npm run typecheck && node --experimental-strip-types --test tests/features.test.ts` — verify pass.
- [ ] **Step 5:** Commit `feat(web): add Feature types, API client, and pure feature state helpers`.

---

### Task 2: `FeatureCreateSheet.tsx`, `FeaturesView.tsx` & Mobile CSS

**Files:**
- Create: `web/src/components/FeatureCreateSheet.tsx`
- Create: `web/src/components/FeaturesView.tsx`
- Modify: `web/src/styles.css`

**Interfaces:**
- Consumes: Task 1 types, API client, pure helpers; `isAgentEnabled` and `modelsForAgent` from `web/src/lib/agents.ts`.
- Produces:
  - `FeatureCreateSheet` (bottom sheet modal creating a Feature with `autoPlan: true | false`).
  - `FeaturesView` (Active Running Banner, Project/Status filters, list cards, detail screen with header/progress/controls/settings/requirement/analysis link/re-analyze, draft inline editor/reorder/add/delete, confirmed task runner/chat/status actions, scoped inline Checkpoint Confirm Card vs simplified non-checkpoint `Review` actions, in-app `ConfirmModalState`).

- [ ] **Step 1:** Implement `FeatureCreateSheet.tsx`, `FeaturesView.tsx`, and `.feat-*` styles in `web/src/styles.css` (Vietnamese copy, zero `window.confirm`/`window.prompt`, `e.stopPropagation()` on banner action buttons, safe touch targets, dark/light CSS variables).
- [ ] **Step 2:** Run `cd web && npm run typecheck && node --experimental-strip-types --test tests/*.test.ts` — verify 0 errors and all tests pass.
- [ ] **Step 3:** Commit `feat(web): add FeaturesView, FeatureCreateSheet, and mobile styles`.

---

### Task 3: Wire `App.tsx` & `SessionInbox.tsx`, Rebuild `web/dist/` & Full Verification

**Files:**
- Modify: `web/src/App.tsx`
- Modify: `web/src/components/SessionInbox.tsx`
- Rebuild: `web/dist/` (via `npm run build`)

**Interfaces:**
- Consumes: `FeaturesView`, `FeatureCreateSheet` (internal to `FeaturesView` or `App.tsx`), `parseFeatureRouteFromHash`, `hashForFeatures`, `computeFeatureBadgeCounts`.

- [ ] **Step 1:** Wire `features: FeatureView[]` from `state.features ?? []`, `featureRoute` state synced on `hashchange` and service worker push click, mutual exclusion with all other routes (`handleBackToInbox`, `handleSelectSession`, `handleOpenSubSession`, `handleSelectSubagent`, `handleNavigateWorkflows`, PR/Extensions openers), and `<FeaturesView />` rendering in `web/src/App.tsx`.
- [ ] **Step 2:** Add `Features` header button beside `Workflows` in `web/src/components/SessionInbox.tsx` (`wf-header-btn--warn` when `waitingFeatureConfirmCount > 0`, `wf-header-btn--active` when `activeFeatureCount > 0`, badge when `activeFeatureCount > 0`).
- [ ] **Step 3:** Run web verification (`typecheck`, tests, `npm run build`) and all 4 Rust `AGENTS.md` gates (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`).
- [ ] **Step 4:** Commit `feat(web): wire Features screen into Mobile PWA navigation and rebuild web/dist`.
