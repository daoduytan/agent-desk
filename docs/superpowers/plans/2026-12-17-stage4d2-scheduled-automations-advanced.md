# Kế hoạch Triển khai Chặng 4D-2 — Scheduled Automations Nâng Cao

> **Spec:** [2026-12-17-stage4d2-scheduled-automations-advanced-design.md](../specs/2026-12-17-stage4d2-scheduled-automations-advanced-design.md)
> **Nhánh làm việc:** `feat/stage4d2-scheduled-automations-advanced`
> **Phạm vi:** Chỉ `crates/app` và `web/` (+ rebuild `web/dist/`). Không sửa `crates/core`, `crates/server`, `Cargo.toml`, `Cargo.lock`, `web/package.json`.

---

## Task 1 — Desktop Pure State (`crates/app/src/automation_state.rs`) [TDD]

1. **RED:** Viết/cập nhật unit tests trong `crates/app/src/automation_state.rs`:
   - `new_from_template` điền sẵn tên, `Daily`, `Workflow`, `template_id`/`name`, `auto_approve`, và project khớp `default_project_name` (fallback project đầu tiên).
   - `add_time_of_day` / `remove_time_of_day` (sort, dedup, giới hạn 24, báo lỗi định dạng) và tự gộp `time_of_day_input` đang gõ dở trong `build_schedule`.
   - `add_once_run_at` / `remove_once_run_at` (sort, dedup theo UTC ms, giới hạn 20) và tự gộp `once_datetime_input` đang gõ dở.
   - `toggle_skip_weekday` (chỉ xuất cho `Daily`/`Monthly`/`Interval`, bỏ qua cho `Weekly`/`Once`).
   - `expand_skip_date_range` & `add_skip_dates_from_inputs` / `remove_skip_date` / `clear_skip_dates` (ngày lẻ, khoảng ngày hợp lệ, qua năm/năm nhuận, `from > to`, quá 90 ngày/lần, vượt 365 tổng).
   - `add_follow_up_template` / `remove_follow_up_template` / `move_follow_up_template` (tối đa 5, không trùng khi thêm mới, fallback tên template đã xoá).
   - `add_follow_up_step` / `remove_follow_up_step` (cho phép xoá về 0 bước) / `move_follow_up_step` / `select_follow_up_step` / `set_follow_up_step_mode` / `set_follow_up_step_target_session` / `insert_follow_up_step_variable` (tối đa 10).
   - `from_existing` + xoá sạch `skip_dates`/`follow_up_*` + `build_update_patch` trả mảng rỗng (không tự khôi phục giá trị cũ).
   - `follow_up_chain_preview` và `format_automation_schedule_summary` không còn lặp `(+N khung giờ)` khi đã liệt kê đủ giờ.
2. **GREEN:** Triển khai các thay đổi trong `crates/app/src/automation_state.rs` (cùng helper `pub(crate)` nếu cần từ `workflow_state.rs`).
3. **VERIFY:** `cargo test -p agent-desk-app automation_state`

---

## Task 2 — Desktop Spotlight (`crates/app/src/state.rs`) [TDD]

1. **RED:** Thêm unit test Spotlight trong `crates/app/src/state.rs` xác nhận:
   - Tìm kiếm (có và không dấu tiếng Việt) trả về `SpotlightItemKind::AutomationJob` cho cả job bật và job tắt, với identity key `automation-job:<id>` và job bật được ưu tiên nhẹ khi điểm ngang nhau.
   - `focused_job_id` lưu được trên `AutomationUiState`.
2. **GREEN:** Thêm `SpotlightItemKind::AutomationJob { job_id, enabled }` và chấm điểm trong `build_search_spotlight_rows` (kèm `make_automation_job_spotlight_item`).
3. **VERIFY:** `cargo test -p agent-desk-app spotlight`

---

## Task 3 — Desktop GPUI Views (`view.rs`, `workflow_view.rs`, `automation_view.rs`)

1. **`crates/app/src/workflow_view.rs`:**
   - Mở rộng `WorkflowStepEditorTarget` thêm `AutomationFollowUp` (cho phép `Existing`, `min_steps = 0`, `max_steps = MAX_AUTOMATION_FOLLOW_UP_STEPS`).
   - Đặt visibility `pub(crate)` cho các helper cần gọi từ `automation_view.rs` (`render_workflow_step_editor_section`, `sync_step_editor_inputs`, `flush_active_step_editor_inputs` nếu chưa `pub(crate)`).
   - Thêm nút `Lập lịch` trên mỗi thẻ Workflow Template gọi `open_automation_job_editor_for_template`.
   - Thêm unit test `allowed_session_modes_for_step_editor(AutomationFollowUp)`.
