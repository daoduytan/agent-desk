# Hybrid Orchestration (Chặng 1: Lõi DAG + Worktree + Supervisor) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Xây dựng lõi thực thi DAG song song có cô lập git worktree, bảng quyết định Supervisor (Mức 1/2/3, mặc định Mức 2), và bước `EvaluateResult` trên `WorkflowEngine` theo hướng tương thích ngược 100%.

**Architecture:** Giữ `WorkflowEngine` làm bộ máy thực thi duy nhất và tách toàn bộ logic mới ra 3 module con độc lập (`workflow/dag.rs`, `worktree.rs`, `workflow/supervisor.rs`). Mở rộng các struct trong `workflow/models.rs` và `feature/models.rs` với `#[serde(default, skip_serializing_if = ...)]` để dữ liệu cũ không có `depends_on` vẫn chạy tuần tự nguyên vẹn.

**Tech Stack:** Rust Edition `2024`, Cargo Workspace `resolver = "2"`, `serde` / `serde_json`, `git` CLI qua `std::process::Command` (0 dependency ngoài mới).

**Spec:** [2026-12-25-hybrid-orchestration-agent-factory-design.md](../specs/2026-12-25-hybrid-orchestration-agent-factory-design.md)

## Global Constraints

- **0 dependency ngoài mới:** Không thêm crate vào `Cargo.toml` hay sửa `Cargo.lock`.
- **Ranh giới crate:** `crates/core` không phụ thuộc `gpui` hay `axum`.
- **Tương thích ngược wire format:** JSON `camelCase`; mọi field mới phải có `#[serde(default, skip_serializing_if = ...)]` (hoặc `deserialize_null_default`). Run/template không có `depends_on` chạy tuần tự y hệt hiện tại.
- **Storage:** `~/.agent-manager/hub.db` luôn chỉ đọc; không đụng repo thật ngoài `tempdir` trong unit test.
- **An toàn mã Rust:** Trả về `Result<T, E>` rõ ràng; tránh `unwrap()`/`expect()` trong code sản phẩm; dùng phép toán `saturating_*`/`checked_*` cho bộ đếm và giới hạn.
- **Cổng kiểm tra trước khi hoàn tất mỗi chặng:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` đều 0 error, 0 warning.

## Review Focus

- **Cycle & missing/self `depends_on`:** Input chứa tự trỏ (`A -> A`), tham chiếu id không tồn tại, hoặc vòng lặp (`A -> B -> C -> A`) phải trả `Err(WorkflowError::InvalidInput)` rõ ràng, không loop vô hạn hay panic.
- **Path traversal trong `worktree.rs`:** `run_id` hoặc `step_id` chứa `../`, `/`, hoặc khoảng trắng/ký tự lạ phải bị sanitize hoặc từ chối để worktree luôn nằm gọn trong `<workspace>/.worktrees/ad-*`.
- **Workspace chính dirty khi bắt đầu hoặc merge về `main`:** Bắt đầu DAG từ `HEAD` kèm cảnh báo (không tự stash); nút merge về `base_branch` phải từ chối nếu workspace chính dirty và abort sạch nếu conflict.
- **Trần ngân sách Supervisor (`max_retries_per_step`, `max_fix_steps`):** Khi retry/fix đạt trần hoặc hết `fallback_agents`, Supervisor phải trả `PauseForUser` ngay; không bao giờ cấp thêm lượt vượt trần.
- **Tương thích ngược legacy sequential & `worktree_isolated` session mode:** Step không có `depends_on` chạy đúng thứ tự mảng; step có `worktree_isolated: true` ép `WorkflowSessionMode::New` bên trong worktree để không sửa nhầm workspace chính.

---

### Task 1: Mở rộng Data Models cho DAG, `ExecutionPolicy` và `EvaluateResult`

**Files:**
- Modify: `crates/core/src/workflow/models.rs`
- Modify: `crates/core/src/feature/models.rs`

**Interfaces:**
- Produces (in `crates/core/src/workflow/models.rs`):
  - `pub struct WorkflowNodeLayout { pub x: i32, pub y: i32 }`
  - `pub enum AutonomyLevel { Conservative, Bounded, High }` (default `Bounded`)
  - `pub enum FailurePolicy { ContinueIndependent, FailFast }` (default `ContinueIndependent`)
  - `pub struct ExecutionPolicy { pub autonomy_level: AutonomyLevel, pub failure_policy: FailurePolicy, pub max_concurrency: usize, pub max_retries_per_step: usize, pub max_fix_steps: usize, pub fallback_agents: Vec<AgentType>, pub allow_auto_resolve_minor_conflicts: bool, pub evaluate_commands: Vec<String>, pub enable_ai_review: bool }`
    - `impl Default` (`Bounded`, `ContinueIndependent`, `max_concurrency: 3`, `max_retries_per_step: 2`, `max_fix_steps: 2`, `allow_auto_resolve_minor_conflicts: true`, `enable_ai_review: true`)
    - `pub fn normalized(&self) -> Self` (clamp `max_concurrency` vào `1..=6`)
  - `pub enum SupervisorEventKind { Retry, FallbackAgent, InjectFixStep, AutoResolveConflict, PauseForUser }`
  - `pub struct SupervisorEvent { pub id: String, pub step_id: String, pub kind: SupervisorEventKind, pub message: String, pub created_at_ms: i64 }`
  - `WorkflowStepKind::EvaluateResult` (`"evaluate_result"`)
  - Fields mới trên `WorkflowStepSpec`: `depends_on: Vec<String>`, `fallback_agents: Vec<AgentType>`, `worktree_isolated: bool`, `layout: Option<WorkflowNodeLayout>`, `injected_by_supervisor: bool`
  - Fields mới trên `WorkflowStepRun`: `worktree_path: String`, `worktree_branch: String`, `merged_into_feature: bool`
  - Fields mới trên `WorkflowTemplate`: `execution_policy: ExecutionPolicy`
  - Fields mới trên `WorkflowRun`: `execution_policy: ExecutionPolicy`, `base_branch: String`, `feature_branch: String`, `supervisor_events: Vec<SupervisorEvent>`, `fix_steps_used: usize`, `evaluation_report: String`
- Produces (in `crates/core/src/feature/models.rs`):
  - Fields mới trên `FeatureTask`: `depends_on: Vec<String>`, `fallback_agents: Vec<AgentType>`, `layout: Option<WorkflowNodeLayout>`, `worktree_branch: String`
  - Fields mới trên `Feature`: `template_id: String`, `feature_branch: String`, `base_branch: String`, `execution_policy: ExecutionPolicy`, `evaluation_report: String`

- [ ] **Step 1: Write failing round-trip & backward-compatibility serde tests**
  Thêm unit test trong `workflow/models.rs` và `feature/models.rs`:
  - `test_legacy_workflow_template_json_defaults_execution_policy_and_dag_fields`: parse JSON cũ không có `depends_on`, `executionPolicy`, `layout` → verify `depends_on.is_empty()`, `autonomy_level == AutonomyLevel::Bounded`, `failure_policy == FailurePolicy::ContinueIndependent`, `max_concurrency == 3`.
  - `test_execution_policy_normalized_clamps_concurrency`: `max_concurrency = 0 -> 1`, `max_concurrency = 99 -> 6`.
  - `test_evaluate_result_step_kind_wire_format`: serialize/deserialize `"evaluate_result"`.
  - `test_feature_legacy_json_defaults_dag_fields`: parse JSON `Feature` / `FeatureTask` cũ không có field mới → verify pass và default đúng.

- [ ] **Step 2: Run tests to verify they fail**
  Run: `cargo test -p agent-desk-core workflow::models::tests::test_legacy_workflow_template_json_defaults_execution_policy_and_dag_fields`
  Expected: FAIL (missing types/fields).

- [ ] **Step 3: Implement the types and optional serde fields**
  Thêm các struct/enum/fields đúng tên ở Interfaces vào `crates/core/src/workflow/models.rs` và `crates/core/src/feature/models.rs`. Đảm bảo dùng `#[serde(default, skip_serializing_if = ...)]` và `deserialize_null_default` đồng nhất với convention sẵn có của repo.

