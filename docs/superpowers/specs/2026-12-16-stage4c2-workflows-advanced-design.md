# Thiết kế Chặng 4C-2 — Workflows Nâng Cao (Chain Steps trong Composer, Sửa Tail Steps, Đổi Project Run & Spotlight)

- **Ngày:** 2026-12-16
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu (chỉ đọc):**
  - `../agent-manager/web/src/lib/workflows.ts` (`AttachedWorkflowDraft`, `createAttachedDraftFromTemplate`, `createAttachedDraftFromSteps`, `buildAttachedWorkflowRunInput`, `getEditableStepStartIndex`, `validateAttachedWorkflowDraft`, `sanitizeStepsForTemplate`)
  - `../agent-manager/web/src/components/workflows/WorkflowAttachControl.tsx`
  - `../agent-manager/web/src/components/chat/{ComposerPlusMenu.tsx,SessionChatPane.tsx}`
  - `../agent-manager/web/src/screens/{WorkflowsScreen.tsx,NewSessionScreen.tsx}`
  - `../agent-manager/web/src/components/workflows/WorkflowStepListEditor.tsx` (prop `lockedSteps`, mode `existing`)
- **Phạm vi:** Nhịp **4C-2** — nửa sau của **Cách 1** đã cam kết trong [spec 4C-1](./2026-12-16-stage4c1-workflows-core-and-ui-design.md) (§2 Non-Goals, §7 mục 4). Chỉ làm UI + state thuần; **không** thay đổi `crates/core`, `crates/server`, schema SQLite hay wire format.
- **Tài liệu liên quan:** [AGENTS.md](../../../AGENTS.md), [lộ trình 6 chặng](./2026-12-04-workspace-init-and-roadmap-design.md), [kế hoạch 4C-1](../plans/2026-12-16-stage4c1-workflows-core-and-ui.md).

---

## 1. Mục tiêu & Lý do (Intent & Why)

4C-1 đã dựng xong máy chạy workflow và màn Workflows, nhưng người dùng vẫn phải rời màn chat để: mở Workflows → chọn Template → chọn Project → gắn phiên → chạy. Chuỗi thao tác đó phá vỡ đúng khoảnh khắc cần dùng nhất: **ngay sau khi vừa gõ xong một yêu cầu và muốn agent tự làm tiếp các bước sau**.

**4C-2** đưa workflow về đúng chỗ người dùng đang đứng:

1. **`+ Chain steps`** ngay trong Composer (Desktop GPUI và Mobile PWA): gắn một chuỗi bước (từ Template đã lưu hoặc tự soạn) vào **phiên đang chat**, rồi bấm Gửi là chạy — prompt vừa gõ trở thành bước 1 (hoặc chỉ điền biến `{{title}}`/`{{description}}`), engine tự chờ lượt hiện tại kết thúc rồi chạy tiếp.
2. **Sửa phần đuôi của run đang chạy** ngay trên màn chi tiết run: các bước đã/đang chạy bị khoá, chỉ sửa được các bước phía sau — đúng thứ người dùng cần khi nhận ra bước kế tiếp sai.
3. **Đổi Project (workspace) của run đang chạy** trong cùng editor đó, thay vì phải huỷ và tạo run mới.
4. **Workflows xuất hiện trong Spotlight (`Cmd+K`)**: gõ tên template để mở nhanh Launcher, gõ tên run để nhảy thẳng vào chi tiết run.

Toàn bộ logic đã có sẵn từ 4C-1 (`StartRunInput.attach_session_id` + `waiting_current_turn`, `update_run_steps`, `update_run_project`, `find_editable_step_start_index`, REST `PATCH .../steps` & `PATCH /runs/{id}`), nên chặng này là **UI mirror hành vi Go** cộng với state thuần dễ unit test.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals (Phạm vi 4C-2)
- **0 dependency ngoài mới:** không thêm/nâng cấp bất kỳ crate hay npm package nào; giữ nguyên `Cargo.toml`, `Cargo.lock`, `web/package.json`, `web/package-lock.json`.
- **Không sửa `crates/core` và `crates/server`:** dùng đúng API đã có từ 4C-1. Nếu phát hiện thiếu, dừng lại báo cáo thay vì tự mở rộng.
- **Draft gắn chuỗi (attach draft) trong Composer** trên cả hai nền tảng:
  - Mở từ nút **`+ Chain steps`** ở thanh công cụ Composer; **không** thêm lối vào `@`-mention (repo chưa có hệ thống mention nào).
  - Popover gồm: **Custom follow-up steps**, **Hand off to existing session** (khi có phiên phù hợp), danh sách **Template đã lưu**.
  - Chip draft dưới Composer: tên chuỗi + số bước, `Sửa bước`, hai chế độ **`append`** / **`template_vars`**, `Lưu thành template`, nút xoá.
  - Gửi = dựng `StartRunInput` và khởi chạy run gắn vào phiên hiện tại; xử lý đúng trường hợp phiên đang bận (`waiting_current_turn`) và trường hợp lỗi (`409 session_has_queue`, `409 session_in_workflow`, máy chủ offline).
