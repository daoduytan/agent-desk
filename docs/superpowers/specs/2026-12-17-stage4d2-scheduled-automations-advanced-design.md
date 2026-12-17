# Thiết kế Chặng 4D-2 — Scheduled Automations Nâng Cao (UI Đa Khung Giờ, Ngày Loại Trừ, Follow-up, Nút Tắt Template & Spotlight)

- **Ngày:** 2026-12-17
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu (chỉ đọc):**
  - `../agent-manager/web/src/components/workflows/AutomationJobModal.tsx`
  - `../agent-manager/web/src/lib/automations.ts` (`expandSkipDateRange`, `MAX_TIMES_OF_DAY`, `MAX_RUN_ATS`, `MAX_SKIP_DATES`)
  - `../agent-manager/web/src/screens/WorkflowsScreen.tsx` (nút `Schedule` trên thẻ template)
- **Phạm vi:** Nhịp **4D-2** — nửa sau của **Cách 1** đã cam kết trong [spec 4D-1](./2026-12-17-stage4d1-scheduled-automations-core-and-ui-design.md) (§2 Non-Goals). Chỉ làm UI + state thuần trên `crates/app` và `web/`; **không** sửa `crates/core`, `crates/server`, schema SQLite hay wire format, và **không** thêm dependency ngoài.
- **Tài liệu liên quan:** [AGENTS.md](../../../AGENTS.md), [lộ trình 6 chặng](./2026-12-04-workspace-init-and-roadmap-design.md), [spec 4D-1](./2026-12-17-stage4d1-scheduled-automations-core-and-ui-design.md), [spec 4C-2](./2026-12-16-stage4c2-workflows-advanced-design.md).

---

## 1. Mục tiêu & Lý do (Intent & Why)

Ở **Chặng 4D-1**, toàn bộ lõi `AutomationEngine`, REST/WS/Push API và tab **Schedules** cốt lõi đã hoạt động, đồng thời form chỉnh sửa tạm bảo toàn các trường nâng cao (`preserved_*`) để không làm mất dữ liệu từ `hub.db`. Tuy nhiên người dùng chưa thể tự tạo hoặc chỉnh sửa trực tiếp các cấu hình nâng cao này từ giao diện, cũng chưa thể bấm lập lịch nhanh từ thẻ Workflow Template hay tìm lịch qua Spotlight `Cmd+K`.

**Chặng 4D-2** mở khoá trọn bộ 5 tính năng UI còn lại trên cả **Desktop GPUI (`crates/app`)** và **Mobile PWA (`web/`)**:
1. **Nhiều khung giờ trong ngày (`timesOfDay`, tối đa 24)** cho `daily`/`weekly`/`monthly`, và **nhiều mốc chạy (`runAts`, tối đa 20)** cho `once`.
2. **Ngày loại trừ:** `skipWeekdays` (CN..T7, áp dụng cho `daily`/`monthly`/`interval`) và `skipDates` (thêm ngày lẻ hoặc khoảng ngày `từ..đến` tối đa 90 ngày/lần, tổng tối đa 365 ngày, áp dụng cho mọi loại trừ `once`).
3. **Trình soạn chuỗi Follow-up:** chọn & sắp xếp tối đa `5` **Follow-up Workflow Templates** (`followUpTemplateIds`) và soạn tối đa `10` **Follow-up Custom Steps** (`followUpSteps`, hỗ trợ `agent_prompt` với chế độ `continue`/`new`/`new_sub`/`existing` và `checkpoint`), dùng được cho cả action `Session` và `Workflow`, kèm dòng xem trước chuỗi chạy.
4. **Nút tắt "Lập lịch"** trên mỗi thẻ Workflow Template (cả Desktop & Mobile) mở thẳng form tạo lịch điền sẵn template, tên, dự án mặc định và cờ `autoApprove`.
5. **Tích hợp Spotlight (`Cmd+K`)** trên Desktop GPUI để tìm kiếm các **Automation Jobs** (cả đang bật lẫn đang tắt / nhập từ `hub.db`).

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **0 dependency ngoài mới** và **0 thay đổi ở `crates/core` / `crates/server`**.
- **Tối đa hoá tái sử dụng:**
  - Desktop GPUI: thêm variant `WorkflowStepEditorTarget::AutomationFollowUp` trong `workflow_view.rs` để dùng lại toàn bộ trình soạn bước (thêm/xoá/đổi thứ tự, tiêu đề, prompt, chế độ phiên `existing`, model, nút chèn biến, IME tiếng Việt) và chỉ thêm đúng **2** `ComposerView` mới (`aut_skip_date_from_input`, `aut_skip_date_to_input`) trong `view.rs`.
  - Mobile PWA: tái dùng `WorkflowStepEditor` trong `WorkflowTemplateSheet.tsx` bằng cách thêm 2 prop tuỳ chọn `minSteps?: number` và `maxSteps?: number`.
