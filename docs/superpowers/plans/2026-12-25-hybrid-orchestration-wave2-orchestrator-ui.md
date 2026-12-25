# Hybrid Orchestration (Chặng 2: AI Orchestrator Mức 2 + API + Wave/List UI) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Biến lõi DAG + Worktree + Supervisor Mức 2 từ Chặng 1 thành trải nghiệm **Hybrid Orchestration** hoàn chỉnh cho người dùng: AI Orchestrator sinh DAG (từ yêu cầu hoặc khung `WorkflowTemplate`), cứng hóa `cancel`/`retry`/`reconcile` cho DAG, mở API/WS trên `crates/server`, và hiển thị **Wave/List View** + banner Supervisor + báo cáo `EvaluateResult` + nút **Merge / Tạo PR** trên Desktop GPUI và Mobile PWA.

**Architecture:** Mở rộng trực tiếp `crates/core/src/workflow/controls.rs`, `crates/core/src/feature/planner.rs`, và `crates/core/src/feature/manager.rs`; nối qua `crates/server/src/feature_routes.rs` / `workflow_bridge.rs`; hiển thị cùng 1 dữ liệu DAG (`compute_waves`, `execution_policy`, `supervisor_events`, `evaluation_report`) trên `crates/app/src/feature_state.rs` + `feature_view.rs` và `web/src/components/FeaturesView.tsx`.

**Tech Stack:** Rust Edition `2024`, Cargo Workspace `resolver = "2"`, `axum`, `gpui`, React + TypeScript (`web/`), 0 dependency ngoài mới.

**Spec:** [2026-12-25-hybrid-orchestration-agent-factory-design.md](../specs/2026-12-25-hybrid-orchestration-agent-factory-design.md)

## Global Constraints

- **0 dependency ngoài mới:** Không thêm crate vào `Cargo.toml`/`Cargo.lock` hay npm package vào `web/package.json`.
- **Ranh giới crate:** `crates/core` không phụ thuộc `gpui`/`axum`; `crates/server` không phụ thuộc `gpui`.
- **Tương thích ngược 100%:** Feature/Workflow cũ không có `depends_on` vẫn lập kế hoạch, hiển thị và chạy tuần tự y hệt trước đây.
- **An toàn `EvaluateResult`:** Không bao giờ tự chạy lệnh shell chưa được người dùng duyệt; giao diện Review/Approve hiển thị rõ `evaluate_commands` trước khi chạy.
- **Không động file ngoài phạm vi:** Giữ nguyên các file/commit `reply-suggestions` và file dirty không thuộc kế hoạch.
- **Cổng kiểm tra cuối chặng:** `cargo test -p agent-desk-core`, `cargo test -p agent-desk-server`, `cargo build --bin agent-desk`, và `npm --prefix web run build` đều pass.

## Review Focus

- **Cancel / Retry giữa chừng khi nhiều nhánh đang chạy song song:** `cancel_run` phải dừng toàn bộ các phiên đang trong `dag_in_flight` (không chỉ `current_session_id`) và dọn sạch `dag_in_flight`/`dag_finalizing`/`dag_merge_locks`/`dag_tried_agents`; `decide_checkpoint(Retry)` không được reset nhầm các nhánh song song không phụ thuộc.
- **Planner JSON có `dependsOn` lỗi (self-loop, key trùng, cycle, tham chiếu key không tồn tại):** Parser phải chuẩn hóa an toàn (bỏ self-loop/missing ref, break cycle theo thứ tự mảng) và vẫn giữ được danh sách task hợp lệ để người dùng chỉnh tay, không fail cứng toàn bộ kế hoạch.
- **Merge về `base_branch` khi workspace chính dirty hoặc conflict:** API trả lỗi rõ ràng kèm lý do (`dirty_workspace` / `merge_conflict`), không tự stash, không xoá `feature_branch`.
- **Banner Supervisor & `evaluation_report` đồng bộ realtime:** Mọi `SupervisorEvent` mới phải phát qua WebSocket để Desktop GPUI và Mobile PWA cập nhật tức thì mà không cần refresh.
- **Tái sử dụng `WorkflowTemplate` hai chiều:** Áp `template_id` vào Feature tạo đúng khung `depends_on`/`agent_type`/`fallback_agents`/`execution_policy`; lưu ngược từ Feature sang `WorkflowTemplate` bỏ sạch wrapper `UpdateTaskStatus`/`Checkpoint` và runtime ID.

---

### Task 1: Cứng hóa `crates/core/src/workflow/controls.rs` cho DAG

**Files:**
- Modify: `crates/core/src/workflow/controls.rs`