- **Sửa tail steps của run đang chạy** trên màn chi tiết run (Desktop + Mobile):
  - Các bước `< editable_start_index` hiển thị read-only có nhãn khoá.
  - Phần đuôi dùng lại editor bước hiện có, thêm chế độ `existing` (chọn phiên đích).
  - Lưu: gọi `update_run_steps` trước, rồi `update_run_project` nếu workspace đổi (tuần tự, cùng một tác vụ nền — lý do đảo thứ tự ở §5.3).
- **Đổi Project của run** trong cùng editor (chip chọn project + cho phép nhập đường dẫn tay).
- **Spotlight:** thêm nhóm kết quả **Workflows** (Template + Run đang hoạt động), có badge và hành vi chọn rõ ràng.
- **TDD:** mọi logic mới ở `crates/app/src/workflow_state.rs` và helper mới ở `web/src/lib/workflows.ts` phải có unit test viết trước.

### Non-Goals *(để nhịp sau, không làm ở 4C-2)*
1. **`@workflow` mention** trong prompt: repo chưa có hệ thống mention (`@agent`, `@file`, `@skill`) nên thêm một mục workflow vào đó là một dự án riêng.
2. **Starter presets** (`WORKFLOW_STARTER_PRESETS` bên Go): nội dung preset phải nhân đôi cho cả hai UI và dễ lệch nhau; Template đã lưu đã đủ dùng. Khi chưa có template, popover hiện gợi ý tạo template/custom steps.
3. **Gắn workflow trong `NewSessionSheet` của Mobile** (`web/src/components/NewSessionSheet.tsx`): sheet này tạo phiên xong mới mở chat; giữ nguyên hành vi hiện tại. Desktop vẫn có vì Composer dùng chung với `new_session_draft` (xem §5.2).
4. **Editor bước trong panel workflow của màn chat** (Go có `Edit steps` ngay trong `SessionChatPane`): tránh nhân ba bản editor; thanh Workflow hiện có đã có nút `Mở Workflow` dẫn tới run detail — nơi đặt editor.
5. **Background job / Automation chạy workflow theo lịch**, **Kanban**, **multi-agent `@a @b` chaining**, **Web Push mới**, **thay đổi schema/wire format**.
6. **Kéo-thả sắp xếp bước**, **undo/redo** trong editor.

### Anti-Goals
- Không được biến Composer thành nơi khởi chạy workflow **song song** với chat thường: một prompt gửi đi chỉ tạo **một** trong hai (chat message hoặc workflow run), không bao giờ cả hai.
- Không được cho phép sửa bước đã chạy/đang chạy (phá vỡ tính bất biến của lịch sử run).
- Không được "đoán" project của run khi đổi workspace: nếu đường dẫn không khớp project nào trong snapshot thì dùng basename làm `project_name` và giữ `node_id` cũ (giống Go).
- Không được để lỗi mạng làm mất prompt người dùng vừa gõ (phải restore text vào composer).

---

## 3. Các hướng tiếp cận đã cân nhắc (Approaches)

| # | Hướng | Ưu | Nhược | Quyết định |
|---|-------|----|-------|------------|
| A | **Copy nguyên `WorkflowAttachControl` của Go** (component 834 dòng, popover + save-template modal + handoff + presets + search) | Bám sát UX đã được kiểm chứng | Kéo theo presets, mention, hàng loạt CSS mới; phần lớn là thứ repo chưa có nền | **Không** |
| B | **Mirror logic, rút gọn UI** — giữ nguyên ngữ nghĩa draft + `combineMode` + hành vi Gửi, bỏ presets/mention, dùng lại editor bước và popover sẵn có của từng nền tảng | Đúng hành vi Go, ít bề mặt mới, tái dùng nhiều nhất | Popover ít "hào nhoáng" hơn Go | **Chọn** |
| C | Chỉ làm nút "Chạy workflow gắn phiên" trỏ tới `WorkflowRunSheet` hiện có | Rẻ nhất | Không có draft/append prompt, không phải `+ Chain steps`, không đạt yêu cầu chặng | **Không** |

Hướng B được chốt: **hành vi giống Go, bề mặt UI tối thiểu trên nền tảng hiện có**.

---

## 4. Thiết kế state thuần (`crates/app/src/workflow_state.rs`)

Mọi logic mới phải nằm trong struct thuần, không chạm GPUI, để unit test chạy không cần GPU.