- **Chỉnh sửa & xoá thật sự các trường nâng cao:** bỏ cơ chế `preserved_*` ở editor 4D-1; khi người dùng xoá hết `skipDates`, `skipWeekdays`, `followUpTemplateIds` hoặc `followUpSteps`, payload lưu gửi mảng rỗng để ghi đè sạch thay vì tự nhồi lại giá trị cũ.
- **Dọn trùng nhãn tóm tắt lịch:** bỏ hậu tố `(+N khung giờ)` thừa khi danh sách giờ đã liệt kê đủ (ví dụ `Hàng ngày · 08:00, 18:00` thay vì `Hàng ngày · 08:00, 18:00 (+1 khung giờ)`), giữ `+N` gọn khi vượt quá 4 khung giờ (`08:00, 09:00, 10:00 +2`).
- **TDD** cho toàn bộ state thuần ở `crates/app/src/automation_state.rs`, Spotlight ở `crates/app/src/state.rs`, và helper ở `web/src/lib/automations.ts` (`web/tests/automations.test.ts`).

### Non-Goals
- Hỗ trợ coding agent ngoài `Antigravity` (đã thuộc Chặng 2F; lõi vẫn từ chối `unsupported_agent`).
- Kéo-thả (drag-and-drop) sắp xếp follow-up template/step (dùng nút `↑` / `↓`).
- Nút lịch sử/chạy ngay trực tiếp trong Spotlight row (giữ hành vi gọn: mở tab `Schedules` và focus/mở rộng thẻ).
- Tách `Error Logs` (Chặng 5) hay chỉnh sửa giao diện `agent-manager`.

### Anti-Goals
- Không làm mất giá trị đang gõ dở trên Desktop khi người dùng quên bấm `+ Thêm giờ` / `+ Thêm mốc` trước lúc bấm `Lưu` (nếu ô nhập phụ đang có chuỗi không rỗng, tự parse và gộp vào danh sách; nếu sai định dạng thì báo lỗi rõ ràng).
- Không dùng `window.confirm()` / `window.prompt()` ở Web; không `.unwrap()` / `.expect()` trong code sản phẩm Rust.
- Không phá vỡ nhập liệu IME tiếng Việt trên GPUI (`ComposerView` + guard Enter khi composing).

---

## 3. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng | Mô tả | Đánh đổi | Quyết định |
| :--- | :--- | :--- | :--- |
| **Cách A (Đã chọn):** Tái dùng hạ tầng step editor sẵn có + chip list cho multi-slot trên GPUI | Desktop thêm `WorkflowStepEditorTarget::AutomationFollowUp` và 2 `ComposerView` cho skip-date; `timesOfDay`/`runAts` dùng 1 ô nhập + nút `+ Thêm` + danh sách chip xoá được. Mobile tái dùng `WorkflowStepEditor` (`minSteps`/`maxSteps`) và mảng `<input type="time">` / `<input type="datetime-local">` giống `agent-manager`. | Ít code trùng lặp nhất, không tạo `Vec<Entity<ComposerView>>` động phức tạp trên GPUI, giữ hành vi đầy đủ 100% ở cả 2 nền tảng. | **Chọn** |
| **Cách B:** Viết editor follow-up riêng cho Automation và mảng `ComposerView` động cho từng mốc giờ | Nhân đôi trình soạn bước trong `automation_view.rs` và quản lý đăng ký focus/observe động cho từng dòng giờ. | Nhiều boilerplate GPUI, dễ lệch hành vi với `WorkflowTemplateSheet`/`WorkflowRunSheet` và dễ rò subscription focus. | **Không** |

---

## 4. Thiết kế chi tiết (Các lựa chọn mặc định đã chốt)

### 4.1. Desktop GPUI (`crates/app`)

