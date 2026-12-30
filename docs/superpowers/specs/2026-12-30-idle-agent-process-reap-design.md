# Idle Coding Agent Subprocess Reaping & Manual Stop

## Intent & Why

Hiện tại `AcpManager` (OpenCode, Claude, Antigravity, Devin, Cline, ...) và `CodexManager` giữ **một subprocess dùng chung** sống suốt vòng đời app `agent-desk`. Sau khi người dùng làm xong việc với một session, `invalidate_idle_session` chỉ gửi `session/close` để bỏ session khỏi cache phía subprocess chứ không đóng process; subprocess chỉ thực sự thoát khi gọi `shutdown()` lúc tắt hẳn app. Kết quả là trong popover System Metrics vẫn thấy `opencode` (hoặc agent khác) chiếm RAM dù đã rảnh.

Mục tiêu của thiết kế này là giải phóng RAM của subprocess coding agent một cách an toàn và tự động khôi phục được khi người dùng gửi turn tiếp theo.

## Goals, Non-Goals, Anti-Goals

- **Goals:**
  - Cho phép đóng **có thể tái khởi động** (reversible) subprocess đang rảnh của từng agent manager mà không đánh dấu manager `closed = true`.
  - Tự động dọn subprocess rảnh sau một khoảng thời gian không hoạt động.
  - Cho phép người dùng bấm tắt thủ công ngay trong popover System Metrics khi thấy một agent subprocess đang chiếm RAM.
  - Giữ trải nghiệm liền mạch: turn tiếp theo tự động spawn lại subprocess và load lại session lazily như khi mới mở app.
- **Non-Goals:**
  - Không thay đổi kiến trúc từ 1 subprocess dùng chung sang 1 subprocess cho mỗi session.
  - Không kill tiến trình hệ thống hoặc helper không thuộc `AgentRuntime` (ví dụ `caffeinate`, `cloudflared`, `git`).
  - Không thay đổi giao diện hay thêm màn hình Settings mới ở đợt này.
- **Anti-Goals:**
  - Không kill nhầm subprocess đang chạy turn, đang chờ permission, đang khởi tạo, hoặc đang đóng session.
  - Không so khớp process theo tên chuỗi (`"opencode"`) vì dễ nhầm tiến trình; phải đối chiếu bằng PID thật (`child.id()`).

## Constraints

- Giữ đúng ranh giới dependency: logic vòng đời subprocess nằm ở `crates/core`, không phụ thuộc `gpui` hay `axum`.
- `AcpProcess` / `CodexClient` hiện chưa expose `pid()`; cần lưu `child.id()` ngay khi spawn để nhận diện đúng manager sở hữu.
- Dùng `Result<T, E>` rõ ràng; tránh `unwrap()`/`expect()` trong code sản phẩm; không khóa mutex khi đang gọi `proc.close()` hoặc chờ thread.

## Approaches Considered

1. **Chỉ tự động dọn khi rảnh (auto-reap)**
   - Sweep định kỳ đóng subprocess nếu không có hoạt động quá ngưỡng thời gian.
   - *Tradeoff:* Không lo quên tắt, nhưng khi muốn lấy lại RAM ngay lập tức vẫn phải chờ hết timeout; đặt timeout ngắn quá dễ gây trễ khi spawn lại.
2. **Chỉ nút tắt thủ công**
   - Thêm nút Stop trong popover System Metrics.
   - *Tradeoff:* Giải phóng RAM tức thì, nhưng quên bấm thì vẫn chiếm RAM.
3. **Kết hợp cả hai (Đã chọn)**
   - Xây chung một primitive `stop_idle_process` ở `agent-desk-core` rồi dùng cho cả auto-reap nền và nút tắt thủ công trong popover System Metrics.
   - *Tradeoff:* Chi phí tăng rất ít so với chỉ làm 1 trong 2 vì dùng chung lõi, đồng thời xử lý trọn vẹn cả hai tình huống.

## Design

### 1. Core (`crates/core`)

- **Expose PID của subprocess:**
  - `AcpTransport` / `AcpProcess` (`crates/core/src/acp/client.rs`): thêm `pub fn pid(&self) -> Option<u32>`.
  - `CodexClient` (`crates/core/src/codex/client.rs`): thêm `pub fn pid(&self) -> Option<u32>`.