2. **`crates/app/src/view.rs`:**
   - Thêm 2 `ComposerView`: `aut_skip_date_from_input` và `aut_skip_date_to_input` (khởi tạo, `cx.observe`, focus handles, danh sách modal inputs).
   - Xử lý `SpotlightItemKind::AutomationJob` ở `spotlight_kind_badge` (`"Lịch"`) và `activate_spotlight_item` (mở `WorkflowTab::Schedules`, set `focused_job_id`, mở rộng `expanded_history_ids`).
   - Xoá `wf_step_title_input` và `wf_step_prompt_input` khi đóng modal automation.
3. **`crates/app/src/automation_view.rs`:**
   - Thêm `open_automation_job_editor_for_template`, đồng bộ 2 ô skip-date và step editor khi mở/flush/clear modal.
   - Làm nổi bật thẻ khớp `ui.focused_job_id`.
   - Cập nhật `render_automation_job_modal`: multi-times chip + `+ Thêm giờ`, multi-once chip + `+ Thêm mốc`, khu vực `Ngày loại trừ` (`skipWeekdays` + `skipDates` single/range), khu vực `Chuỗi tiếp nối` (template picker + reorder + `WorkflowStepEditorTarget::AutomationFollowUp` + preview), bỏ banner `preserved_advanced_summary`.
4. **VERIFY:** `cargo test -p agent-desk-app`

---

## Task 4 — Mobile PWA Helpers & Tests (`web/src/types.ts`, `web/src/lib/automations.ts`, `web/tests/automations.test.ts`) [TDD]

1. **RED:** Thêm/cập nhật test trong `web/tests/automations.test.ts`:
   - `expandSkipDateRange` (ngày lẻ, khoảng ngày, qua năm/năm nhuận, sai định dạng, `from > to`, vượt 90 ngày).
   - `buildAutomationSchedule` với `timesOfDay` nhiều giờ, `onceDateTimeInputs` nhiều mốc, `skipWeekdays` (lọc theo kind), `skipDates` (lọc theo kind & giới hạn 365).
   - `buildAutomationJobPayload` cho create/update, cho phép xoá sạch `skipDates`/`followUp*`, và kiểm tra `once` phải có ít nhất 1 mốc tương lai trên toàn bộ `runAts`.
   - `formatFollowUpChainPreview`.
   - `formatAutomationSchedule` không lặp `(+N khung giờ)`.
2. **GREEN:** Cập nhật `web/src/types.ts` và `web/src/lib/automations.ts`.
3. **VERIFY:** `node --test web/tests/automations.test.ts`

---

## Task 5 — Mobile PWA Components & Build (`web/src/components/*`, `web/src/App.tsx`, `web/src/styles.css`)

1. **`WorkflowTemplateSheet.tsx`:** thêm prop tuỳ chọn `minSteps?: number` và `maxSteps?: number` cho `WorkflowStepEditor`.
2. **`AutomationJobSheet.tsx`:** thêm `initialTemplate`, multi-time rows, multi-once rows, `skipWeekdays` + `skipDates` (single/range), follow-up templates picker/reorder + `WorkflowStepEditor` (`minSteps={0}`, `maxSteps={10}`, `allowExistingSession`, `targetSessions`), chain preview, dùng `buildAutomationJobPayload`, bỏ cảnh báo `preserved`.
3. **`WorkflowsView.tsx` & `App.tsx`:** thêm nút `Lập lịch` trên thẻ template và nối state `automationJobSheet.initialTemplate`.
4. **`styles.css`:** bổ sung CSS gọn cho các control mới.
5. **VERIFY:** `npm --prefix web run typecheck && npm --prefix web run build && node --test web/tests/automations.test.ts`

---

## Task 6 — Cổng kiểm tra toàn workspace & Cập nhật tài liệu

1. Chạy đầy đủ:
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `cargo build --bin agent-desk`
2. Cập nhật [README.md](../../../README.md) và [2026-12-04-workspace-init-and-roadmap-design.md](../specs/2026-12-04-workspace-init-and-roadmap-design.md) đánh dấu hoàn thành **Chặng 4D-2**.
3. Commit gọn gàng trên nhánh `feat/stage4d2-scheduled-automations-advanced` theo Conventional Commits (và hỏi người dùng trước khi merge vào `main` nếu cần).