#### A. Pure state (`crates/app/src/automation_state.rs`)
- Mở rộng `AutomationEditorField` thêm `SkipDateFrom`, `SkipDateTo`.
- Trong `AutomationJobEditorState`:
  - Thay các trường `preserved_*` bằng trạng thái chỉnh sửa trực tiếp:
    - `times_of_day: Vec<String>` (đã chuẩn hoá `HH:MM`, sort + dedup, tối đa `MAX_AUTOMATION_TIMES_OF_DAY = 24`).
    - `once_run_ats: Vec<String>` (định dạng `"YYYY-MM-DD HH:MM"`, sort + dedup theo UTC ms, tối đa `MAX_AUTOMATION_RUN_ATS = 20`).
    - `skip_weekdays: Vec<u8>` (`0..=6`, sort + dedup).
    - `skip_dates: Vec<String>` (`"YYYY-MM-DD"`, sort + dedup, tối đa `MAX_AUTOMATION_SKIP_DATES = 365`).
    - `skip_date_from_input: String`, `skip_date_to_input: String`, `skip_date_error: Option<String>`.
    - `follow_up_template_ids: Vec<String>` (tối đa `MAX_AUTOMATION_FOLLOW_UP_TEMPLATES = 5`).
    - `follow_up_template_names: Vec<String>` (song song theo index, làm fallback nếu template bị xoá).
    - `follow_up_steps: Vec<WorkflowStepDraft>` (tối đa `MAX_AUTOMATION_FOLLOW_UP_STEPS = 10`).
    - `active_follow_up_step_index: usize`.
  - Bỏ `original_schedule_kind` và `preserved_advanced_summary()`.
  - Khởi tạo:
    - `new_create`: giữ `time_of_day_input = "09:00"`, `times_of_day = []`, `once_datetime_input = now + 1h`, `once_run_ats = []` (tương thích trải nghiệm 1 mốc nhanh ở 4D-1).
    - `new_from_template(template, projects, templates, now_ms, calendar)`: điền sẵn `name = template.name`, `schedule_kind = Daily`, `action_kind = Workflow`, `template_id = template.id`, `template_name = template.name`, `auto_approve = template.auto_approve`, chọn project khớp `template.default_project_name` (không phân biệt hoa/thường) hoặc project đầu tiên nếu có.
    - `from_existing`: nạp đầy đủ `times_of_day`, `once_run_ats`, `skip_weekdays`, `skip_dates`, `follow_up_template_ids`/`names`, và `follow_up_steps` (qua `WorkflowStepDraft::from_spec`); để trống `time_of_day_input` và `once_datetime_input`.
  - Thao tác thuần:
    - `add_time_of_day()`, `remove_time_of_day(idx)`
    - `add_once_run_at(calendar)`, `remove_once_run_at(idx)`
    - `toggle_skip_weekday(day)`
    - `add_skip_dates_from_inputs()`, `remove_skip_date(date)`, `clear_skip_dates()` (dùng helper `expand_skip_date_range(from, to)` giới hạn tối đa `MAX_SKIP_DATE_RANGE_DAYS = 90` ngày/lần)
    - `add_follow_up_template(id, name)`, `remove_follow_up_template(idx)`, `move_follow_up_template(idx, up)`
    - `follow_up_template_label(idx) -> String` (tra `self.templates`, fallback `follow_up_template_names[idx]`, cuối cùng là ID)
    - `add_follow_up_step(kind)`, `remove_follow_up_step(idx)`, `move_follow_up_step(idx, up)`, `select_follow_up_step(idx)`, `set_follow_up_step_mode(idx, mode)`, `set_follow_up_step_target_session(idx, sid)`, `insert_follow_up_step_variable(idx, token)`
    - `follow_up_chain_preview() -> Option<String>`
  - `build_schedule(calendar)`: gộp `times_of_day` + `time_of_day_input` (nếu không rỗng) cho `Daily`/`Weekly`/`Monthly`; gộp `once_run_ats` + `once_datetime_input` (nếu không rỗng) cho `Once`; truyền `skip_weekdays` (chỉ `Daily`/`Monthly`/`Interval`) và `skip_dates` (mọi loại trừ `Once`), rồi gọi `normalize_automation_schedule`.
  - `build_action()`: chuyển `follow_up_steps` sang `Vec<WorkflowStepSpec>` qua `to_spec()`, đồng bộ `follow_up_template_ids` & `follow_up_template_names`, rồi gọi `normalize_automation_action(act, true)`.
  - `AutomationUiState`: thêm `pub focused_job_id: Option<String>` để làm nổi bật thẻ khi nhảy từ Spotlight.
  - `format_automation_schedule_summary`: rút gọn tối đa 4 khung giờ (`08:00, 09:00, 10:00 +2` khi `> 4`), bỏ hậu tố `(+N khung giờ)` thừa.