- [ ] **Step 4: Run tests to verify they pass**
  Run: `cargo test -p agent-desk-core workflow::models feature::models`
  Expected: PASS.

- [ ] **Step 5: Commit**
  ```bash
  git add crates/core/src/workflow/models.rs crates/core/src/feature/models.rs
  git commit -m "feat(core): add backward-compatible DAG and ExecutionPolicy models"
  ```

---

### Task 2: `crates/core/src/workflow/dag.rs` — Validate, Wave Layout & True-DAG Scheduling

**Files:**
- Create: `crates/core/src/workflow/dag.rs`
- Modify: `crates/core/src/workflow/mod.rs` (thêm `pub mod dag; pub use dag::*;`)

**Interfaces:**
- Consumes: `WorkflowStepSpec`, `WorkflowStepRun`, `WorkflowStepStatus`, `WorkflowError`
- Produces:
  - `pub fn is_legacy_sequential(steps: &[WorkflowStepSpec]) -> bool` (true nếu mọi step đều có `depends_on.is_empty()`)
  - `pub fn validate_dag(steps: &[WorkflowStepSpec]) -> Result<(), WorkflowError>` (chặn id rỗng/trùng, self-loop, missing dependency id, cycle)
  - `pub fn compute_waves(steps: &[WorkflowStepSpec]) -> Result<Vec<Vec<usize>>, WorkflowError>` (nhóm index step theo wave; legacy sequential trả `[[0], [1], ...]`)
  - `pub fn ready_step_indices(steps: &[WorkflowStepRun], legacy_sequential: bool) -> Vec<usize>` (chỉ mở khoá khi mọi parent đã `Completed` **và** nếu parent `spec.worktree_isolated` thì `merged_into_feature == true`; legacy thì chỉ mở step `Pending` đầu tiên khi mọi step trước đó đã terminal `Completed`/`Skipped`)
  - `pub fn transitive_dependents(steps: &[WorkflowStepSpec], root_id: &str) -> Vec<usize>` (dùng khi 1 nhánh fail hẳn để đánh dấu các nhánh phụ thuộc bắc cầu)