### 4.1. `WorkflowAttachDraft`
```rust
pub enum WorkflowAttachSource { Template, Custom }

pub enum WorkflowAttachCombineMode { Append, TemplateVars }

pub struct WorkflowAttachDraft {
    pub source: WorkflowAttachSource,
    pub template_id: Option<String>,
    pub template_name: Option<String>,
    pub combine_mode: WorkflowAttachCombineMode,
    pub steps: Vec<WorkflowStepDraft>,
    pub active_step_index: usize,
    pub error: Option<String>,
}
```
- `from_template(&WorkflowTemplate) -> Self`: clone steps qua `WorkflowStepDraft::from_spec`, **xoá `id`/`target_session_id`** để không vô tình ghi đè step của run khác; `combine_mode = TemplateVars` nếu bất kỳ prompt nào chứa `{{title}}` hoặc `{{description}}`, ngược lại `Append`.
- `from_custom() -> Self`: 1 bước `agent_prompt(Continue)` rỗng, `combine_mode = Append`.
- `from_existing_session(&Session) -> Self`: 1 bước `agent_prompt(Existing)` với `target_session_id = session.id`, `combine_mode = Append`; tiêu đề gợi ý `"Handoff: <tên phiên>"`.
- Thao tác danh sách: `add_step(kind)`, `remove_step(index)`, `move_step_up/down(index)`, `set_step_mode(index, mode)`, `set_target_session(index, sid)`, `insert_variable(index, token)` — dùng lại các helper `move_step_in_list` / `insert_variable_in_step_list` đã có cho Launcher.
- `uses_template_variables(&self) -> bool`: kiểm tra prompt các bước `AgentPrompt` (không phụ thuộc `templates`).
- `step_count_label()` và `title_label()` (template name hoặc `"Chuỗi tuỳ chỉnh"`) cho chip UI.
- `preview_steps(&self, prompt: &str) -> Vec<String>`: khi `Append` và prompt khác rỗng thì chèn `"Yêu cầu của bạn"` lên đầu — dùng cho tooltip/chip preview.

### 4.2. `WorkflowAttachDraft::build_start_run_input(...)`
Chữ ký (giữ toàn bộ ngữ cảnh ở tham số, không đọc state):
```rust
pub struct AttachRunTarget<'a> {
    pub workspace_path: &'a str,
    pub project_name: &'a str,
    pub node_id: &'a str,
    pub attach_session_id: &'a str,
    pub parent_session_id: &'a str,
    pub group_id: &'a str,
    pub session_title: &'a str,
    pub default_agent: Option<AgentType>,
    pub first_step_session_mode: Option<WorkflowSessionMode>, // Some(New) khi là draft phiên mới
}

pub fn build_start_run_input(
    &self,
    prompt: &str,
    target: &AttachRunTarget<'_>,
) -> Result<StartRunInput, String>;
```
Quy tắc (mirror Go):
1. `workspace_path` rỗng → lỗi `"Vui lòng chọn dự án (workspace) để chạy workflow."`.
2. Validate từng bước qua `validate_workflow_step_specs(&specs, false, false, true)` của core (dùng lại, không viết lại rule), cộng kiểm tra riêng: bước `existing` phải có `target_session_id`; chuỗi `name`/`input_title`/`input_description` không chứa `\0`; `name` ≤ `MAX_WORKFLOW_NAME_CHARS`.
3. `prompt` khác rỗng + `Append` → `steps = [step1, ...draft.steps]` với
   `step1 = agent_prompt(prompt, session_mode = first_step_session_mode.unwrap_or(Continue))`,
   `title = first_non_empty_line(prompt, 60)`,
   `input_title = first_non_empty_line(prompt, 80)`, `input_description = prompt`.
4. `prompt` khác rỗng + `TemplateVars` → `steps = draft.steps`, `input_title = first_non_empty_line(prompt, 80)`, `input_description = prompt`.
5. `prompt` rỗng → **hợp lệ** (mirror Go): `steps = draft.steps`, `input_title`/`input_description` rỗng. Đây là đường dùng thật của *Hand off to existing session* và của template có sẵn nội dung; `name` fallback về `template_name` hoặc tiêu đề bước 1. Không có bước nào (draft rỗng) mới là lỗi.
6. Nếu `first_step_session_mode = Some(mode)` và bước đầu là `agent_prompt` không phải `Existing` → ép `session_mode = mode` (trừ khi bước đó đã là `NewSub` và mode là `New`).
7. `name = "<template_name> · <short_title>"` (short title = dòng đầu prompt 60 ký tự, fallback tiêu đề bước 1), cắt còn 80 ký tự; nếu không có template name thì chỉ dùng short title.
8. `template_id` **chỉ** set khi `source == Template`; `attach_session_id`/`parent_session_id`/`group_id`/`session_title`/`node_id` lấy từ context; `task_id` rỗng (repo chưa có Task); `auto_approve = None`.
9. `steps` trả về đã qua `to_spec()` nên bước `existing` tự bỏ `agent_type`/`model` và bước checkpoint/update_task_status tự chuẩn hoá — không viết lại logic này.