#### B. Spotlight (`crates/app/src/state.rs` & `crates/app/src/view.rs`)
- Thêm variant `SpotlightItemKind::AutomationJob { job_id: String, enabled: bool }` (identity key `automation-job:<id>`, badge `"Lịch"`).
- Trong `build_search_spotlight_rows`: chấm điểm các job trong `state.automations.jobs` theo `name` (primary) và `project_name`, `template_name`, `automation_action_summary`, trạng thái `"đang bật"` / `"đang tắt"` (secondary); ưu tiên nhẹ job đang bật (`u8::from(job.enabled)`), sắp xếp theo `updated_at_ms`.
- Khi chọn `SpotlightItemKind::AutomationJob { job_id, .. }` trong `view.rs`: đóng Spotlight, đặt `state.automations.focused_job_id = Some(job_id.clone())`, chèn `job_id` vào `expanded_history_ids`, và gọi `handle_open_workflows(WorkflowTab::Schedules, None, window, cx)`.

#### C. Views (`crates/app/src/view.rs`, `workflow_view.rs`, `automation_view.rs`)
- `view.rs`: thêm 2 field `aut_skip_date_from_input` và `aut_skip_date_to_input` (đăng ký `cx.observe`, focus handles, escape/clear list); thêm arm `SpotlightItemKind::AutomationJob` cho badge & activate; đảm bảo `close_active_modal` / `clear_automation_modal_inputs` cũng xoá `wf_step_title_input` và `wf_step_prompt_input`.
- `workflow_view.rs`:
  - Thêm `WorkflowStepEditorTarget::AutomationFollowUp` (chấp nhận `Existing` session mode giống `Attach`/`RunEditor`, cho phép `min_steps = 0`, giới hạn `MAX_AUTOMATION_FOLLOW_UP_STEPS = 10` khi bấm `+ Bước`).
  - Đổi `render_workflow_step_editor_section`, `sync_step_editor_inputs`, `flush_step_editor_inputs` (hoặc helper `pub(crate)`) để `automation_view.rs` gọi trực tiếp.
  - Trên thẻ template (`wf-tpl-run`), thêm nút `Lập lịch` (`("wf-tpl-schedule", idx)`) gọi `this.open_automation_job_editor_for_template(tpl, window, cx)`.
- `automation_view.rs`:
  - Thêm `open_automation_job_editor_for_template`.
  - Làm nổi bật viền xanh nhẹ cho thẻ khớp `ui.focused_job_id` (xoá highlight khi click thao tác khác hoặc chuyển tab nếu cần).
  - Trong `render_automation_job_modal`:
    - Hiển thị chip list + ô thêm + nút `+ Thêm giờ` (`Daily`/`Weekly`/`Monthly`) và `+ Thêm mốc` (`Once`).
    - Hiển thị khu vực **Ngày loại trừ**: chip `skipWeekdays` (`Daily`/`Monthly`/`Interval`) + 2 ô `Từ ngày` / `Đến ngày (tuỳ chọn)` + nút `+ Thêm` + chip `skipDates` + `Xóa tất cả` (mọi loại trừ `Once`).
    - Hiển thị khu vực **Chuỗi tiếp nối (Follow-up, tùy chọn)**: picker thêm template (tối đa 5) + danh sách đã chọn có nút `↑`, `↓`, `×`; gọi `self.render_workflow_step_editor_section(WorkflowStepEditorTarget::AutomationFollowUp, submitting, cx)` (tối đa 10); hiển thị dòng preview chuỗi chạy.
    - Bỏ banner `preserved_advanced_summary()`.
    - Gọi `sync_step_editor_inputs` khi mở modal và `flush_active_step_editor_inputs` trước khi submit.

---

### 4.2. Mobile PWA (`web/`)