- [ ] **Step 1: Write failing unit tests in `crates/core/src/workflow/dag.rs`**
  - `test_validate_dag_rejects_self_loop`
  - `test_validate_dag_rejects_missing_dependency`
  - `test_validate_dag_rejects_cycle` (A → B → C → A)
  - `test_validate_dag_rejects_duplicate_step_id`
  - `test_compute_waves_groups_parallel_branches_and_join` (A, B ở wave 0; C phụ thuộc A, B ở wave 1; Eval phụ thuộc C ở wave 2)
  - `test_ready_step_indices_requires_merge_for_isolated_parent` (parent `Completed` nhưng `merged_into_feature == false` → child chưa ready; sau khi `merged_into_feature == true` → child ready)
  - `test_ready_step_indices_legacy_sequential_only_returns_next_step`
  - `test_transitive_dependents_finds_downstream_chain`

- [ ] **Step 2: Run test to verify it fails**
  Run: `cargo test -p agent-desk-core workflow::dag::tests`
  Expected: FAIL (module not defined).

- [ ] **Step 3: Implement `crates/core/src/workflow/dag.rs` and export in `workflow/mod.rs`**
  Dùng Kahn's algorithm cho `validate_dag` và `compute_waves`.

- [ ] **Step 4: Run tests to verify they pass**
  Run: `cargo test -p agent-desk-core workflow::dag::tests`
  Expected: PASS.

- [ ] **Step 5: Commit**
  ```bash
  git add crates/core/src/workflow/dag.rs crates/core/src/workflow/mod.rs
  git commit -m "feat(core): add workflow DAG validator, wave builder, and scheduler helpers"
  ```

---

### Task 3: `crates/core/src/worktree.rs` — Git Worktree Manager & Merge to Feature Branch

**Files:**
- Create: `crates/core/src/worktree.rs`
- Modify: `crates/core/src/lib.rs` (thêm `pub mod worktree;`)

