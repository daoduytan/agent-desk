# Stage 2G — Antigravity Language Server Permission Interaction Polling & Targeted Resolution

- **Trạng thái:** Đang triển khai (`feat/stage2g-antigravity-ls-permission-polling`)
- **Ngày:** 2026-12-19
- **Phạm vi:** `crates/core`, `crates/server`, `crates/app`, `web/`
- **Tham chiếu nghiệp vụ (chỉ đọc):** `../agent-manager/internal/node/antigravity/lsclient.go`, `../agent-manager/internal/node/agent.go`

---

## 1. Mục tiêu

Hoàn thành hạng mục cuối cùng của **Chặng 2**: polling và xử lý có mục tiêu (targeted resolution) các yêu cầu cấp quyền / hỏi người dùng (`permission`, `filePermission`, `runCommand`, `askQuestion`, trình duyệt, MCP, phê duyệt) trực tiếp từ Antigravity Language Server cục bộ khi phiên chạy ngoài ACP hoặc không đi qua hook bridge.

---

## 2. Thiết kế `crates/core/src/antigravity_ls.rs`

- **Mở rộng `ALLOWED_LS_RPC_METHODS` (7 method loopback-only qua `/usr/bin/curl --config -`):**
  - Giữ nguyên: `CancelCascadeInvocation`, `GetCascadeTrajectory`, `GetCascadeTrajectorySteps`, `CancelCascadeSteps`.
  - Thêm mới: `HandleCascadeUserInteraction`, `ResolveOutstandingSteps`, `SmartFocusConversation`.
- **ID quyền xác định & SHA-256 thuần Rust (không thêm crate ngoài):**
  - Triển khai `sha256_bytes` chuẩn FIPS 180-4 nội bộ.
  - `traj_id_hash(traj_id)`: 8 ký tự hex thường của 4 byte đầu SHA-256 (`traj_id.trim()`).
  - `format_ls_permission_id(session_id, waiting)`: `perm-<session_id>-ls-<8-hex>-<step>-<kind>`.
  - `parse_ls_permission_id` / `is_ls_permission_id`: phân tách qua `rfind("-ls-")` + `splitn(3, '-')`.
- **Các kiểu dữ liệu & hằng số:**
  - `LS_TAIL_WINDOW = 25`, `LS_TAIL_MAX_PAGES = 10`, `LS_WAITING_CACHE_TTL_MS = 1_000`.
  - `WaitingInteraction`, `LsPermissionTarget`, `LsResolveError` (`NoLanguageServer`, `NoWaitingInteraction`, `DispatchFailed`, `RpcError`).
- **Kiểm tra trạng thái chờ (`inspect_waiting_interaction_with_rpc` / `inspect_waiting_interaction_direct`):**
  - Đọc phần đuôi trajectory 25 bước (phân trang tối đa 10 trang); lỗi RPC giữa chừng trả về `Err` để tuyệt đối không coi là "không có quyền đang chờ".
  - Cache 1 giây theo `conversation_id`, dọn mục cũ hơn 2 phút khi > 256 phần tử.
  - Hỗ trợ `filePermission`, `permission`, `askQuestion` (tái sử dụng `questions::parse_ask_question_items`), `runCommand`, các khóa trình duyệt/MCP/phê duyệt và khóa đầu tiên theo thứ tự từ điển trong `requestedInteraction`.
- **Xử lý có mục tiêu (`resolve_targeted_interaction_with_rpc` / `resolve_targeted_interaction_direct`):**
  - Bảo vệ stale target (`matches_target`): chỉ gửi `HandleCascadeUserInteraction` khi `(traj_hash, step_index, interaction_kind)` khớp.
  - Khớp lựa chọn `askQuestion` hai vòng (chính xác có/không tiền tố `(Recommended)`/`(Khuyên dùng)`/`(Đề xuất)`, sau đó khớp chuỗi con).
  - Thử lần lượt các cặp `(trajectoryId, stepIndex)` ứng viên; nếu thất bại trên bước chờ đã xác nhận, fallback sang `ResolveOutstandingSteps` (khi cho phép) hoặc `CancelCascadeSteps` (khi từ chối).
  - Gọi `SmartFocusConversation` best-effort sau khi xử lý thành công.

---

## 3. Thiết kế `crates/server/src/ls_poller.rs`

- `ServerConfig` thêm:
  - `enable_ls_permission_poller: bool` (`false` trong `Default` để cô lập unit/integration test khỏi Antigravity IDE thật trên máy; `true` trong `from_env()`, tắt được bằng `AGENT_DESK_LS_POLL=0`).
  - `ls_poll_interval_ms: u64` (mặc định `2_000`, clamp `>= 200` khi lặp).
- `is_external_permission_id(perm_id)` hợp nhất `hook-perm-*` và `*-ls-<8-hex>-<step>-<kind>`.
- `LsPermissionManager` (cho phép inject `LsPermissionHooks` trong test):
  - `poll_once`: quét các phiên Antigravity cấp cao (gồm cả peer Antigravity trong phiên multi-agent) và subagent đang chạy/chờ quyền/cập nhật trong 15 giây gần nhất; bỏ qua nếu đã có quyền ACP/Hook cùng `session_id`; giữ nguyên thẻ cũ khi LS không kết nối được; thay thế thẻ cũ khi chuyển stage; đánh giá Auto-Approve (kể cả kế thừa từ phiên cha đối với subagent); phát WS `PermissionRequested`/`PermissionResolved`, `ServerUiEvent` và Web Push.
  - `decide_permission_blocking`: chặn double-tap bằng `inflight_decisions` (409 Conflict), chặn tái xuất hiện trong 3 giây (`recently_resolved`), giữ nguyên thẻ khi lỗi upstream (502 Bad Gateway).
  - `sweep_auto_approve_pending` và `clear_session_ls_permissions` khi bật Auto-Approve hoặc Stop phiên/subagent.

---

## 4. Đồng bộ `crates/app` & `web/`

- **`crates/app`:**
  - Dùng `is_external_permission_id` thay vì chỉ kiểm tra `HOOK_PERM_ID_PREFIX` trong `state.rs` và `view.rs` để quyền LS không bị xóa nhầm khi ACP `TurnCompleted`/`ProcessExited`.
  - Dispatch `handle.decide_ls_permission(...)` bất đồng bộ trên `cx.background_executor()`, chặn bấm đúp bằng `deciding_ls_perm_ids`.
- **`web/`:**
  - Thêm `isExternalPermissionId` trong `web/src/lib/agents.ts` và dùng trong `web/src/App.tsx` khi xử lý `turnCompleted` và `processExited`.

---

## 5. Tiêu chí nghiệm thu

- SHA-256 test vectors, parse/format ID quyền LS, kiểm tra tail pagination, tất cả loại interaction, stale target guard, fallback `ResolveOutstandingSteps`/`CancelCascadeSteps` và test HTTP loopback thật qua `curl`.
- Integration test server: poll -> card/WS/UI -> decide (allow + multi-question `ask_question`) -> double-tap 409 -> stale mismatch -> subagent rollup + Auto-Approve kế thừa + Stop + survive ACP `TurnCompleted`/`ProcessExited` + Auto-Approve sweep.
- Toàn bộ 7 cổng kiểm tra (`web` typecheck/test/build; `cargo fmt`, `clippy -D warnings`, `test --workspace`, `build --bin agent-desk`) đạt 0 error, 0 warning.