### 4.3. `WorkflowRunStepsEditorDraft`
```rust
pub struct WorkflowRunStepsEditorDraft {
    pub run_id: String,
    pub locked_steps: Vec<WorkflowStepDraft>,   // snapshot read-only
    pub steps: Vec<WorkflowStepDraft>,          // tail editable
    pub active_step_index: usize,
    pub workspace_path: String,
    pub project_name: String,
    pub error: Option<String>,
    pub submitting: bool,
}
```
- `from_run(run: &WorkflowRun) -> Option<Self>`: trả `None` khi run không cho sửa (`!run.status.is_active()` và `status != Paused | Failed`), khác `None` thì tách theo `WorkflowEngine::find_editable_step_start_index(run)` (hàm đã `pub` từ 4C-1).
- `set_workspace(path, project_name)`, `is_workspace_dirty(&self, run)`, `add_step/remove_step/move_step/insert_variable`, `build_steps() -> Result<Vec<WorkflowStepSpec>, String>` (validate bằng `validate_workflow_step_specs`).
- `prune_locked_prefix(&mut self, new_start_index: usize, run: &WorkflowRun)`: khi run tiến bước trong lúc editor đang mở, loại khỏi `steps` những bước vừa bị khoá (so theo `id`, bỏ qua bước không có id). Đây là logic Go đã làm trong `useEffect`, phải có test.

`WorkflowUiState` thêm 2 field: `pub attach: Option<WorkflowAttachDraft>` và `pub run_editor: Option<WorkflowRunStepsEditorDraft>`, cùng helper:
- `pub fn attach_active_workflow(&self, run: &WorkflowRun)` guard (dùng để disable nút và tự xoá draft khi run xuất hiện).
- `pub fn open_run_editor(&mut self, run: &WorkflowRun) -> bool`
- `pub fn close_run_editor(&mut self)`
- Việc xoá `attach` khi đổi phiên nằm ở `WorkspaceState::select_session` (chỉ xoá khi `selected_session_id` thực sự đổi), tránh phải thêm map draft theo phiên.

### 4.4. Điều kiện bật/tắt (thuần, có test)
- `can_attach_workflow(state, session_id) -> bool`: `false` khi `active_workflow_for_session(session_id).is_some()`.
- `can_send_with_attach(eligibility) -> bool`: `true` với `Enabled` và `QueueWhileBusy`; `false` với `DisabledWorkflowLocked` / các trạng thái không editable khác.
- **Gửi với prompt rỗng là hợp lệ khi `attach.is_some()`** (mirror Go): cả hai UI phải nới cổng submit (xem §5.2, §6.2) để `Hand off` và template-only chạy được. Không có attach thì giữ nguyên hành vi chặn prompt rỗng hiện tại.
- Gửi thành công → `attach = None`, xoá text Composer. Gửi lỗi → giữ `attach`, restore prompt (kể cả prompt rỗng), set `error` hiển thị trong chip.

---

## 5. Thiết kế Desktop GPUI (`crates/app`)

### 5.1. Nút + popover + chip trong Composer
- `render_composer_bar` thêm nút **`＋ Chain steps`** (`id("composer-workflow-attach-btn")`) ở cụm trái, cạnh model/skill:
  - disable khi `!can_attach_workflow` (phiên có run active) hoặc khi `workflow.offline_unavailable`;
  - hiện dấu chấm/badge `Attached` khi `workflows.attach.is_some()`.
- Popover tái dùng khuôn `render_composer_picker_popover` (state `workflows.attach_popover_open: bool`, thêm vào `close_composer_pickers`):
  1. mục **`Custom follow-up steps`** → `attach = from_custom()`, mở editor (`ActiveModal::WorkflowAttachEditor`);
  2. mục **`Hand off to existing session`** → hiện khi `collect_workflow_attachable_sessions(...)` có ít nhất 1 phiên không ở trong workflow; bấm → `from_existing_session(phiên ưu tiên đầu)` + mở editor;
  3. danh sách **Template đã lưu** (cuộn được, mỗi dòng: tên + `n bước` + project mặc định); bấm → `from_template` + đóng popover;
  4. danh sách rỗng → hint `"Chưa có Template — dùng Custom follow-up steps hoặc tạo Template trong Workflows."` + nút mở màn Workflows.
- Chip dưới textarea (component `render_composer_workflow_chip`):
  `[icon] <tên chuỗi> · n bước` + `Sửa bước` + 2 pill `Nối sau prompt` / `Dùng prompt làm biến` + `Lưu thành template` + `×`.
  Tooltip/preview dòng bước dùng `preview_steps`.