**Interfaces:**
- Consumes: `WorkflowEngineInner.dag_in_flight/dag_finalizing/dag_merge_locks/dag_tried_agents`, `transitive_dependents`, `cleanup_orphan_worktrees`
- Produces:
  - `cancel_run` và `decide_checkpoint(Cancel)` thu thập toàn bộ session ID đang active của run (từ `dag_in_flight` + mọi `step.status == Running`), huỷ tất cả, và dọn `dag_in_flight`, `dag_finalizing`, `dag_merge_locks`, `dag_tried_agents` cho `run_id`.
  - `decide_checkpoint(Retry)` khi là DAG run chỉ reset đúng các step thuộc nhánh của checkpoint (`target_idx` + các step trung gian phụ thuộc nó), **không** chạm nhánh song song độc lập.
  - `cleanup_inactive_dag_worktrees(&self, workspace_path: &Path) -> Result<usize, WorkflowError>` (gọi `worktree::cleanup_orphan_worktrees` với tập `active_run_ids`).

- [ ] **Step 1: Write failing unit tests in `crates/core/src/workflow/controls.rs`**
  - `test_cancel_dag_run_clears_tracking_maps_and_stops_all_in_flight_sessions`
  - `test_checkpoint_retry_in_dag_preserves_unrelated_parallel_branch`
- [ ] **Step 2: Run tests to verify RED**
  Run: `cargo test -p agent-desk-core workflow::controls::tests`
- [ ] **Step 3: Implement DAG-aware cancel, checkpoint retry, and orphan worktree cleanup helper**
- [ ] **Step 4: Run tests to verify GREEN**
  Run: `cargo test -p agent-desk-core workflow::controls::tests`
- [ ] **Step 5: Commit**
  `git add crates/core/src/workflow/controls.rs && git commit -m "feat(core): support DAG cancel, scoped checkpoint retry, and orphan cleanup in controls"`

---

### Task 2: Nâng cấp `crates/core/src/feature/planner.rs` thành AI Orchestrator DAG Planner

**Files:**
- Modify: `crates/core/src/feature/planner.rs`

**Interfaces:**
- Produces:
  - Mở rộng `PlannedTaskDraft` thêm: `pub key: String`, `pub depends_on_keys: Vec<String>`, `pub suggested_agent: Option<AgentType>`, `pub fallback_agents: Vec<AgentType>`.
  - `pub fn build_planning_prompt_with_context(requirement: &str, existing_title: &str, note: &str, available_agents: &[AgentType], template_hint: Option<&WorkflowTemplate>) -> String` (giữ wrapper `build_planning_prompt(...)` tương thích ngược).
  - Trong `parse_planning_response(...)`: parse `key`, `dependsOn`, `agentType`, `fallbackAgents`; sanitize bỏ self-loop/missing key/cycle (dùng DFS/Kahn giữ cạnh hợp lệ đầu tiên).

- [ ] **Step 1: Write failing unit tests in `crates/core/src/feature/planner.rs`**
  - `test_parse_planning_response_extracts_dag_keys_deps_and_agents`
  - `test_parse_planning_response_sanitizes_self_loop_missing_key_and_cycle`
  - `test_build_planning_prompt_with_context_includes_agents_and_template_hint`
- [ ] **Step 2: Run tests to verify RED**
- [ ] **Step 3: Implement DAG planner prompt & safe parser**
- [ ] **Step 4: Run tests to verify GREEN**
- [ ] **Step 5: Commit**
  `git add crates/core/src/feature/planner.rs && git commit -m "feat(core): extend feature planner to emit sanitized DAG tasks and agent hints"`

---

### Task 3: Mở rộng `crates/core/src/feature/manager.rs` (Policy, DAG Edits, Template Export & Merge)

**Files:**
- Modify: `crates/core/src/feature/manager.rs`

