# Kế hoạch triển khai Chặng 4C-2 — Workflows Nâng Cao (Chain Steps, Sửa Tail Steps, Đổi Project & Spotlight)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Gắn chuỗi workflow ngay trong Composer (`+ Chain steps`) trên cả Desktop GPUI và Mobile PWA, cho phép sửa phần đuôi của run đang chạy kèm đổi Project, và đưa Workflows vào Spotlight `Cmd+K` — chỉ dùng API engine đã có từ 4C-1.

**Architecture:**
- **`crates/app/src/workflow_state.rs`:** Thêm toàn bộ pure state mới — `WorkflowAttachDraft` (source/template/combine mode/tail steps + `build_start_run_input`), `WorkflowRunStepsEditorDraft` (locked prefix + tail editable + prune), các helper eligibility. Unit test chạy không cần GPU.
- **`crates/app/src/{workflow_view.rs, view.rs, state.rs}`:** Nối UI GPUI — nút `+ Chain steps` + popover + chip trong `render_composer_bar`, modal `ActiveModal::WorkflowAttachEditor`, nhánh dispatch trong `submit_prompt`, editor tail trong `render_workflow_run_detail`, hai `SpotlightItemKind` mới.
- **`web/src/lib/workflows.ts` + components:** Helper TS mirror hành vi Rust (`buildAttachedWorkflowRunInput`, `collectWorkflowTargetSessions`, `canEditWorkflowRunSteps`, `getEditableStepStartIndex`), `WorkflowAttachBar.tsx` mới trong `SessionDetail`, mở rộng `WorkflowStepEditor` (`lockedSteps`, `allowExistingSession`) và thêm editor vào `WorkflowsView`.
- **Không đổi `crates/core` / `crates/server` / schema / wire format.** Mọi thao tác đi qua `WorkflowEngine` sẵn có.

**Tech Stack:** Rust `2024`, GPUI `0.2.2`, `agent-desk-core` workflow API, React 19, TypeScript 5, Vite 6 (**0 dependency mới**).

**Spec:** [2026-12-16-stage4c2-workflows-advanced-design.md](../specs/2026-12-16-stage4c2-workflows-advanced-design.md)

## Global Constraints
- **0 dependency ngoài mới:** `git diff --stat -- Cargo.toml Cargo.lock crates/*/Cargo.toml web/package.json web/package-lock.json` phải rỗng ở cuối chặng.
- **Không sửa `crates/core` và `crates/server`:** nếu thấy thiếu API, dừng lại báo cáo; không tự mở rộng.
- **Chỉ dùng API engine đã có:** `WorkflowEngine::{start_run, update_run_steps, update_run_project, get_run, find_editable_step_start_index}`, `StartRunInput`, `UpdateRunProjectInput`, `validate_workflow_step_specs`, `MAX_WORKFLOW_NAME_CHARS`.
- **Thứ tự lưu run editor: `update_run_steps` TRƯỚC, `update_run_project` SAU** (cố ý khác Go) để tránh dispatch bước `Pending` làm mốc sửa nhảy lên và ghi lại bước vừa chạy.
- **Prompt rỗng được gửi khi có attach draft**; không có attach thì giữ nguyên hành vi chặn prompt rỗng hiện tại.
- **Không `@`-mention, không starter presets, không attach trong `NewSessionSheet` mobile, không editor bước trong panel chat.**
- **An toàn code:** không `.unwrap()`/`.expect()` ngoài test; `saturating_*` cho index/đếm; cắt chuỗi theo biên `char` qua `truncate_chars`; giữ IME guard + `Escape` + focus restore cho mọi `ComposerInput` mới.
- **Mobile:** không `window.confirm()`; bottom-sheet + nút cảm ứng đủ lớn; giữ class BEM hiện có.
- **macOS toolchain:** luôn `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`, đặt `NotificationTimeoutSeconds` 60–120s, chỉ dùng `BypassSandbox: true` cho test socket localhost.
- **Không commit** `web/node_modules`, `target/`, `.DS_Store`.

## Review Focus
1. **Gửi với prompt rỗng + attach:** một lần bấm Gửi chỉ được tạo **một** run, không gửi kèm chat message, và lỗi mạng không được nuốt prompt đã gõ → ghim test ở **Task 1, Task 4, Task 7 & Task 8**.
2. **Thứ tự lưu steps → project:** nếu đảo lại, bước vừa dispatch bị ghi đè lần hai (chạy lặp); test phải khẳng định thứ tự gọi qua một fake closure → ghim ở **Task 5 & Task 9**.
3. **Prune locked prefix khi run tiến bước trong lúc editor mở:** so theo `id`, bỏ qua bước không id, đóng editor khi hết bước → ghim ở **Task 2, Task 5 & Task 9**.
4. **Phiên đích `existing`:** option bị disable phải kèm lý do (đang workflow / có hàng chờ / IDE ngoài); phiên "đang chạy (sẽ đợi xong)" vẫn chọn được; server có thể trả `409 session_has_queue` → phải hiển thị lỗi và giữ draft → ghim ở **Task 2, Task 4, Task 5, Task 7 & Task 9**.
5. **Spotlight ổn định:** `identity_key` không đổi giữa các lần rebuild, run active xếp trước, chọn template mở Launcher với đúng `template_id`, chọn run mở đúng tab/detail → ghim ở **Task 6**.

## Tổng quan cấu trúc file & 10 Task