### 5.2. Đường gửi (`submit_prompt`)
- **Nới cổng prompt rỗng khi có attach:** `handle_submit_from_button` + phím Enter dùng `ComposerState::resolve_submit_prompt(allow_empty_submit, clear_on_submit)` với `allow_empty_submit = workflows.attach.is_some()` (API đã có sẵn; hiện chỉ các modal set cờ này). `submit_prompt` chỉ được phép return sớm khi prompt rỗng **và** `attach.is_none()`. Nút Send bật khi `attach.is_some()` dù textarea trống.
- Trước nhánh xử lý hiện tại, nếu `workflows.attach.is_some()`:
  1. `can_send_with_attach(composer_eligibility())` sai → restore prompt + hiện lỗi, dừng.
  2. Dựng context:
     - phiên bình thường: `attach_session_id = sess.id`, `first_step_session_mode = None`, workspace/project/node lấy từ session;
     - `new_session_draft`: `attach_session_id = ""`, `first_step_session_mode = Some(New)`, workspace/project/group/session_title lấy từ draft.
  3. Gọi `build_start_run_input` (chạy trên main thread, thuần, không I/O) → lỗi thì hiện trong chip.
  4. Chạy `engine.start_run(input, now_ms)` trên background executor (giống `submit_workflow_run_launcher`), cập nhật `templates`/`runs` + `select_run(run_id)` + `open_workflows(Runs, Some(run_id))`.
  5. Thành công: `attach = None`, xoá text, đóng picker. Lỗi: giữ attach, restore prompt, `attach.error = format_workflow_error(err)`, nếu lỗi conflict thì refresh workflows.
- Tuyệt đối không gọi `send_session_prompt` trong nhánh này.

### 5.3. Editor tail steps trên Run Detail
- `render_workflow_run_detail` thêm nút **`Sửa bước`** (`id("wf-detail-edit-steps")`) khi `WorkflowRunStepsEditorDraft::from_run(run).is_some()` và `!offline_unavailable`.
- Khi `run_editor` khớp `run.id`, render section inline ngay dưới controls:
  - **`Execution project`**: chip các project từ `collect_workflow_project_options` + input đường dẫn tự do (`ComposerInput` để giữ IME);
  - **`Locked steps (n)`**: danh sách read-only, mỗi dòng `#index + tiêu đề + badge trạng thái`;
  - phần đuôi dùng `render_workflow_step_editor_section(WorkflowStepEditorTarget::RunEditor, ...)`: thêm biến thể enum này và route các hàm `handle_wf_step_*` (mode/model/prompt/insert variable/add/remove/move) sang `workflows.run_editor`;
  - chế độ phiên: `Continue | New | NewSub | Existing` (mode `Existing` chỉ hiện trong editor này và editor attach, **không** hiện ở Template editor);
  - với `Existing`: dropdown phiên đích lấy từ **`collect_workflow_attachable_sessions`** (đã có sẵn, trả cả `status_hint` + `disabled_reason`): hiển thị **tất cả** phiên Antigravity đơn có workspace, nhưng disable các phiên `Đang gắn workflow khác` / `Có hàng chờ` / `Đang chạy IDE ngoài`; phiên `Đang chạy (sẽ đợi xong)` vẫn chọn được (engine xếp hàng FIFO). Không dùng danh sách "waitable" (chỉ phiên running) — nếu vậy sẽ không thể trỏ bước tương lai vào một phiên đang rảnh;
  - footer: `Huỷ` / `Lưu thay đổi` (`id("wf-run-editor-save")`).
- Lưu (một tác vụ nền, **bước trước project sau** — khác thứ tự Go, có lý do):
  1. `engine.update_run_steps(run_id, steps, now_ms)`;
  2. chỉ khi bước 1 thành công **và** workspace đổi (so sánh sau khi trim + bỏ `/` cuối) mới gọi `engine.update_run_project(run_id, UpdateRunProjectInput { workspace_path, project_name, node_id }, now_ms)`;
  3. refresh `templates`+`runs`, đóng editor, `select_run(run_id)`.
  - **Lý do đảo thứ tự:** `update_run_project` có thể dispatch bước `Pending` hiện tại và làm `editable_start_index` nhảy lên. Nếu lưu project trước, tail step đã slice từ run cũ sẽ chứa lại đúng bước vừa chạy → core cấp id mới và **bước đó bị chạy lại lần hai**. Lưu steps trước thì `update_run_steps` luôn tính trên index hiện tại, không có khe hở.
  - Lỗi bước 1 → dừng, không đổi project, editor giữ nguyên. Lỗi bước 2 → báo lỗi, steps đã lưu, editor vẫn mở để người dùng thử lại project.