- **Theo dõi trạng thái rảnh & đóng subprocess có thể khởi động lại:**
  - Trong `AcpManager` (`crates/core/src/acp/manager.rs`) và `CodexManager` (`crates/core/src/codex/manager.rs`):
    - Theo dõi `last_activity_at: Option<Instant>`, cập nhật khi spawn subprocess, khi bắt đầu/kết thúc turn, khi thêm/xử lý permission.
    - Điều kiện "idle" nghiêm ngặt (kiểm tra dưới lock):
      - `AcpManager`: `proc.is_some()`, `initializing_proc.is_none()`, `active_turns.is_empty()`, `pending_permissions.is_empty()`, `closing_sessions.is_empty()`, `startup_cancels.is_empty()`.
      - `CodexManager`: `proc.is_some()`, `active_turns.is_empty()`, `pending_permissions.is_empty()`.
    - Hàm `stop_idle_process(&self) -> Result<bool, CoreError>`:
      - Nếu manager đã `closed` / `shutting_down` hoặc chưa có `proc`: trả `Ok(false)`.
      - Nếu đang bận (vi phạm điều kiện idle ở trên): trả lỗi rõ ràng (để UI có thể báo lý do).
      - Nếu rảnh: take `proc`, clear các cache gắn với subprocess cũ (`loaded_sessions`, `session_models`, `session_model_catalogs`, `session_projects` bên ACP; `loaded_threads`/cache tương ứng bên Codex), **không** set `state.closed = true`, nhả lock rồi gọi `proc.close()`.
      - Turn tiếp theo sẽ tự thấy `state.proc.is_none()` và spawn subprocess mới bình thường.
    - Hàm `reap_idle_process(&self, max_idle: Duration) -> bool`:
      - Kiểm tra điều kiện idle + `last_activity_at.is_some_and(|t| t.elapsed() >= max_idle)`. Nếu thỏa thì đóng subprocess tương tự `stop_idle_process` và trả `true`.
    - Hàm `process_pid(&self) -> Option<u32>` trả PID của `proc` hiện tại (nếu có).
    - Hàm `is_process_idle(&self) -> bool` cho phép UI biết có thể dừng an toàn hay không.
- **Điều phối qua `AgentRuntime` (`crates/core/src/agent_runtime.rs`):**
  - `pub fn running_process_infos(&self) -> Vec<AgentProcessInfo>` (gồm `agent_type`, `pid`, `is_idle`).
  - `pub fn stop_idle_process_by_pid(&self, pid: u32) -> Result<bool, CoreError>`: tìm manager có `process_pid() == Some(pid)` và gọi `stop_idle_process()`.
  - `pub fn reap_idle_processes(&self, max_idle: Duration) -> usize`: gọi `reap_idle_process(max_idle)` trên toàn bộ ACP managers + Codex manager, trả số subprocess đã đóng.

### 2. Background Auto-Reap (`crates/server` hoặc `crates/app`)

- Chạy sweep định kỳ mỗi **60 giây** trên executor nền (tận dụng vòng đời hiện có của app/server, tự dừng sạch khi shutdown).
- Gọi `acp.reap_idle_processes(Duration::from_secs(15 * 60))`.
- Nếu có subprocess vừa được đóng, không cần hiển thị toast gây phiền; popover System Metrics sẽ tự cập nhật lại RAM ở lần lấy mẫu kế tiếp.

### 3. Manual Stop in System Metrics Popover (`crates/app`)

- Trong `crates/app/src/system_metrics_view.rs`:
  - Khi render từng dòng child subprocess trong popover, đối chiếu `proc_metric.pid` với danh sách `acp.running_process_infos()`.
  - Chỉ hiển thị nút **Stop** trên các dòng subprocess thuộc một agent manager (`pid` khớp trực tiếp).
  - Nếu agent đang rảnh (`is_idle == true`): nút **Stop** khả dụng; bấm vào sẽ chạy `acp.stop_idle_process_by_pid(pid)` trên background thread, sau đó trigger làm mới snapshot System Metrics và thông báo UI.
  - Nếu agent đang bận (`is_idle == false`): nút bị disable (hoặc hiển thị trạng thái bận) để tránh làm hỏng turn đang chạy.

## Decisions / Default Calls Made

- **Ngưỡng auto-reap mặc định:** 15 phút không hoạt động, quét mỗi 60 giây. *(Có thể chỉnh thành hằng số rõ ràng để dễ đưa ra Settings sau này nếu cần.)*
- **Chế độ nút Stop thủ công:** chỉ cho tắt an toàn khi agent đang rảnh; không hỗ trợ force-kill khi đang có turn chạy trong đợt này.
- **Vị trí đặt auto-reap loop:** tận dụng background sweep ở `crates/server/src/runtime.rs` (nơi đã quản lý các periodic loop và shutdown token) nếu có `AgentRuntime`, hoặc trong `crates/app` nếu cần bao phủ cả chế độ chạy không mở HTTP server. Builder kiểm tra và đặt ở một nơi duy nhất để không bị sweep trùng.

## Left to the Builder

- Cách cập nhật `last_activity_at` đầy đủ nhất trong `AcpManager` và `CodexManager` (bao gồm cả trường hợp turn lỗi/hủy).
- Tên chính xác và style hiển thị của nút **Stop** / trạng thái **Busy** trong `system_metrics_view.rs` sao cho khớp theme tokens hiện có.
- Viết unit test cho:
  - `AcpManager` & `CodexManager`: không reap khi bận, không reap khi chưa đủ timeout, reap khi idle đủ lâu, và spawn lại thành công ở turn kế tiếp sau khi `stop_idle_process`.
  - `AgentRuntime`: match đúng PID và chỉ dừng đúng manager sở hữu PID đó.
  - App state/view logic: chỉ bật nút Stop cho subprocess có PID khớp và đang rảnh.