| Task | Khu vực | Trọng tâm & file chính |
| :--- | :--- | :--- |
| **Task 1** | `crates/app` *(pure state)* | `workflow_state.rs`: `WorkflowAttachSource`, `WorkflowAttachCombineMode`, `WorkflowAttachDraft`, `AttachRunTarget`, `build_start_run_input`, `validate`, `preview_steps`. |
| **Task 2** | `crates/app` *(pure state)* | `workflow_state.rs`: `WorkflowRunStepsEditorDraft`, `prune_locked_prefix`, `can_send_with_attach`, `can_attach_workflow`, field `attach`/`run_editor`/`attach_popover_open` + methods trên `WorkflowUiState`. |
| **Task 3** | `crates/app` *(GPUI surface)* | `workflow_view.rs` + `view.rs` + `state.rs`: nút `+ Chain steps`, popover, chip, `ActiveModal::WorkflowAttachEditor`, biến thể `WorkflowStepEditorTarget::Attach`, prefill template editor từ steps. |
| **Task 4** | `crates/app` *(GPUI dispatch)* | `view.rs` + `workflow_view.rs`: `allow_empty_submit` khi có attach, nhánh dispatch trong `submit_prompt`, `engine.start_run` nền, xử lý lỗi/restore, hỗ trợ `new_session_draft`. |
| **Task 5** | `crates/app` *(GPUI run editor)* | `workflow_view.rs` + `workflow_state.rs`: nút `Sửa bước`, section locked + tail, select `existing`, project chips, lưu steps→project, prune khi refresh. |
| **Task 6** | `crates/app` *(Spotlight)* | `state.rs` + `view.rs`: `SpotlightItemKind::{WorkflowTemplate, WorkflowRun}`, rows empty/search, badge, `execute_spotlight_item`, tests. |
| **Task 7** | `web/` *(helpers)* | `lib/workflows.ts` + `tests/workflows.test.ts`: draft TS, `buildAttachedWorkflowRunInput`, `collectWorkflowTargetSessions`, `canEditWorkflowRunSteps`, `getEditableStepStartIndex`. |
| **Task 8** | `web/` *(attach UI)* | `components/WorkflowAttachBar.tsx` mới, `SessionDetail.tsx`, `App.tsx`, `styles.css`. |
| **Task 9** | `web/` *(run editor)* | `WorkflowsView.tsx`, `WorkflowTemplateSheet.tsx` (`lockedSteps`, `allowExistingSession`, `targetSessions`), `styles.css`. |
| **Task 10** | `web/dist` + gates | Rebuild `web/dist/`, chạy đủ 7 cổng kiểm tra, xác nhận manifest rỗng. |

---

### Task 1: Pure State — `WorkflowAttachDraft` & `build_start_run_input`

