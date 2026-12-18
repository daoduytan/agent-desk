# Stage 2F-7 — Chuyển đổi Agent giữa phiên (Cross-Agent Handoff) & Chuẩn hóa thứ tự tin nhắn (`message_order`)

- **Trạng thái:** Đang triển khai (`feat/stage2f7-cross-agent-handoff-and-message-order`)
- **Ngày:** 2026-12-19
- **Phạm vi:** `crates/core`, `crates/server`, `crates/app`, `web/`
- **Tham chiếu nghiệp vụ (chỉ đọc):** `../agent-manager/internal/node/handoff.go`, `../agent-manager/internal/store/message_order.go`, `../agent-manager/internal/store/agent_meta.go`, `../agent-manager/internal/node/agent.go`

---

## 1. Mục tiêu

Hoàn thành mục cuối cùng của Chặng 2 trong lộ trình:
1. Cho phép người dùng chuyển đổi tự do giữa cả 6 agent hỗ trợ (`Antigravity`, `Cline`, `Grok Build/Cursor`, `Devin`, `OpenCode`, `Codex`) ngay trong một phiên đang mở (cả Desktop GPUI lẫn Mobile PWA).
2. Khi chuyển sang agent khác, tự động đóng gói **delta handoff** (chỉ các tin nhắn sau `handoffWatermarks[targetAgent]` mà không phải do `targetAgent` tạo ra, hoặc tin nhắn `isBranchContext`) trong khối `[AGENT_MANAGER_HANDOFF_START]...[AGENT_MANAGER_HANDOFF_END]`.
3. Lưu toàn bộ trạng thái chuyển đổi và sổ cái tin nhắn multi-agent vào `state.db` (`hub.db` luôn giữ **chỉ đọc**).
4. Chuẩn hóa thứ tự tin nhắn theo thời gian chuẩn tắc (`message_order`), tự động sửa đảo ngược thứ tự giữa các backend và ánh xạ lại `handoffWatermarks` cùng `session_branch.origin.sourceStepIndex`.
5. Ẩn hoàn toàn các peer session khỏi danh sách inbox, gom toàn bộ sự kiện live streaming / permission / Stop / Delete về `primary_id`.
6. Giữ nguyên ràng buộc đơn-agent Antigravity cho Workflow, Automation và Branch.

---

## 2. Thiết kế dữ liệu

### 2.1 Mở rộng `ChatMessage` (`crates/core/src/models.rs`)
Thêm 2 trường tùy chọn, serialize camelCase và bỏ qua khi rỗng / `None`:
- `backend_session_id: String` (`backendSessionId`)
- `source_step_index: Option<i64>` (`sourceStepIndex`)

### 2.2 `session_agent_meta` & `multi_agent_message` trong `state.db`
- Bucket `session_agent_meta` (`id = primary_id`):
  - Khớp schema JSON của Go `agent-manager`: `primaryBackendAgent`, `activeAgent`, `model`, `modelByAgent`, `peerSessions`, `handoffWatermarks`, `updatedAt`.
  - Overlay ưu tiên `state.db` trước, fallback sang `hub.db` (chỉ đọc) qua `load_effective_session_agent_meta`.
- Bucket `multi_agent_message` (`id = {primary_id}:n{abs:010}` cho bước âm, `{primary_id}:p{step:010}` cho bước `>= 0`):
  - Khóa sắp xếp ổn định bao gồm cả các snapshot nhánh cha (`step_index < 0`, `is_branch_context = true`).
  - Lần đầu phiên đơn-agent chuyển sang multi-agent, toàn bộ lịch sử trước đó được seed nguyên tử vào `multi_agent_message`.
- Xóa phiên chính (`delete_multi_agent_session_data`):
  - Xóa `session_agent_meta/{primary_id}` và mọi bản ghi `multi_agent_message` của phiên.
  - Với mọi `peer_id != primary_id`, xóa `agent_session` / `agent_session_message` tương ứng và ghi tombstone `deleted_session` trong `state.db` để peer Antigravity/hub không bao giờ hiện lại.