- Sau khi lưu steps, nếu run tiến bước (refresh kế tiếp) → `prune_locked_prefix` chạy như mục dưới.
- Khi người dùng đang mở editor mà run được refresh và `editable_start_index` tăng → gọi `prune_locked_prefix`; nếu editor không còn bước nào thì đóng.

### 5.4. Spotlight (`Cmd+K`)
- `SpotlightItemKind` thêm:
  ```rust
  WorkflowTemplate { template_id: String },
  WorkflowRun { run_id: String, status: WorkflowRunStatus, template_name: String },
  ```
  cập nhật `identity_key()` (`workflow-template:<id>`, `workflow-run:<id>`).
- `build_empty_spotlight_rows`: thêm section **"Workflows"** chỉ chứa các run đang hoạt động (tối đa 5, sắp theo `updated_at_ms` desc) + action `Mở Workflows`; template chỉ xuất hiện khi gõ (tránh làm loãng màn mở đầu).
- `build_search_spotlight_rows`: match `run.name`, `run.template_name`, `run.project_name`, nhãn trạng thái; template match `name` + `description` + `default_project_name`; dùng `score_spotlight_match` hiện có, subtitle dạng `"Run · <trạng thái> · <project>"` / `"Template · n bước"`.
- `spotlight_kind_badge`: `("Workflow", 0x0ea5e9)` cho cả hai kind.
- `execute_spotlight_item`:
  - `WorkflowTemplate` → đóng Spotlight, mở `ActiveModal::WorkflowRunLauncher { template_id: Some(id), attach_session_id: None }`;
  - `WorkflowRun` → đóng Spotlight, `state.open_workflows(WorkflowTab::Runs, Some(run_id))`, focus lại view.

---

## 6. Thiết kế Mobile PWA (`web/`)

### 6.1. Helper thuần (`web/src/lib/workflows.ts`) + test
- `WorkflowAttachDraft` interface (`source`, `templateId?`, `templateName?`, `combineMode`, `steps`) — cùng ngữ nghĩa §4.1.
- `createAttachedDraftFromTemplate(tpl)`, `createAttachedDraftFromSteps(steps, label?)`, `createCustomAttachedDraft()`, `createExistingSessionAttachedDraft(session)`.
- `buildAttachedWorkflowRunInput(params)` mirror §4.2 (thay `validate_workflow_step_specs` bằng `validateWorkflowSteps(steps, false)` sẵn có + kiểm tra `existing` target).
- `validateAttachedWorkflowDraft(draft)`, `formatAttachedWorkflowPreviewSteps(draft, prompt)`.
- `getEditableStepStartIndex(run)` — **không** copy logic Rust; mirror đúng công thức 4C-1 (đã có trong core, cần cho UI).
- `collectWorkflowTargetSessions(sessions, runs, ctx)` — mirror `collect_workflow_attachable_sessions` của Desktop: **tất cả** phiên Antigravity đơn có workspace, kèm `statusHint`/`disabledReason` (đang gắn workflow / đang chạy IDE ngoài); sort theo cùng workspace → không vướng workflow → `updatedAt` desc. Dùng cho dropdown `existing` của editor **và** cho action *Hand off* (chọn option đầu tiên không bị disable). Mobile không có dữ liệu hàng chờ trong `Session`, nên không có cờ `hasQueue`; trường hợp `409 session_has_queue` do server trả sẽ hiện qua `formatApiError` khi gửi.
- **Không** dùng/lọc theo "waitable" (chỉ phiên `running`/`waiting_permission`) — danh sách đó là của tính năng "chờ phiên đang chạy" bên Go, không phải target của bước `existing`.
- `canEditWorkflowRunSteps(run)` — predicate **riêng** (running / paused / waiting_checkpoint / failed), **không** sửa `getWorkflowRunDetailActions` (hàm đó đang điều khiển cụm nút Resume/Retry và có test khẳng định trả `null` cho run đang chạy).
- Unit test mới trong `web/tests/workflows.test.ts`: draft từ template (append vs template_vars), prepend step 1, đổi `firstStepSessionMode`, tên run bị cắt 80, prompt rỗng vẫn build được, validate các case lỗi, `getEditableStepStartIndex` cho 4 trạng thái, `collectWorkflowTargetSessions` (disable đúng lý do, sort), `canEditWorkflowRunSteps`.