**Interfaces:**
- Produces:
  - `pub const WORKTREE_DIR_NAME: &str = ".worktrees";`
  - `pub const WORKTREE_PREFIX: &str = "ad-";`
  - `pub struct WorktreeHandle { pub path: PathBuf, pub branch: String }`
  - `pub struct ConflictSummary { pub files: Vec<String>, pub has_binary: bool, pub has_delete_modify: bool }`
    - `pub fn is_minor(&self) -> bool` (`!files.is_empty() && files.len() <= 3 && !has_binary && !has_delete_modify`)
  - `pub enum MergeOutcome { Merged, Conflict(ConflictSummary) }`
  - `pub fn sanitize_segment(raw: &str) -> Result<String, CoreError>` (chỉ cho `[a-zA-Z0-9_-]`, chặn `..`, `/`, rỗng)
  - `pub fn current_branch_and_dirty(repo_root: &Path) -> Result<(String, bool), CoreError>`
  - `pub fn ensure_feature_branch(repo_root: &Path, feature_branch: &str) -> Result<(), CoreError>` (tạo từ `HEAD` nếu chưa tồn tại; không checkout đổi branch trên `repo_root`)
  - `pub fn prepare_integration_worktree(repo_root: &Path, run_id: &str, feature_branch: &str) -> Result<WorktreeHandle, CoreError>`
  - `pub fn prepare_step_worktree(repo_root: &Path, run_id: &str, step_id: &str, feature_branch: &str) -> Result<WorktreeHandle, CoreError>`
  - `pub fn commit_all_if_dirty(worktree_path: &Path, message: &str) -> Result<bool, CoreError>`
  - `pub fn merge_step_into_integration(integration_path: &Path, step_branch: &str) -> Result<MergeOutcome, CoreError>`
  - `pub fn abort_merge(integration_path: &Path) -> Result<(), CoreError>`
  - `pub fn remove_worktree_and_branch(repo_root: &Path, handle: &WorktreeHandle, delete_branch: bool) -> Result<(), CoreError>`
  - `pub fn merge_feature_into_base(repo_root: &Path, base_branch: &str, feature_branch: &str) -> Result<MergeOutcome, CoreError>` (yêu cầu workspace chính sạch; abort nếu conflict)
  - `pub fn cleanup_orphan_worktrees(repo_root: &Path, active_run_ids: &HashSet<String>) -> Result<usize, CoreError>` (chỉ xoá thư mục bắt đầu bằng `ad-` không thuộc `active_run_ids`)

- [ ] **Step 1: Write failing unit tests in `crates/core/src/worktree.rs`**
  Tạo helper `TempGitRepo` dùng `std::env::temp_dir()` + tên duy nhất theo process id/counter và `impl Drop` tự xoá thư mục (không thêm crate `tempfile` để giữ 0 dependency mới).
  - `test_sanitize_segment_blocks_path_traversal` (`"../evil"`, `"a/b"`, `""` → `Err`)
  - `test_parallel_worktrees_merge_cleanly_without_touching_main` (2 step sửa 2 file khác nhau → merge vào `feature_branch`, workspace chính không đổi)
  - `test_merge_detects_minor_conflict_on_same_line` (`MergeOutcome::Conflict(s)` với `s.is_minor() == true`, `s.files.len() == 1`)
  - `test_merge_feature_into_base_rejects_dirty_workspace`
  - `test_cleanup_orphan_worktrees_only_removes_ad_prefixed_inactive_entries`

- [ ] **Step 2: Run tests to verify they fail**
  Run: `cargo test -p agent-desk-core worktree::tests`
  Expected: FAIL (module not defined).

- [ ] **Step 3: Implement `crates/core/src/worktree.rs` and export in `crates/core/src/lib.rs`**
  Chạy `git` CLI qua `std::process::Command` với `-C <path>`, không dùng shell interpolation.

- [ ] **Step 4: Run tests to verify they pass**
  Run: `cargo test -p agent-desk-core worktree::tests`
  Expected: PASS.

- [ ] **Step 5: Commit**
  ```bash
  git add crates/core/src/worktree.rs crates/core/src/lib.rs
  git commit -m "feat(core): add isolated git worktree manager and feature branch merger"
  ```

---

### Task 4: `crates/core/src/workflow/supervisor.rs` — Quyết định Tự chủ Mức 1/2/3

**Files:**
- Create: `crates/core/src/workflow/supervisor.rs`
- Modify: `crates/core/src/workflow/mod.rs` (thêm `pub mod supervisor; pub use supervisor::*;`)