---

## 3. Delta Handoff (`crates/core/src/handoff.rs` & `crates/core/src/branch.rs`)

- Tách helper dùng chung `pack_handoff_prompt(intro, messages, user_prompt, max_bytes)` trong `branch.rs` (giữ nguyên `MAX_BRANCH_HANDOFF_BYTES = 24_000` và `MAX_HANDOFF_FILES = 20`).
- `build_delta_handoff_prompt(target_agent, watermark, messages, user_prompt)`:
  - `MAX_DELTA_HANDOFF_BYTES = 10_000`, `UNSEEN_WATERMARK = i64::MIN`.
  - Lọc các tin nhắn có `step_index > watermark` VÀ (`is_branch_context` HOẶC `agent_type != Some(target_agent)`).
  - Gọi `pack_handoff_prompt` để cắt theo ranh giới UTF-8, đính kèm tối đa 20 tệp đã chạm, và loại bỏ sentinel lồng nhau.

---

## 4. Điều phối Peer-to-Primary & Ghi log một điểm trong `AgentRuntime`

- `StartSessionOptions` thêm `suppress_create_failed_event: bool` (mặc định `false`) để lỗi khởi tạo peer không phát `SessionCreateFailed` toàn cục làm ảnh hưởng `new_session_draft`.
- `AgentRuntime` quản lý:
  - `peer_routes` (`peer_id -> primary_id`),
  - `active_backend_by_primary`, `active_turn_meta_by_primary`,
  - `pending_peer_startups`, `cancelled_peer_startups`,
  - `settings_store` (tùy chọn).
- Luồng xử lý sự kiện tập trung tại `AgentRuntime`:
  1. Đổi `peer_id -> primary_id` (chuyển `SessionCreated` của peer thành `TurnStarted` của `primary_id`; giữ nguyên `agent_type` suy luận từ `peer_id` trên `ModelsDiscovered` trước khi rewrite).
  2. Ghi bền vững **một điểm duy nhất** ngay trước khi fan-out: thử `handoff::record_multi_agent_acp_event` trước; nếu trả `Ok(false)` mới fallback sang `agent_store::record_agent_acp_event`. Gỡ bỏ các lời gọi ghi trùng lặp ở `crates/server/src/runtime.rs` và `crates/app/src/view.rs`.
  3. Khi `TurnCompleted`, xóa `active_backend_by_primary` / `active_turn_meta_by_primary` của phiên.
- `cancel_session(primary_id)`:
  - Nếu peer đang khởi tạo (`pending_peer_startups`), đánh dấu hủy để `on_created` hủy ngay sau khi đăng ký route.
  - Nếu có `active_backend_by_primary[primary_id]`, chuyển tiếp hủy tới manager của backend đang chạy.
- `dispatch_session_prompt`:
  - Fast path đơn-agent khi không đổi agent và phiên chưa phải multi-agent (không ghi thêm vào `state.db`).
  - Nhánh multi-agent: nạp `pre_msgs`, tính delta handoff + watermark, cập nhật `session_agent_meta`.
    - Có sẵn backend/peer -> `send_prompt_for_agent` (rollback nếu lỗi đồng bộ).
    - Chưa có peer -> `begin_peer_startup`, `start_session_for_agent` với `on_created` (đăng ký route trước khi emit `SessionCreated`, lưu meta & seed ledger) và `on_create_failed` (rollback attachment binding nếu có, emit `TurnCompleted { error }` trên `primary_id`).

---

## 5. Chuẩn hóa thứ tự tin nhắn (`crates/core/src/message_order.rs`)