**Interfaces:**
- Consumes: `export_feature_as_template`, `worktree::merge_feature_into_base`, `worktree::current_branch_and_dirty`, `validate_dag`
- Produces:
  - Khi planning hoàn tất, ánh xạ `PlannedTaskDraft.key` → `FeatureTask.id` thật rồi quy đổi `depends_on_keys` → `FeatureTask.depends_on`, lưu `agent_type` / `fallback_agents`.
  - Đồng bộ `feature_branch`, `base_branch`, `evaluation_report` từ `WorkflowRun` khi run cập nhật/hoàn tất qua `WorkflowTaskHook`.
  - `update_feature_policy(id, ExecutionPolicy) -> Result<Feature, FeatureError>`
  - `update_feature_task_dag(feature_id, task_id, depends_on, fallback_agents) -> Result<Feature, FeatureError>` (validate bằng `validate_dag` trước khi lưu)
  - `export_feature_template(feature_id, name) -> Result<WorkflowTemplate, FeatureError>`
  - `merge_feature_branch_into_base(feature_id) -> Result<MergeOutcome, FeatureError>` (kiểm tra clean workspace, dọn worktree/branch sau merge thành công)
  - `workspace_dirty_warning(feature_id) -> Result<Option<String>, FeatureError>`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/feature/manager.rs`**
  - `test_manager_maps_planned_dag_keys_to_task_ids`
  - `test_update_feature_task_dag_rejects_cycle`
  - `test_merge_feature_branch_into_base_rejects_dirty_workspace`
- [ ] **Step 2: Run tests to verify RED**
- [ ] **Step 3: Implement manager methods and hook sync**
- [ ] **Step 4: Run tests to verify GREEN**
- [ ] **Step 5: Commit**
  `git add crates/core/src/feature/manager.rs && git commit -m "feat(core): add DAG editing, policy update, template export, and merge to FeatureManager"`

---

### Task 4: Server API & WS Sync (`crates/server/src/feature_routes.rs` & `workflow_bridge.rs`)

**Files:**
- Modify: `crates/server/src/feature_routes.rs`
- Modify: `crates/server/src/workflow_bridge.rs`

**Interfaces:**
- Produces HTTP routes (bám đúng auth & error envelope sẵn có của `feature_routes.rs`):
  - `PUT /api/features/:id/policy` — cập nhật `ExecutionPolicy` (`autonomyLevel`, `failurePolicy`, `maxConcurrency`, `maxRetriesPerStep`, `maxFixSteps`, `fallbackAgents`, `allowAutoResolveMinorConflicts`, `evaluateCommands`, `enableAiReview`).
  - `PUT /api/features/:id/tasks/:task_id/dag` — cập nhật `dependsOn` / `fallbackAgents` (trả `400` nếu cycle/missing).
  - `POST /api/features/:id/export-template` — lưu Feature thành `WorkflowTemplate`.
  - `POST /api/features/:id/merge` — merge `featureBranch` vào `baseBranch` (trả `409` nếu dirty hoặc conflict).
  - Bổ sung `waves` (tính từ `dag::compute_waves`), `dirtyWarning`, `supervisorEvents`, `evaluationReport` vào payload chi tiết Feature/Run.

- [ ] **Step 1: Write failing route tests in `crates/server/src/feature_routes.rs`**
- [ ] **Step 2: Run tests to verify RED**
- [ ] **Step 3: Implement routes and response fields**
- [ ] **Step 4: Run `cargo test -p agent-desk-server feature_routes` to verify GREEN**
- [ ] **Step 5: Commit**
  `git add crates/server/src/feature_routes.rs crates/server/src/workflow_bridge.rs && git commit -m "feat(server): expose DAG policy, wave metadata, template export, and merge endpoints"`

---

### Task 5: Desktop GPUI Wave/List View & Orchestrator Controls

**Files:**
- Modify: `crates/app/src/feature_state.rs`
- Modify: `crates/app/src/feature_view.rs`

**Interfaces:**
- Produces:
  - Nhóm task theo **Wave** (Wave 1, Wave 2, ...) với badge agent, phụ thuộc `depends_on`, trạng thái live và indicator nhánh đang chạy song song.
  - Panel/Header **Orchestrator Policy** (chọn Mức 1/2/3, `ContinueIndependent` / `FailFast`, `max_concurrency`, `evaluate_commands`, `enable_ai_review`, `fallback_agents`).
  - Banner **Supervisor** hiển thị sự kiện Mức 2 gần nhất (kèm toggle xem danh sách đầy đủ).
  - Khung **Evaluate Result** hiển thị `evaluation_report` + nút **Xem Diff tổng hợp**, **Tạo PR (`gitforge`)**, **Merge về nhánh chính**, và **Lưu thành Template**.
  - Cảnh báo rõ khi workspace chính đang dirty lúc bắt đầu chạy DAG.

- [ ] **Step 1: Write failing pure state tests in `crates/app/src/feature_state.rs`** (wave grouping, policy drafts, supervisor banner formatting)
- [ ] **Step 2: Run tests to verify RED**
- [ ] **Step 3: Implement state + GPUI layout in `feature_state.rs` & `feature_view.rs`**
- [ ] **Step 4: Run `cargo test -p agent-desk-app feature_state && cargo build --bin agent-desk` to verify GREEN**
- [ ] **Step 5: Commit**
  `git add crates/app/src/feature_state.rs crates/app/src/feature_view.rs && git commit -m "feat(app): add DAG wave list view, policy controls, supervisor banner, and merge actions"`

---

### Task 6: Mobile PWA Wave/List View & Rebuild `web/dist/`

**Files:**
- Modify: `web/src/lib/features.ts`
- Modify: `web/src/components/FeaturesView.tsx`
- Modify: `web/src/components/FeatureCreateSheet.tsx`
- Rebuild: `web/dist/`

**Interfaces:**
- Đồng bộ types + API client trong `web/src/lib/features.ts` với Task 4.
- Hiển thị **Wave/List View**, chọn `autonomyLevel` (Mức 1/2/3) và `templateId` khi tạo Feature, banner **Supervisor** gần nhất, khung `evaluationReport` và nút **Merge** / **Lưu Template**.

- [ ] **Step 1: Update `web/src/lib/features.ts` types & API helpers**
- [ ] **Step 2: Update `FeaturesView.tsx` & `FeatureCreateSheet.tsx`**
- [ ] **Step 3: Build PWA & run full verification gate**
  Run: `npm --prefix web run build && cargo test -p agent-desk-core && cargo test -p agent-desk-server && cargo build --bin agent-desk`
- [ ] **Step 4: Commit**
  `git add web/src/lib/features.ts web/src/components/FeaturesView.tsx web/src/components/FeatureCreateSheet.tsx web/dist && git commit -m "feat(web): add DAG wave view, autonomy selector, supervisor banner, and merge actions"`