**Files:**
- Modify: `crates/app/src/workflow_state.rs`
- Test: `crates/app/src/workflow_state.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `WorkflowTemplate`, `WorkflowStepSpec`, `WorkflowStepDraft`, `WorkflowSessionMode`, `StartRunInput`, `validate_workflow_step_specs`, `truncate_chars`, `MAX_WORKFLOW_NAME_CHARS`, `project_name_from_path`, helper nội bộ `move_step_in_list`, `insert_variable_in_step_list`.
- Produces:
  - `pub enum WorkflowAttachSource { Template, Custom }`
  - `pub enum WorkflowAttachCombineMode { Append, TemplateVars }` (`Default = Append`)
  - `pub struct WorkflowAttachDraft { pub source: WorkflowAttachSource, pub template_id: Option<String>, pub template_name: Option<String>, pub combine_mode: WorkflowAttachCombineMode, pub steps: Vec<WorkflowStepDraft>, pub active_step_index: usize, pub error: Option<String> }`
  - `pub struct AttachRunTarget<'a> { pub workspace_path: &'a str, pub project_name: &'a str, pub node_id: &'a str, pub attach_session_id: &'a str, pub parent_session_id: &'a str, pub group_id: &'a str, pub session_title: &'a str, pub default_agent: Option<AgentType>, pub first_step_session_mode: Option<WorkflowSessionMode> }`
  - Methods: `from_template(&WorkflowTemplate) -> Self`, `from_custom() -> Self`, `from_existing_session(&Session) -> Self`, `uses_template_variables(&self) -> bool`, `title_label(&self) -> String`, `preview_steps(&self, prompt: &str) -> Vec<String>`, `add_step(&mut self, kind: WorkflowStepKind) -> bool`, `remove_step(&mut self, index: usize) -> bool`, `move_step_up/down(&mut self, index: usize) -> bool`, `set_step_mode(&mut self, index: usize, mode: WorkflowSessionMode) -> bool`, `set_target_session(&mut self, index: usize, session_id: &str) -> bool`, `insert_variable(&mut self, index: usize, token: &str) -> bool`, `validate(&self) -> Result<(), String>`, `build_start_run_input(&self, prompt: &str, target: &AttachRunTarget<'_>) -> Result<StartRunInput, String>`.

- [ ] **Step 1: Viết test FAIL cho Task 1**

Thêm vào `mod tests` của `workflow_state.rs`:
```rust
#[test]
fn attach_draft_from_template_picks_combine_mode_and_drops_run_specific_fields() {
    // template có {{title}} -> TemplateVars; template thường -> Append.
    // steps copy: id rỗng, target_session_id rỗng.
}

#[test]
fn attach_draft_append_prepends_prompt_step_and_truncates_run_name() {
    // prompt "Fix login bug\nmore" + 2 bước template "Review"
    // -> steps.len() == 3, steps[0].prompt == prompt, steps[0].title == "Fix login bug",
    //    input_title == "Fix login bug", input_description == prompt,
    //    name == "Review · Fix login bug".
}

#[test]
fn attach_draft_template_vars_keeps_steps_and_uses_prompt_as_input_vars() {
    // combine_mode = TemplateVars -> steps.len() == template.steps.len(),
    // input_title/input_description lấy từ prompt.
}

#[test]
fn attach_draft_allows_empty_prompt_and_falls_back_to_template_name() {
    // prompt = "" -> Ok, name == template_name, steps không thêm bước 1.
}

#[test]
fn attach_draft_rejects_invalid_steps_and_sets_template_id_only_for_template_source() {
    // bước agent prompt rỗng -> Err chứa "prompt";
    // existing thiếu target -> Err; NUL trong tên -> Err; source Custom -> template_id None.
}

#[test]
fn attach_draft_first_step_session_mode_forces_new_for_new_session_draft() {
    // target.first_step_session_mode = Some(New) -> steps[0].session_mode == Some(New),
    // nhưng bước existing giữ nguyên Existing.
}
```

- [ ] **Step 2: Chạy test xác nhận FAIL**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app attach_draft`
Expected: FAIL — `WorkflowAttachDraft` chưa tồn tại (compile error).

- [ ] **Step 3: Triển khai state & builder**

Trong `workflow_state.rs`, đặt hai enum + struct ngay sau `WorkflowRunLauncherMode`, và `impl WorkflowAttachDraft` ngay trước `WorkflowRunLauncherDraft`. Chi tiết bắt buộc:
- `from_template`: `steps = tpl.steps.iter().map(WorkflowStepDraft::from_spec).map(|mut s| { s.id.clear(); s.target_session_id.clear(); s })`; `combine_mode` = `TemplateVars` nếu có prompt chứa `{{title}}`/`{{description}}`.
- `from_existing_session`: một bước `agent_prompt(Existing)` với `target_session_id = session.id`, `title = truncate_chars(session.title, 60)` fallback `session.id`.
- `build_start_run_input`: dựng `Vec<WorkflowStepSpec>` từ `steps.iter().map(WorkflowStepDraft::to_spec)`; prepend bước 1 khi `Append` + prompt không rỗng (title = dòng đầu 60 ký tự); validate bằng `validate_workflow_step_specs(&specs, false, false, true)`; kiểm tra thêm bước `existing` phải có target; dựng `name` theo `"<template_name> · <short_title>"` rồi `truncate_chars(.., 80)`; `template_id` chỉ set khi `source == Template`; các field còn lại copy từ `AttachRunTarget`; `task_id`/`auto_approve` để rỗng/`None`.
- Dùng lại `project_name_from_path` khi `target.project_name.trim()` rỗng.

- [ ] **Step 4: Chạy test xác nhận PASS**

Run:
```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app attach_draft
```
Expected: 6 test PASS, `fmt` sạch.

- [ ] **Step 5: Commit**

```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/app/src/workflow_state.rs
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(app): add workflow attach draft and start-run input builder"
```

---

### Task 2: Pure State — Run Tail Editor, Prune & Eligibility Helpers

**Files:**
- Modify: `crates/app/src/workflow_state.rs`
- Test: `crates/app/src/workflow_state.rs`

**Interfaces:**
- Consumes: `WorkflowEngine::find_editable_step_start_index`, `WorkflowRun`, `WorkflowStepDraft`, `ComposerEligibility`, helper `move_step_in_list`/`insert_variable_in_step_list`.
- Produces:
  - `pub struct WorkflowRunStepsEditorDraft { pub run_id: String, pub locked_steps: Vec<WorkflowStepDraft>, pub steps: Vec<WorkflowStepDraft>, pub active_step_index: usize, pub workspace_path: String, pub project_name: String, pub error: Option<String>, pub submitting: bool }`
  - `impl WorkflowRunStepsEditorDraft`: `from_run(&WorkflowRun) -> Option<Self>`, `is_workspace_dirty(&self, run: &WorkflowRun) -> bool`, `set_workspace(&mut self, workspace_path: String, project_name: String)`, `add_step/remove_step/move_step_up/move_step_down/insert_variable`, `set_step_mode(&mut self, index: usize, mode: WorkflowSessionMode) -> bool`, `set_target_session(&mut self, index: usize, session_id: &str) -> bool`, `build_steps(&self) -> Result<Vec<WorkflowStepSpec>, String>`, `prune_locked_prefix(&mut self, run: &WorkflowRun) -> bool`.
  - `pub fn can_send_with_attach(eligibility: ComposerEligibility) -> bool`
  - `WorkflowUiState` thêm field: `pub attach: Option<WorkflowAttachDraft>`, `pub attach_popover_open: bool`, `pub run_editor: Option<WorkflowRunStepsEditorDraft>`; method `pub fn set_attach(&mut self, draft: Option<WorkflowAttachDraft>)`, `pub fn toggle_attach_popover(&mut self)`, `pub fn open_run_editor(&mut self, run: &WorkflowRun) -> bool`, `pub fn close_run_editor(&mut self)`.
  - `WorkflowUiState::replace_workflows` (đã có) cập nhật thêm: nếu `run_editor` đang mở, tìm run cùng `run_id` trong danh sách mới → `prune_locked_prefix`; nếu `steps` rỗng thì đóng editor.

- [ ] **Step 1: Viết test FAIL cho Task 2**

```rust
#[test]
fn run_steps_editor_from_run_locks_prefix_and_rejects_terminal_runs() {
    // Running, current_step_index = 1, status Pending -> locked 1, editable từ 1.
    // Completed -> None; Cancelled -> None.
}

#[test]
fn run_steps_editor_prune_locked_prefix_drops_only_known_ids() {
    // run tiến thêm 1 bước -> prune bỏ đúng bước có id trùng, giữ bước id rỗng.
    // trả true khi có thay đổi, false khi không.
}

#[test]
fn run_steps_editor_workspace_dirty_ignores_trailing_slash_and_whitespace() {
    // "/tmp/a/" vs "/tmp/a" -> false; "/tmp/b" -> true.
}

#[test]
fn can_send_with_attach_matches_composer_eligibility_matrix() {
    // Enabled & QueueWhileBusy -> true; DisabledWorkflowLocked + các trạng thái khác -> false.
}

#[test]
fn workflow_ui_state_attach_and_run_editor_lifecycle() {
    // set_attach(Some) -> popover đóng; open_run_editor(run) mở đúng run_id; close_run_editor xoá.
}

#[test]
fn replace_workflows_prunes_run_editor_and_closes_when_tail_is_locked() {
    // editor đang mở cho run 2 bước editable; run mới đã chạy xong 1 bước
    // -> prune còn 1 bước; run tiến hết -> editor đóng (None).
}
```

- [ ] **Step 2: Chạy test xác nhận FAIL**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app run_steps_editor can_send_with_attach`
Expected: FAIL (compile error — type chưa có).

- [ ] **Step 3: Triển khai**

- `from_run`: trả `None` khi `!matches!(run.status, Running | WaitingCheckpoint | Paused | Failed)`; `start = WorkflowEngine::find_editable_step_start_index(run)`; `locked_steps = run.steps[..start].iter().map(|s| WorkflowStepDraft::from_spec(&s.spec)).collect()`; `steps = run.steps[start..]...`; `active_step_index = 0`; `workspace_path = run.workspace_path.clone()`, `project_name = run.project_name.clone()`.
- `prune_locked_prefix`: tính `start` mới; nếu `start <= run.steps.len().saturating_sub(self.steps.len())` thì không đổi; ngược lại xây `HashSet` id các bước `< start` có id khác rỗng, `retain` các bước không nằm trong set, kẹp `active_step_index`, trả `true` nếu `len` giảm.
- `build_steps`: map `to_spec` + `validate_workflow_step_specs(&specs, false, false, true)` + kiểm tra `existing` target.
- `can_send_with_attach`: `matches!(eligibility, Enabled | QueueWhileBusy)`.
- `WorkflowUiState`: thêm field vào `Default`; `toggle_attach_popover` reset `error`; `open_run_editor` gán `run_editor` và trả `bool`; `replace_workflows` prune/đóng `run_editor` theo run mới (dùng `Vec::iter().find` theo `run_id`).

- [ ] **Step 4: Chạy test + clippy**

Run:
```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy -p agent-desk-app --all-targets -- -D warnings
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app workflow_state
```
Expected: PASS, 0 warning.

- [ ] **Step 5: Commit**

```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/app/src/workflow_state.rs
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(app): add run tail editor state and attach eligibility helpers"
```

---

### Task 3: GPUI — Nút `+ Chain steps`, Popover, Chip & Editor Modal

**Files:**
- Modify: `crates/app/src/view.rs` (`render_composer_bar` ~11659, `render_composer_picker_popover` ~11206, thêm `render_composer_attach_popover`, `render_composer_attach_chip`, handler mới)
- Modify: `crates/app/src/workflow_view.rs` (`WorkflowStepEditorTarget` ~441, `render_workflow_step_editor_section` ~3841, `handle_wf_step_*` ~976-1130, modal mới `render_workflow_attach_modal`)
- Modify: `crates/app/src/state.rs` (`ActiveModal` ~229, `close_composer_pickers` ~3446, `close_modal`)
- Modify: `crates/app/src/workflow_state.rs` (`WorkflowTemplateEditorDraft::from_steps`)

**Interfaces:**
- Consumes: Task 1 + Task 2 (`attach`, `set_attach`, `toggle_attach_popover`, `WorkflowAttachDraft::{from_template, from_custom, from_existing_session, set_step_mode}`), `collect_workflow_attachable_sessions`, `collect_workflow_project_options`.
- Produces:
  - `ActiveModal::WorkflowAttachEditor`
  - `WorkflowStepEditorTarget::Attach`
  - `WorkflowTemplateEditorDraft::from_steps(name: &str, steps: &[WorkflowStepDraft]) -> Self`
  - `WorkspaceState::select_session` xoá `workflows.attach` khi đổi sang phiên khác
  - `fn render_composer_attach_popover(&self, cx: &mut Context<Self>) -> Option<Div>`
  - `fn render_composer_attach_chip(&self, cx: &mut Context<Self>) -> Div`
  - `fn render_workflow_attach_modal(&self, cx: &mut Context<Self>) -> Stateful<Div>`
  - Handler ids: `composer-workflow-attach-btn`, `composer-wf-chip-edit`, `composer-wf-chip-remove`, `composer-wf-mode-append`, `composer-wf-mode-vars`, `composer-wf-chip-save-template`, `wf-attach-custom`, `wf-attach-handoff`, `wf-attach-template-{id}`, `wf-attach-editor-save`.

- [ ] **Step 1: Viết test FAIL cho `WorkflowTemplateEditorDraft::from_steps` và reset draft khi đổi phiên**

```rust
#[test]
fn template_editor_from_steps_prefills_name_and_sanitizes_existing_targets() {
    // steps có 1 bước existing + 1 checkpoint -> name đúng, bước existing thành Continue,
    // target_session_id rỗng, kind/checkpoint giữ nguyên.
}

#[test]
fn select_session_clears_attach_draft_when_switching_sessions() {
    // chọn cùng phiên -> giữ attach; đổi phiên khác -> attach = None.
}
```

- [ ] **Step 2: Chạy test xác nhận FAIL**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app template_editor_from_steps`
Expected: FAIL (method chưa có).

- [ ] **Step 3: Triển khai surface**

- `from_steps`: `WorkflowTemplateEditorDraft::new_blank()` rồi gán `name`, `steps` (bước `existing` đổi `session_mode = Continue`, clear `target_session_id`), `active_step_index = 0`.
- `state.rs`: thêm `ActiveModal::WorkflowAttachEditor`; `close_composer_pickers` thêm `self.workflows.attach_popover_open = false`; `close_modal` gọi `self.workflows.close_run_editor()` (Task 5 dùng) và **không** xoá `attach` (draft phải sống qua modal); `select_session` chỉ xoá `self.workflows.attach` khi `self.selected_session_id` thực sự đổi sang id khác.
- `view.rs` trong `render_composer_bar`:
  - thêm nút `＋ Chain steps` trong cụm trái (`id("composer-workflow-attach-btn")`), disable khi `self.state.has_active_workflow_for_session(sid)` hoặc `workflows.offline_unavailable`; badge nhỏ khi `attach.is_some()`;
  - chèn `render_composer_attach_chip` ngay trên textarea khi có draft;
  - thêm `render_composer_attach_popover` vào chuỗi popover hiện có (ưu tiên sau model/skill).
- `render_composer_attach_popover`: 3 mục như spec §5.1, danh sách template cuộn tối đa ~8 dòng, mỗi dòng gọi `set_attach(Some(from_template(tpl)))` + đóng popover; mục handoff lấy `collect_workflow_attachable_sessions(&self.state, session workspace)`, chọn option đầu tiên có `disabled_reason.is_none()`.
- Chip: tên + số bước + `Sửa bước` (mở `ActiveModal::WorkflowAttachEditor`) + 2 pill mode + `Lưu thành template` (mở `ActiveModal::WorkflowTemplateEditor` với `template_editor = from_steps(title, steps)`) + `×`.
- `workflow_view.rs`: `WorkflowStepEditorTarget::Attach` + route toàn bộ `handle_wf_step_*` sang `self.state.workflows.attach.steps`; `render_workflow_attach_modal` dùng `render_workflow_step_editor_section(Attach, ..)` + footer `Huỷ`/`Lưu`; modal render trong `render_active_modal` cạnh các modal workflow khác.

- [ ] **Step 4: Chạy fmt + clippy + test**

Run:
```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy -p agent-desk-app --all-targets -- -D warnings
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app
```
Expected: PASS, 0 warning.

- [ ] **Step 5: Commit**

```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/app/src
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(app): add composer chain-steps popover, chip, and step editor modal"
```

---

### Task 4: GPUI — Dispatch `start_run` từ Composer (kể cả prompt rỗng)

**Files:**
- Modify: `crates/app/src/view.rs` (`handle_submit_from_button` ~4274, `submit_prompt` ~4286, `sync_composer_state` ~3914)
- Modify: `crates/app/src/workflow_state.rs` (helper dựng `AttachRunTarget` từ state — thuần, có test)

**Interfaces:**
- Consumes: Task 1 `build_start_run_input`, Task 2 `can_send_with_attach`, `WorkflowEngine::start_run`, `format_workflow_error`, `MAX_FINISHED_WORKFLOW_RUNS_IN_STATE`.
- Produces:
  - `WorkspaceState::attach_run_target(&self) -> Option<AttachRunTarget<'_>>` — trả target cho phiên đang chọn hoặc cho `new_session_draft`.
  - `fn submit_attach_run(&mut self, prompt: String, window: &mut Window, cx: &mut Context<Self>)`.

- [ ] **Step 1: Viết test FAIL cho `attach_run_target`**

```rust
#[test]
fn attach_run_target_prefers_new_session_draft_and_marks_first_step_new() {
    // new_session_draft có workspace -> attach_session_id rỗng, first_step_session_mode = Some(New),
    // group_id/session_title lấy từ draft.
}

#[test]
fn attach_run_target_uses_selected_session_when_not_drafting() {
    // session thường -> attach_session_id = session.id, first_step_session_mode = None.
}

#[test]
fn attach_run_target_returns_none_without_draft_or_selected_session() {
    // không draft, không chọn phiên -> None (dispatch không thể xảy ra).
}
```

- [ ] **Step 2: Chạy test xác nhận FAIL**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app attach_run_target`
Expected: FAIL (method chưa có).

- [ ] **Step 3: Triển khai dispatch**

- `sync_composer_state`: gọi `composer.update(cx, |c, _| c.set_allow_empty_submit(self.state.workflows.attach.is_some()))` (chỉ main composer).
- `handle_submit_from_button`: khi `take_trimmed_prompt()` trả `None` nhưng `attach.is_some()` thì vẫn gọi `submit_prompt(String::new(), ..)`.
- `submit_prompt`: **trước** mọi nhánh hiện tại, nếu `attach.is_some()` thì gọi `self.submit_attach_run(prompt, window, cx)` và return. `submit_attach_run`:
  1. `if !can_send_with_attach(eligibility) { restore prompt; notify; return; }`
  2. `let Some(target) = state.attach_run_target() else { attach.error = Some("Chưa chọn phiên để gắn workflow.".into()); restore_text(prompt); return; }`;
  3. `let input = attach.build_start_run_input(&prompt, &target)` — lỗi thì `attach.error = Some(err)` + `restore_text`;
  4. `engine.start_run(input, now_ms)` trên `background_executor`, giống `submit_workflow_run_launcher` (cập nhật `templates`/`runs`, `select_run`, `open_workflows(Runs, Some(run_id))`, `refresh_workflows_from_engine` khi conflict);
  5. thành công: `set_attach(None)`, xoá composer text, đóng picker, `sync_composer_state`; lỗi: `attach.error = Some(format_workflow_error(..))`, `restore_text(prompt)`.
- Không gọi `send_session_prompt`/`enqueue_prompt` trong nhánh này.

- [ ] **Step 4: Chạy test + build**

Run:
```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy -p agent-desk-app --all-targets -- -D warnings
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/app/src
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(app): dispatch workflow runs from composer attach draft"
```

---

### Task 5: GPUI — Sửa Tail Steps & Đổi Project trên Run Detail

**Files:**
- Modify: `crates/app/src/workflow_view.rs` (`render_workflow_run_detail` ~1941, `WorkflowStepEditorTarget` ~441, `render_workflow_step_editor_section` ~3841, `handle_wf_step_*`, thêm `render_workflow_run_editor_section`, `handle_wf_run_editor_*`)
- Modify: `crates/app/src/workflow_state.rs` (hàm thuần `run_editor_save_plan` + helper prune nếu cần)
- Test: `crates/app/src/workflow_state.rs` (test thuần cho thứ tự lưu)

**Interfaces:**
- Consumes: Task 2 `WorkflowRunStepsEditorDraft`, `WorkflowEngine::update_run_steps`/`update_run_project`, `collect_workflow_project_options`, `collect_workflow_attachable_sessions`, `WorkflowAttachSessionOption`.
- Produces:
  - `WorkflowStepEditorTarget::RunEditor`
  - `fn render_workflow_run_editor_section(&self, run: &WorkflowRun, cx: &mut Context<Self>) -> Div`
  - `fn handle_wf_run_editor_save(&mut self, window: &mut Window, cx: &mut Context<Self>)`
  - Handler ids: `wf-detail-edit-steps`, `wf-run-editor-save`, `wf-run-editor-cancel`, `wf-run-editor-workspace-{index}`, `wf-run-editor-target-session`.

- [ ] **Step 1: Viết test FAIL cho thứ tự lưu (thuần)**

Tách logic thứ tự thành hàm thuần trong `workflow_state.rs`:
```rust
pub enum RunEditorSaveOp { Steps, Project }
pub fn run_editor_save_plan(workspace_changed: bool) -> Vec<RunEditorSaveOp>;
```
Test:
```rust
#[test]
fn run_editor_save_plan_writes_steps_before_project() {
    // workspace_changed=true -> vec![Steps, Project]; false -> vec![Steps].
}
```

- [ ] **Step 2: Chạy test xác nhận FAIL**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app run_editor_save_plan`
Expected: FAIL.

- [ ] **Step 3: Triển khai UI + handler**

- `render_workflow_run_detail`: thêm nút `Sửa bước` khi `WorkflowRunStepsEditorDraft::from_run(run).is_some()`; khi `run_editor` cùng `run_id` thì render section editor ngay dưới controls.
- Section editor:
  - project chips từ `collect_workflow_project_options` + `ComposerInput` cho đường dẫn (`sync` vào `run_editor.workspace_path`);
  - `Locked steps (n)` read-only từ `run_editor.locked_steps` (badge trạng thái lấy từ `run.steps[..start]`);
  - phần đuôi dùng `render_workflow_step_editor_section(RunEditor, ..)`; chế độ phiên thêm `Existing` + select từ `collect_workflow_attachable_sessions`, option `disabled_reason.is_some()` bị disable, hiển thị `status_hint`;
  - footer `Huỷ` / `Lưu thay đổi`, disable khi `submitting` hoặc `offline_unavailable`.
- `handle_wf_run_editor_save`: `build_steps()` → lỗi hiển thị; nếu ok, chạy trên background executor theo `run_editor_save_plan(dirty)`:
  `engine.update_run_steps(...)` rồi (nếu dirty) `engine.update_run_project(run_id, UpdateRunProjectInput { workspace_path, project_name, node_id: run.node_id.clone() }, now_ms)`; refresh `templates`+`runs`; đóng editor; lỗi bước nào báo bước đó.
- `refresh_workflows_from_engine` / `replace_workflows` path: việc prune đã nằm trong `WorkflowUiState::replace_workflows` (Task 2), nên UI chỉ cần gọi refresh như hiện tại.

- [ ] **Step 4: Chạy fmt + clippy + test**

Run:
```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy -p agent-desk-app --all-targets -- -D warnings
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/app/src
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(app): edit workflow run tail steps and execution project"
```

---

### Task 6: GPUI — Spotlight Workflows

**Files:**
- Modify: `crates/app/src/state.rs` (`SpotlightItemKind` ~277, `build_empty_spotlight_rows` ~3702, `build_search_spotlight_rows` ~3776, helper `identity_key`)
- Modify: `crates/app/src/view.rs` (`spotlight_kind_badge` ~1208, `execute_spotlight_item` ~2725)
- Test: `crates/app/src/state.rs`

**Interfaces:**
- Consumes: `WorkspaceState.workflows.{templates, runs}`, `WorkflowRunStatus`, `ActiveModal::WorkflowRunLauncher`.
- Produces:
  - `SpotlightItemKind::WorkflowTemplate { template_id: String }`
  - `SpotlightItemKind::WorkflowRun { run_id: String, status: WorkflowRunStatus, template_name: String }`
  - `identity_key` mới: `workflow-template:<id>`, `workflow-run:<id>`.

- [ ] **Step 1: Viết test FAIL**

```rust
#[test]
fn spotlight_empty_state_lists_active_workflow_runs_before_actions() {
    // 1 run active + 1 run completed -> rows có section "Workflows" chứa đúng 1 run active.
}

#[test]
fn spotlight_search_matches_workflow_template_and_run_names() {
    // query "review" khớp template name; query tên run khớp run;
    // subtitle template chứa "Template", subtitle run chứa trạng thái.
}

#[test]
fn spotlight_workflow_identity_keys_are_stable_and_distinct() {
    // identity_key == "workflow-template:wft-1" / "workflow-run:wfr-1" qua nhiều lần rebuild.
}
```

- [ ] **Step 2: Chạy test xác nhận FAIL**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app spotlight_`
Expected: FAIL.

- [ ] **Step 3: Triển khai**

- `state.rs`: thêm 2 kind + nhánh `identity_key`; `build_empty_spotlight_rows` chèn section `"Workflows"` sau session/action theo thứ tự spec (run active tối đa 5, sort `updated_at_ms` desc, tie-break `id`); `build_search_spotlight_rows` thêm vòng lặp template + run dùng `score_spotlight_match` (template secondaries: description, default project; run secondaries: template name, project, status label).
- `view.rs`: `spotlight_kind_badge` trả `("Workflow", 0x0ea5e9)` cho cả hai; `execute_spotlight_item`:
  - template → `close_active_modal_without_focus` + `state.active_modal = ActiveModal::WorkflowRunLauncher { template_id: Some(id), attach_session_id: None }` + `sync_composer_state`;
  - run → `close_active_modal_without_focus` + `state.open_workflows(WorkflowTab::Runs, Some(run_id))` + focus lại view.

- [ ] **Step 4: Chạy test + clippy**

Run:
```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy -p agent-desk-app --all-targets -- -D warnings
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app spotlight
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/app/src
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(app): surface workflows in spotlight"
```

---

### Task 7: Web Helpers — Attach Draft, Target Sessions & Run Edit Predicate

**Files:**
- Modify: `web/src/lib/workflows.ts`
- Test: `web/tests/workflows.test.ts`

**Interfaces:**
- Consumes: `WorkflowTemplate`, `WorkflowStepSpec`, `Session`, `WorkflowRun`, `StartWorkflowRunInput`, `validateWorkflowSteps`, `makeDefaultStepSpec`, `getActiveWorkflowForSession`.
- Produces:
  - `interface WorkflowAttachDraft { source: "template" | "custom"; templateId?: string; templateName?: string; combineMode: "append" | "template_vars"; steps: WorkflowStepSpec[] }`
  - `interface WorkflowTargetSession { session: Session; inWorkflow: boolean; externalRunning: boolean; localRunning: boolean; statusHint: string; disabledReason: string | null }`
  - `createAttachedDraftFromTemplate(tpl)`, `createCustomAttachedDraft()`, `createExistingSessionAttachedDraft(session)`, `buildAttachedWorkflowRunInput(params)`, `validateAttachedWorkflowDraft(draft)`, `formatAttachedWorkflowPreviewSteps(draft, prompt)`, `getEditableStepStartIndex(run)`, `collectWorkflowTargetSessions(sessions, runs, ctx)`, `canEditWorkflowRunSteps(run)`.

- [ ] **Step 1: Viết test FAIL**

Thêm vào `web/tests/workflows.test.ts`:
```ts
it("createAttachedDraftFromTemplate picks combine mode and strips run-specific fields")
it("buildAttachedWorkflowRunInput prepends prompt as step 1 and truncates run name to 80")
it("buildAttachedWorkflowRunInput keeps steps for template_vars and supports empty prompt")
it("buildAttachedWorkflowRunInput rejects empty agent prompt and existing step without target")
it("buildAttachedWorkflowRunInput forces first step to new for new-session drafts")
it("formatAttachedWorkflowPreviewSteps prepends Your request only for append")
it("collectWorkflowTargetSessions marks disabled reasons and sorts idle first")
it("canEditWorkflowRunSteps allows running, paused, waiting_checkpoint and failed only")
it("getEditableStepStartIndex covers waiting turn, pending, running and finished")
```

- [ ] **Step 2: Chạy test xác nhận FAIL**

Run: `node --test web/tests/workflows.test.ts`
Expected: FAIL (import không tồn tại).

- [ ] **Step 3: Triển khai helper**

- Port ngữ nghĩa §4.2 của spec: append prepend (title = dòng đầu 60 ký tự), template_vars dùng prompt làm `inputTitle`/`inputDescription`, `name = "<templateName> · <shortTitle>"` cắt 80, `templateId` chỉ khi source template, `firstStepSessionMode` ép bước đầu (giữ `existing`, giữ `new_sub` khi mode `new`).
- `collectWorkflowTargetSessions`: lọc `session.agentType === "antigravity" && !session.isMultiAgent && workspacePath.trim()`, cờ `inWorkflow` qua `getActiveWorkflowForSession`, `localRunning` = `status === "running"` và `externalRunning` = `status === "running"` khi không có workflow đang chạy trên phiên đó; `disabledReason` ưu tiên `inWorkflow` → `externalRunning`. Mobile **không có dữ liệu queue** nên không có cờ `hasQueue`; server vẫn có thể trả `409 session_has_queue` và UI hiển thị lỗi đó khi gửi.
- `canEditWorkflowRunSteps`: `run.status` thuộc `running | paused | waiting_checkpoint | failed`.
- `getEditableStepStartIndex`: công thức 4C-1 (waitingCurrentTurn/currentStepIndex < 0 → 0; currentStepIndex >= len → len; pending/failed/waiting+có target → currentStepIndex; còn lại `currentStepIndex + 1`).

- [ ] **Step 4: Chạy test PASS**

Run: `node --test web/tests/workflows.test.ts`
Expected: PASS toàn bộ.

- [ ] **Step 5: Commit**

```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add web/src/lib/workflows.ts web/tests/workflows.test.ts
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(web): add workflow attach helpers and run edit predicate"
```

---

### Task 8: Web — `WorkflowAttachBar` trong Composer `SessionDetail`

**Files:**
- Create: `web/src/components/WorkflowAttachBar.tsx`
- Modify: `web/src/components/SessionDetail.tsx` (props ~101, `handleSend` ~1044, composer toolbar ~1783)
- Modify: `web/src/App.tsx` (truyền `workflowTemplates` cho `SessionDetail` ~1240)
- Modify: `web/src/components/WorkflowTemplateSheet.tsx` (prop `initialSteps` cho sheet lưu template)
- Modify: `web/src/styles.css`

**Interfaces:**
- Consumes: Task 7 helpers, `startWorkflowRun`, `WorkflowTemplateSheet`, `WorkflowStepEditor`.
- Produces:
  - `WorkflowAttachBarProps { draft: WorkflowAttachDraft | null; templates: WorkflowTemplate[]; sessions: Session[]; runs: WorkflowRun[]; currentSession: Session; disabled: boolean; onChange(next: WorkflowAttachDraft | null): void }`
  - `SessionDetailProps.workflowTemplates: WorkflowTemplate[]`
  - `canSubmitComposer({ prompt, attachDraft, sending }: { prompt: string; attachDraft: WorkflowAttachDraft | null; sending: boolean }): boolean` trong `lib/workflows.ts` (nút Send dùng helper này).

- [ ] **Step 1: Viết test FAIL (component-level, thuần)**

Thêm `web/tests/workflows.test.ts`:
```ts
it("SessionDetail composer allows empty prompt when a chain draft is attached") // kiểm tra qua helper canSubmitComposerPrompt nếu tách được, ngược lại assert buildAttachedWorkflowRunInput với prompt rỗng
it("startWorkflowRun input from SessionDetail attach draft carries attachSessionId")
```
Nếu component không render được trong `node --test` (không có DOM env), tách điều kiện nút Send thành helper thuần `canSubmitComposer({ prompt, attachDraft, sending })` trong `lib/workflows.ts` và test helper đó.

- [ ] **Step 2: Chạy test xác nhận FAIL**

Run: `node --test web/tests/workflows.test.ts`
Expected: FAIL (`canSubmitComposer` chưa có).

- [ ] **Step 3: Triển khai UI**

- `WorkflowAttachBar`: trigger `＋ Chain steps` (disable khi `disabled`), popover với `Custom follow-up steps`, `Hand off to existing session` (option đầu tiên không disabled từ `collectWorkflowTargetSessions`), danh sách template; chip với `Sửa bước`, 2 pill mode, `Lưu thành template`, `×`.
- Editor bước: bottom-sheet `<div className="sheet sheet--tall">` chứa `WorkflowStepEditor` (truyền `allowExistingSession` + `targetSessions`), footer Huỷ/Lưu.
- `SessionDetail`:
  - thêm state `attachDraft`, effect xoá khi `activeWorkflow` xuất hiện;
  - chip/trigger đặt trong `.composer-toolbar` + ngay trên `.composer-row`;
  - `handleSend`: nhánh attach gọi `startWorkflowRun(buildAttachedWorkflowRunInput({ draft, prompt, workspacePath, projectName, nodeId, attachSessionId: session.id }))`, thành công clear draft/prompt + `await onMetadataUpdated()`, lỗi `formatApiError` và giữ nguyên;
  - Send button dùng `canSubmitComposer({ prompt: draft, attachDraft, sending })` (`true` khi `!sending && (prompt.trim() !== "" || attachDraft !== null)`).
- `App.tsx`: truyền `workflowTemplates={workflowTemplates}`.
- `styles.css`: `.wf-attach-*`, `.wf-attach-chip*`, `.wf-mode-pill*` (BEM, theo biến màu hiện có).

- [ ] **Step 4: Typecheck + build + test**

Run:
```bash
npm --prefix web run typecheck
node --test web/tests/workflows.test.ts
```
Expected: PASS, 0 type error.

- [ ] **Step 5: Commit**

```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add web/src web/tests
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(web): add chain-steps attach bar to session composer"
```

---

### Task 9: Web — Sửa Tail Steps & Đổi Project trong `WorkflowsView`

**Files:**
- Modify: `web/src/components/WorkflowTemplateSheet.tsx` (`WorkflowStepEditorProps` ~38, render ~120-338)
- Modify: `web/src/components/WorkflowsView.tsx` (`renderRunDetail` ~166)
- Modify: `web/src/lib/workflows.ts` (nếu cần helper `normalizeWorkspaceForCompare`)
- Modify: `web/src/styles.css`
- Test: `web/tests/workflows.test.ts`

**Interfaces:**
- Consumes: Task 7 `canEditWorkflowRunSteps`, `getEditableStepStartIndex`, `collectWorkflowTargetSessions`; `api.ts` `updateWorkflowRunSteps`/`updateWorkflowRunProject`; `collectWorkflowProjectOptions`.
- Produces:
  - `WorkflowStepEditorProps` thêm `lockedSteps?: WorkflowStepSpec[]`, `allowExistingSession?: boolean`, `targetSessions?: WorkflowTargetSession[]`.
  - `saveWorkflowRunEdit({ updateSteps, updateProject, workspaceChanged })` helper thuần trả thứ tự lời gọi (test được).

- [ ] **Step 1: Viết test FAIL**

```ts
it("saveWorkflowRunEdit saves steps before project and skips project when workspace unchanged")
it("saveWorkflowRunEdit stops before project when steps update fails")
```

- [ ] **Step 2: Chạy test xác nhận FAIL**

Run: `node --test web/tests/workflows.test.ts`
Expected: FAIL.

- [ ] **Step 3: Triển khai**

- `WorkflowStepEditor`: render `Locked steps (n)` trước danh sách; đánh số tiếp nối; thêm mode `existing` + select `targetSessions` (disable option có `disabledReason`, hiển thị `statusHint`); chỉ hiện khi `allowExistingSession`.
- `WorkflowsView` run detail: nút `Sửa bước` khi `canEditWorkflowRunSteps(run)`; state editor local; khối `Execution project` (chip `collectWorkflowProjectOptions` + input đường dẫn); gọi `saveWorkflowRunEdit` với closure gọi API thật; refresh qua `onMetadataUpdated()`; prune theo `getEditableStepStartIndex` mỗi khi `runs` đổi, đóng editor khi hết bước.
- `styles.css`: `.wf-locked-steps*`, `.wf-run-editor-*`.

- [ ] **Step 4: Typecheck + build + test**

Run:
```bash
npm --prefix web run typecheck
node --test web/tests/workflows.test.ts
npm --prefix web run build
```
Expected: PASS, `web/dist/` cập nhật.

- [ ] **Step 5: Commit**

```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add web/src web/tests web/dist
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(web): edit workflow run tail steps and execution project"
```

---

### Task 10: Rebuild, Kiểm tra thủ công & 7 Cổng xác minh

**Files:**
- Modify: `web/dist/` (kết quả build)
- Không sửa mã nguồn trừ khi cổng kiểm tra phát hiện lỗi.

- [ ] **Step 1: Rebuild web + xác nhận dist mới**

Run: `npm --prefix web run build`
Expected: build thành công, `web/dist/assets/*` có hash mới (`git status` thấy thay đổi).

- [ ] **Step 2: Chạy toàn bộ cổng kiểm tra**

Run:
```bash
npm --prefix web run typecheck
npm --prefix web run build
node --test web/tests/*.test.ts
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
```
Expected: tất cả PASS, 0 error, 0 warning. (`cargo test --workspace` đặt `NotificationTimeoutSeconds: 120`; chạy lại với `BypassSandbox: true` nếu sandbox chặn socket localhost.)

- [ ] **Step 3: Xác nhận không có dependency mới**

Run: `git diff --stat -- Cargo.toml Cargo.lock crates/*/Cargo.toml web/package.json web/package-lock.json`
Expected: **rỗng**.

- [ ] **Step 4: Kiểm tra thủ công (ghi kết quả vào commit message)**

Desktop: gắn template → gửi khi phiên rảnh; gắn khi phiên đang chạy (run `waitingCurrentTurn` rồi tự chạy); gắn trong draft phiên mới; gửi với prompt rỗng qua handoff; sửa tail step khi run đang chạy (bước trước bị khoá); đổi project run; gõ tên template trong `Cmd+K` để mở Launcher.
Mobile: các luồng tương đương trong `SessionDetail` (attach + gửi) và `WorkflowsView` (sửa tail + đổi project).

- [ ] **Step 5: Commit cuối**

```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add web/dist
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "chore(web): rebuild dist for stage 4c-2"
```