- `MAX_BACKWARD_JUMP_MS = 2_000` (`2_000_000_000 ns`).
- `canonical_message_order(msgs)`:
  - Dùng đồng hồ `i128` nano giây để clamp bước nhảy lùi nhỏ (`<= 2s`) thành `prev + 1ns` trong từng nhóm `(agent_type, backend_session_id)` có `source_step_index`.
  - Trả `None` (từ chối đảo lại) nếu thiếu `created_at_ms <= 0` hoặc bước nhảy lùi `> 2s`.
  - Sắp xếp ổn định theo `(effective_ns, step_index)`.
- `remap_step_boundary(old_to_new, old_steps, old_step)`: giữ nguyên sentinel âm, ánh xạ chính xác hoặc về bước gần nhất `<= old_step`.
- `normalize_session_message_order(store, session_id, now_ms)`: chạy nguyên tử trong `with_transaction`, bảo toàn snapshot âm (`is_branch_context` hoặc `step_index < 0`), đánh số lại `0..n-1`, ánh xạ lại `handoffWatermarks` và `session_branch.origin.sourceStepIndex`.
- `normalize_loaded_multi_agent_sessions(store, now_ms)`: sửa dữ liệu đảo ngược khi khởi động server/app.

---

## 6. REST API, Desktop GPUI & Mobile PWA

- **Server (`crates/server`):**
  - `SendPromptRequest` thêm `agentType?: string`; bỏ chặn `session.is_multi_agent` trên `/prompt` và `/messages`.
  - Kiểm tra `target_agent` thuộc 6 agent hỗ trợ, đã bật trong runtime, và kiểm tra quy tắc không nhận ảnh của Cline theo `target_agent`.
  - `DELETE /api/sessions/{id}` dọn `session_agent_meta`, `multi_agent_message`, peer route và tombstone peer.
  - Phát `Resync` khi `TurnStarted`/`TurnCompleted` của phiên multi-agent.
- **Desktop GPUI (`crates/app`):**
  - Gỡ `ComposerEligibility::DisabledMultiAgent`.
  - Thêm `selected_agent_by_session`, `selected_model_by_session_agent`, `agent_picker_open` và `QueuedPrompt.agent_type`.
  - Không fallback sang `session.model` của agent cũ khi `target_agent != session.agent_type`.
  - Thêm nút chọn Agent + popover 6 agent cạnh nút chọn Model, hiển thị badge agent trên từng tin nhắn khi phiên là multi-agent hoặc `msg.agent_type != session.agent_type`.
  - Khóa Workflow attach khi `session.is_multi_agent || target_agent != Antigravity`.
- **Mobile PWA (`web/`):**
  - Mở khóa `canSendPrompt` cho phiên multi-agent; giữ Workflow attach & Branch riêng cho Antigravity đơn-agent.
  - Thêm pill chọn Agent + bottom sheet 6 agent cạnh pill Model; truyền `agentType` khi gọi `sendSessionPrompt`.
  - Helper `resolveSessionModelForTargetAgent` trong `web/src/lib/agents.ts` ngăn rò rỉ model cũ sang agent mới.
  - Hiển thị `.msg-agent-badge` trên từng tin nhắn khi phù hợp.

---

## 7. Tiêu chí nghiệm thu

- Chuyển đổi qua lại Antigravity -> Codex -> OpenCode -> Antigravity -> Codex (tái sử dụng peer Codex, delta handoff chỉ chứa tin nhắn sau watermark).
- Không có peer session trùng lặp trên inbox (cả peer có tiền tố lẫn peer Antigravity).
- Stop giữa lượt peer hủy đúng backend; Delete phiên chính xóa sạch meta/ledger/peer.
- Đảo ngược thứ tự timestamp giữa nhiều backend được `message_order` chuẩn hóa nguyên tử và remap watermark / branch origin.
- Vượt qua toàn bộ 7 cổng kiểm tra (`web` typecheck, test, build; `cargo fmt`, `clippy -D warnings`, `test --workspace`, `build --bin agent-desk`) với 0 error, 0 warning.