### 6.2. `WorkflowAttachBar` trong Composer (`SessionDetail.tsx`)
- Component mới `web/src/components/WorkflowAttachBar.tsx` (trigger + popover + chip) nhận: `draft`, `templates`, `sessions`, `runs`, `onChange`, `disabled`, `disabledHint`.
- `SessionDetail` nhận thêm prop `workflowTemplates` (App.tsx truyền `workflowTemplates`), giữ `const [attachDraft, setAttachDraft] = useState<WorkflowAttachDraft | null>(null)` — `SessionDetail` đã có `key={activeSession.id}` nên state tự reset khi đổi phiên.
- Vị trí: chip nằm ngay trên `.composer-row`; trigger `＋ Chain steps` là pill thứ ba trong `.composer-toolbar`. Disable + tooltip khi `activeWorkflow` tồn tại; tự xoá draft khi `activeWorkflow` xuất hiện (effect).
- Khi `workflowLocked`: vẫn ẩn toàn bộ toolbar như hiện tại (Composer đang bị khoá bởi workflow), không hiện trigger.
- Chip: `Sửa bước` mở editor bottom-sheet (`WorkflowAttachEditorSheet` — dùng lại `WorkflowStepEditor` với `allowExistingSession`), 2 pill mode, `Lưu thành template` mở `WorkflowTemplateSheet` với steps prefill (thêm prop `initialSteps`), `×`.
- `handleSend`: nếu có `attachDraft` và `!activeWorkflow` → validate, `startWorkflowRun(buildAttachedWorkflowRunInput({...}))`, thành công thì `setAttachDraft(null)`, `setDraft("")`, `await onMetadataUpdated()`; lỗi thì `formatApiError` + giữ draft/prompt. Không gọi `sendSessionPrompt` trong nhánh này.
- **Nới cổng prompt rỗng:** nút Send dùng `disabled={sending || (draft.trim().length === 0 && !attachDraft)}`, và `handleSend` chỉ bail `!prompt` khi `!attachDraft` (mirror Go: handoff/template-only gửi được với ô chat trống).

### 6.3. `WorkflowStepEditor` mở rộng
- Thêm props optional: `lockedSteps?: WorkflowStepSpec[]`, `allowExistingSession?: boolean`, `targetSessions?: WorkflowTargetSession[]` (kết quả `collectWorkflowTargetSessions`).
- Render khối `Locked steps (n)` phía trên danh sách bước; đánh số bước editable tiếp nối sau số bước khoá.
- Khi `allowExistingSession`, hiện mode `existing` + `<select>` phiên đích từ `targetSessions`: option có `disabledReason` bị disable kèm lý do; option `Đang chạy (sẽ đợi xong)` vẫn chọn được. Không có option nào chọn được → mode vẫn hiện nhưng select rỗng + hint.
- `WorkflowTemplateSheet` giữ nguyên 3 mode (không truyền `allowExistingSession`).

### 6.4. Sửa tail + đổi project trong `WorkflowsView.tsx`
- Run detail thêm nút **`Sửa bước`** khi `canEditWorkflowRunSteps(run)` đúng (running / paused / waiting_checkpoint / failed). **Không** đổi `getWorkflowRunDetailActions` để tránh hiện nhầm cụm Resume/Retry trên run đang chạy.
- State local: `editingRunId`, `editingSteps` (tail), `lockedSteps`, `editingWorkspace`, `editingProjectName`, `savingSteps`, `editError`.
- UI: khối `Execution project` (chip `collectWorkflowProjectOptions` + input đường dẫn), `Locked steps`, `WorkflowStepEditor` với `allowExistingSession` + `targetSessions`, footer `Huỷ` / `Lưu thay đổi`.
- Lưu **bước trước project sau** (cùng lý do §5.3): `updateWorkflowRunSteps(run.id, steps)` → nếu workspace đổi thì `updateWorkflowRunProject(run.id, {...})` → `onMetadataUpdated()` → đóng editor. Lỗi bước 1 thì dừng; lỗi bước 2 thì giữ editor mở + báo lỗi.
- Khi `runs` refresh làm `editableStartIdx` tăng: prune các bước đã bị khoá (theo `id`) khỏi `editingSteps`; nếu hết bước thì đóng editor.

### 6.5. CSS
- Bổ sung class mới trong `web/src/styles.css` theo BEM hiện có: `.wf-attach-*`, `.wf-attach-chip*`, `.wf-mode-pill*`, `.wf-locked-steps*`. Không đổi class cũ, không thêm thư viện UI.
- Sau khi xong: `npm --prefix web run build` để `web/dist/` được `rust-embed` nhúng lại.

---

## 7. Những quyết định mặc định tự chốt (Builder Reference)