**Interfaces:**
- Consumes: `AutonomyLevel`, `ExecutionPolicy`, `SupervisorEventKind`, `AgentType`, `ConflictSummary`
- Produces:
  - `pub enum FailureReason { Transient, QuotaOrRepeatedFailure, VerificationFailed, MergeConflict(ConflictSummary), ScopeViolation }`
  - `pub struct FailureContext { pub step_id: String, pub reason: FailureReason, pub attempts_used: usize, pub fix_steps_used: usize, pub current_agent: Option<AgentType>, pub tried_agents: Vec<AgentType>, pub step_fallbacks: Vec<AgentType> }`
  - `pub enum SupervisorDecision { Retry, FallbackAgent(AgentType), InjectFixStep { reason: String }, AutoResolveConflict { files: Vec<String> }, PauseForUser { reason: String } }`
  - `impl SupervisorDecision { pub fn event_kind(&self) -> SupervisorEventKind }`
  - `pub fn decide_supervisor_action(policy: &ExecutionPolicy, ctx: &FailureContext) -> SupervisorDecision`
  - `pub fn next_fallback_agent(step_fallbacks: &[AgentType], policy_fallbacks: &[AgentType], current: Option<AgentType>, tried: &[AgentType]) -> Option<AgentType>`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/workflow/supervisor.rs`**
  - `test_conservative_retries_transient_only_and_pauses_otherwise`
  - `test_bounded_retries_then_falls_back_in_step_then_policy_order`
  - `test_bounded_injects_fix_step_until_cap_then_pauses`
  - `test_bounded_auto_resolves_minor_conflict_only_when_allowed`
  - `test_bounded_pauses_on_binary_or_large_conflict`
  - `test_scope_violation_always_pauses_even_in_high_autonomy`
  - `test_high_autonomy_doubles_retry_and_fix_caps`

- [ ] **Step 2: Run tests to verify they fail**
  Run: `cargo test -p agent-desk-core workflow::supervisor::tests`
  Expected: FAIL (module not defined).

- [ ] **Step 3: Implement `crates/core/src/workflow/supervisor.rs` and export in `workflow/mod.rs`**
  Pure deterministic state machine — không I/O, không lock.

- [ ] **Step 4: Run tests to verify they pass**
  Run: `cargo test -p agent-desk-core workflow::supervisor::tests`
  Expected: PASS.

- [ ] **Step 5: Commit**
  ```bash
  git add crates/core/src/workflow/supervisor.rs crates/core/src/workflow/mod.rs
  git commit -m "feat(core): add bounded-autonomy workflow supervisor decision engine"
  ```

---

### Task 5: Biên dịch Feature DAG & Lưu ngược thành `WorkflowTemplate`

**Files:**
- Modify: `crates/core/src/feature/compiler.rs`

**Interfaces:**
- Consumes: `Feature`, `FeatureTask`, `ExecutionPolicy`, `WorkflowStepSpec`, `WorkflowStepKind::EvaluateResult`, `WorkflowTemplate`, `validate_dag`
- Produces:
  - Cập nhật `compile_feature_run(...)` trong `feature/compiler.rs`:
    - Nếu Feature có bất kỳ task nào khai báo `depends_on` không rỗng → gắn `depends_on` tương ứng giữa các step biên dịch của task cha (step cuối cùng của task cha, sau `Checkpoint` nếu ở chế độ `Confirm`) → step đầu của task con.
    - Bật `worktree_isolated: true` cho `AgentPrompt` khi ở chế độ DAG.
    - Nối step cuối `WorkflowStepKind::EvaluateResult` phụ thuộc vào mọi leaf task (khi `evaluate_commands` không rỗng hoặc `enable_ai_review` bật).
    - Nếu không có task nào khai báo `depends_on` → giữ nguyên output tuần tự cũ.
  - `pub fn export_feature_as_template(feature: &Feature, name: &str) -> Result<WorkflowTemplate, FeatureError>` (lược bỏ `UpdateTaskStatus`/`Checkpoint` bọc tự sinh, strip `task_id`/`session_id`, giữ `depends_on`, `agent_type`, `fallback_agents`, `layout`, `execution_policy`).

- [ ] **Step 1: Write failing unit tests in `crates/core/src/feature/compiler.rs`**
  - `test_compile_feature_dag_wires_dependencies_and_evaluate_step`
  - `test_compile_feature_confirm_mode_gates_downstream_after_checkpoint`
  - `test_compile_feature_without_depends_on_stays_sequential`
  - `test_export_feature_as_template_strips_wrapper_steps_and_runtime_ids`

- [ ] **Step 2: Run tests to verify they fail**
  Run: `cargo test -p agent-desk-core feature::compiler::tests`
  Expected: FAIL.

- [ ] **Step 3: Implement DAG compilation and `export_feature_as_template` in `crates/core/src/feature/compiler.rs`**
  Validate bằng `validate_dag` trước khi trả `StartRunInput`.

- [ ] **Step 4: Run tests to verify they pass**
  Run: `cargo test -p agent-desk-core feature::compiler::tests`
  Expected: PASS.

- [ ] **Step 5: Commit**
  ```bash
  git add crates/core/src/feature/compiler.rs
  git commit -m "feat(core): compile DAG features with EvaluateResult and export as template"
  ```

---

### Task 6: Nối Parallel DAG Scheduler & `EvaluateResult` vào `WorkflowEngine` + Cổng kiểm tra

**Files:**
- Modify: `crates/core/src/workflow/engine.rs`

**Interfaces:**
- Consumes: `dag::{is_legacy_sequential, validate_dag, ready_step_indices, transitive_dependents}`, `supervisor::{decide_supervisor_action, FailureContext, FailureReason, SupervisorDecision}`, `worktree::{...}`
- Produces:
  - Khi `run` là legacy sequential (`is_legacy_sequential(&steps)`): giữ nguyên đường chạy cũ không đổi.
  - Khi `run` là DAG:
    - Khởi tạo `feature_branch` (nếu rẽ từ Feature hoặc có step `worktree_isolated`) và `integration` worktree.
    - Chạy scheduler loop lấy `ready_step_indices`, spawn tối đa `execution_policy.normalized().max_concurrency` nhánh đồng thời trên worktree riêng.
    - Force `WorkflowSessionMode::New` cho step `worktree_isolated: true`; ghép `{{prev_output}}` từ output của các parent trực tiếp.
    - **Không giữ `WorkflowEngine::mu`** khi gọi agent runner, `git` worktree, hoặc `WorkflowTaskHook`.
    - Merge tuần tự qua 1 `merge_lock` sau khi nhánh xong (ở `Confirm`, merge **sau khi** người dùng duyệt `Checkpoint`).
    - Khi lỗi / conflict: gọi `decide_supervisor_action`, ghi `SupervisorEvent`, xử lý retry/fallback/fix/resolve conflict nhỏ, hoặc áp `ContinueIndependent` / `FailFast`.
    - Thực thi `WorkflowStepKind::EvaluateResult` trên integration worktree: chỉ chạy `evaluate_commands` đã được user phê duyệt trong policy + optional AI review nếu `enable_ai_review` bật; lưu `evaluation_report`.

- [ ] **Step 1: Write failing integration tests in `crates/core/src/workflow/engine.rs`**
  - `test_dag_run_executes_independent_branches_concurrently_before_join`: dùng `Arc<Barrier>` hoặc `AtomicUsize` high-water mark trong mock runner để chứng minh A & B chạy đồng thời, C chỉ chạy sau khi A & B đã xong.
  - `test_dag_run_continue_independent_finishes_healthy_branch_then_pauses`: A fail hẳn, B không phụ thuộc A vẫn chạy xong; C phụ thuộc A bị đánh dấu `Skipped`; run kết thúc ở `Paused`.
  - `test_legacy_sequential_run_preserves_existing_behavior` (verify toàn bộ test cũ trong `workflow::engine` vẫn xanh).

- [ ] **Step 2: Run new DAG engine tests to verify they fail**
  Run: `cargo test -p agent-desk-core test_dag_run_`
  Expected: FAIL.

- [ ] **Step 3: Implement minimal DAG scheduler branch inside `WorkflowEngine`**
  Gọi sang `dag.rs`, `worktree.rs`, `supervisor.rs` thay vì nhồi logic trực tiếp vào `engine.rs`.

- [ ] **Step 4: Run full verification gate**
  Run (with `NotificationTimeoutSeconds: 120`, retry with `BypassSandbox: true` if localhost TCP or xcode_select is blocked):
  ```bash
  cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo build --bin agent-desk
  ```
  Expected: 0 error, 0 warning, toàn bộ test pass.

- [ ] **Step 5: Commit**
  ```bash
  git add crates/core/src/workflow/engine.rs
  git commit -m "feat(core): wire parallel DAG scheduler, worktrees, and supervisor into WorkflowEngine"
  ```