- **`web/src/types.ts`:** export thêm `MAX_AUTOMATION_FOLLOW_UP_TEMPLATES = 5`, `MAX_AUTOMATION_FOLLOW_UP_STEPS = 10`, `MAX_AUTOMATION_SKIP_DATE_RANGE_DAYS = 90`.
- **`web/src/lib/automations.ts`:**
  - Export `expandSkipDateRange(fromRaw, toRaw)` (trả `{ dates?: string[]; error?: string }`, kiểm tra định dạng `YYYY-MM-DD`, ngày hợp lệ theo lịch dương, `from <= to`, tối đa 90 ngày).
  - Mở rộng `BuildAutomationScheduleParams` & `buildAutomationSchedule` nhận `timesOfDay?: readonly string[]`, `onceDateTimeInputs?: readonly string[]`, `skipWeekdays?: readonly number[]`, `skipDates?: readonly string[]` (vẫn giữ tương thích `timeOfDay` / `onceDateTimeInput` đơn lẻ nếu caller chỉ truyền 1 giá trị).
  - Thêm `buildAutomationJobPayload(params)` gửi trực tiếp `schedule` và `action` đã chỉnh sửa (bao gồm xoá sạch `skipWeekdays`/`skipDates`/`followUp*` khi người dùng xoá hết), kiểm tra `once` phải có ít nhất 1 mốc tương lai trên toàn bộ `runAts` khi `enabled === true`.
  - Thêm `formatFollowUpChainPreview(primaryLabel, followUpTemplateIds, followUpTemplateNames, templates, followUpStepsCount)`.
  - Dọn `formatAutomationSchedule`: bỏ `formatExtraTimesSuffix` trùng lặp (để `formatTimeList` hiển thị `08:00, 18:00` hoặc `08:00, 09:00, 10:00 +2`).
- **`web/src/components/WorkflowTemplateSheet.tsx`:**
  - Thêm `minSteps?: number` và `maxSteps?: number` vào `WorkflowStepEditorProps`; ẩn/disable nút thêm bước khi `maxSteps !== undefined && steps.length >= maxSteps`; dùng `minSteps ?? (lockedCount > 0 ? 0 : 1)` cho `removeStep`.
- **`web/src/components/AutomationJobSheet.tsx`:**
  - Thêm prop `initialTemplate?: WorkflowTemplate | null` (điền sẵn `name`, `scheduleKind = "daily"`, `actionKind = "workflow"`, `templateId`, `workspacePath`, `autoApprove`).
  - Thay ô đơn bằng mảng `<input type="time">` (`timesOfDay`, `+ Thêm giờ`, `×`) và mảng `<input type="datetime-local">` (`onceDateTimeInputs`, `+ Thêm mốc`, `×`).
  - Thêm khu vực **Ngày loại trừ** (`skipWeekdays` chip row; `skipDates` với chuyển đổi `1 ngày` / `Khoảng ngày` + nút `+ Thêm` + chip xoá được + `Xóa tất cả`).
  - Thêm khu vực **Chuỗi tiếp nối (Follow-up)** (chọn & sắp xếp tối đa 5 template; `WorkflowStepEditor` với `minSteps={0}`, `maxSteps={10}`, `allowExistingSession={true}`, `targetSessions={antigravitySessions}`; dòng xem trước chuỗi chạy).
  - Bỏ ghi chú `preserved` và chuyển submit sang `buildAutomationJobPayload`.
- **`web/src/components/WorkflowsView.tsx` & `web/src/App.tsx`:**
  - Thêm `onScheduleTemplate?: (template: WorkflowTemplate) => void` vào `WorkflowsView` và nút `Lập lịch` trên mỗi thẻ template.
  - Cập nhật state `automationJobSheet` trong `App.tsx` thành `{ open: boolean; job: AutomationJob | null; initialTemplate: WorkflowTemplate | null }` và truyền xuống `AutomationJobSheet`.
- **`web/src/styles.css`:** bổ sung style gọn cho danh sách slot giờ/ngày, chip `skipDates` có nút xoá, và hàng follow-up template.
- Rebuild `web/dist/` bằng `npm run build` để `crates/server` nhúng bản mới nhất.

---

## 5. Kế hoạch kiểm chứng (Verification)

1. `node --test web/tests/automations.test.ts` (bổ sung test cho multi-times, multi-once, `expandSkipDateRange`, `skipWeekdays`/`skipDates`, `buildAutomationJobPayload` cho phép xoá trường nâng cao, `formatFollowUpChainPreview`, và tóm tắt lịch không trùng).
2. `npm --prefix web run typecheck && npm --prefix web run build`
3. `cargo fmt --all -- --check`
4. `cargo clippy --workspace --all-targets -- -D warnings`
5. `cargo test --workspace` (bao gồm unit test mới cho `automation_state.rs`, `workflow_view.rs` step editor `AutomationFollowUp`, và `state.rs` Spotlight `AutomationJob`).
6. `cargo build --bin agent-desk`