1. **Không có `@workflow`**: lối vào duy nhất là nút `+ Chain steps` (đã chốt với người dùng). Lý do: repo không có mention system.
2. **Không có Starter presets** ở 4C-2: tránh nhân đôi nội dung preset giữa Rust và TS.
3. **Draft gắn chuỗi không đi theo phiên**: chuyển phiên là xoá draft (Desktop) / remount component (Mobile). Muốn "mang theo" thì phải thêm map draft theo session — ngoài phạm vi.
4. **`combineMode` mặc định**: template có `{{title}}`/`{{description}}` → `TemplateVars`; còn lại `Append`. Người dùng luôn đổi được bằng 2 pill.
5. **Tên run**: `"<template_name> · <dòng đầu prompt>"`, cắt 80 ký tự, bỏ dấu `·` khi một vế rỗng.
6. **Editor bước dùng chung, thêm biến thể `RunEditor` + cờ `allowExistingSession`**: Template editor **không** được phép `existing` (server từ chối), editor attach/run thì được.
7. **Lưu steps trước, lưu project sau** (khác Go — cố ý): tránh trường hợp `update_run_project` dispatch bước `Pending` làm `editable_start_index` nhảy lên, khiến tail step cũ được ghi lại và **bước đó chạy hai lần**. Nếu project lỗi thì steps đã lưu và editor vẫn mở để thử lại.
8. **Danh sách phiên đích của mode `existing` = `collect_workflow_attachable_sessions` / `collectWorkflowTargetSessions`** (tất cả phiên Antigravity đơn có workspace, kèm lý do disable), **không** phải danh sách "phiên đang chạy". Handoff chọn option đầu tiên không bị disable.
9. **Prompt rỗng được phép gửi khi có attach draft** (mirror Go): nới `allow_empty_submit` ở Desktop và điều kiện disable nút Send ở Mobile; không có attach thì giữ nguyên hành vi cũ.
10. **Predicate sửa bước là hàm riêng** (`WorkflowRunStepsEditorDraft::from_run` ở Rust, `canEditWorkflowRunSteps` ở TS), không mở rộng `getWorkflowRunDetailActions` để không đổi cụm nút Resume/Retry.
11. **Spotlight chỉ hiện run active ở empty state**, template chỉ khi gõ — giữ màn `Cmd+K` gọn như hiện tại.
12. **Không đọc/ghi `hub.db` mới**: mọi thao tác qua `WorkflowEngine` đã có; dữ liệu Go chỉ đọc.
13. **Chi tiết tự do cho builder**: màu/kích thước badge, thứ tự mục trong popover, nhãn tiếng Việt cụ thể, cách chia `render_*` con trong `workflow_view.rs`, class CSS phụ.

---

## 8. Ma trận kiểm thử & Cổng xác minh (Verification Strategy)

- **TDD bắt buộc** (RED → GREEN → REFACTOR) cho từng nhóm logic thuần:
  - **`crates/app/src/workflow_state.rs`:**
    - `from_template` chọn đúng `combine_mode`, xoá `id`/`target_session_id`;
    - `build_start_run_input`: append prepend step 1 (title/input_title/description/name cắt 80), template_vars không prepend, **prompt rỗng vẫn build được** (name fallback template/step 1), template_id chỉ khi source Template, `first_step_session_mode = New` ép đúng, lỗi khi thiếu prompt/existing target/NUL/tên quá dài;
    - `WorkflowRunStepsEditorDraft::from_run` cho running / waiting_checkpoint / paused / failed / completed (None);
    - `prune_locked_prefix` loại đúng bước theo id, giữ bước không id;
    - `can_attach_workflow` / `can_send_with_attach` cho các `ComposerEligibility` (gồm cả trường hợp prompt rỗng + attach).
  - **`crates/app/src/state.rs`:** Spotlight có run active trong empty state; search khớp tên template/run/project; `identity_key` ổn định; `execute` map đúng hành vi (test phần state thuần, không dựng window).
  - **`web/tests/workflows.test.ts`:** các helper §6.1 như trên, gồm `canEditWorkflowRunSteps`, `collectWorkflowTargetSessions` và build input với prompt rỗng.
- **Kiểm tra thủ công trên Desktop (ghi vào PR/commit message):** gắn template → gửi khi phiên rảnh; gắn khi phiên đang chạy (run phải `waitingCurrentTurn` rồi tự chạy); gắn ở draft phiên mới; sửa tail step khi run đang chạy (bước trước bị khoá); đổi project run; Spotlight gõ tên template để mở launcher.
- **Kiểm tra thủ công trên Mobile:** luồng tương đương trong `SessionDetail` và `WorkflowsView`.
- **Cổng chất lượng bắt buộc (0 error, 0 warning, 0 dependency mới):**
  - `npm --prefix web run typecheck`
  - `npm --prefix web run build` *(cập nhật `web/dist/`)*
  - `node --test web/tests/*.test.ts`
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check`
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings`
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace` *(đặt `NotificationTimeoutSeconds: 120`; chạy lại với `BypassSandbox: true` nếu sandbox chặn socket localhost)*
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk`
  - `git diff --stat -- Cargo.toml Cargo.lock crates/*/Cargo.toml web/package.json web/package-lock.json` phải **rỗng**.
