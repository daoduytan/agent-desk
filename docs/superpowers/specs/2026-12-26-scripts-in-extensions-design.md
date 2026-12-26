# Design: Thêm tab Scripts vào màn Extensions

**Ngày:** 2026-12-26  
**Phạm vi:** Thay đổi nhỏ trong `crates/app` (không đụng `crates/core` hay `crates/server`)

## 1. Mục tiêu & Lý do

Hiện tại **Scripts (0-token)** chỉ có popup `ActiveModal::Scripts` mở từ Spotlight hoặc picker `/` trong khung chat, gây bất tiện khi muốn duyệt lại, lọc, tìm kiếm, tạo/sửa hoặc xoá nhiều script. Trong khi đó, màn **Extensions** đã có sẵn bố cục toàn khung kèm thanh lọc `All / Global / Project`, ô tìm kiếm và xác nhận xoá 2 bước.

Thêm tab **`Scripts`** vào **Extensions** để quản lý toàn bộ script trên mọi project, đồng thời giữ nguyên popup gọn cho luồng chạy nhanh và gửi lỗi cho agent ngay trong khung chat.

## 2. Goals / Non-goals / Anti-goals

- **Goals:**
  - Có tab `Scripts (N)` ngay cạnh `Subagents`, `Skills`, `MCP` trong `Extensions`.
  - Liệt kê toàn bộ script của mọi project, lọc theo `scope_filter` (`All / Global / Project(ws)`) và `search_query` sẵn có của `ExtensionsUiState`.
  - Hỗ trợ đầy đủ tạo / sửa / xoá (xác nhận 2 bước inline như các tab khác) và chạy thử + xem output ngay trong tab.
  - Giữ nguyên popup `ActiveModal::Scripts` cho luồng chạy nhanh từ Spotlight (`OpenScripts`) và picker `/` trong khung chat (giữ nút gửi lỗi cho agent sửa vào `self.composer`).
  - Thêm action Spotlight `OpenExtensionsScripts` để mở thẳng tab `Extensions → Scripts`.
- **Non-goals:**
  - Không đưa `Scripts` vào `ExtensionManager`, `ExtensionsSnapshot`, hay `ExtensionsSummary` ở `crates/core`.
  - Không thêm đồng bộ CLI hay model binding cho `Scripts`.
  - Không thay đổi định dạng lưu trữ `script_definitions` trong `state.db` hay bổ sung API server/PWA.
- **Anti-goals:**
  - Làm mất hoặc gián đoạn luồng "chạy nhanh từ chat → fail → 1 click gửi lỗi cho agent".
  - Nhân đôi logic CRUD/run giữa popup `Scripts` và tab `Extensions → Scripts`.

## 3. Ràng buộc

- Giữ đúng ranh giới kiến trúc trong `AGENTS.md`: chỉ thay đổi trong `crates/app`.
- Tách logic lọc/trạng thái thuần (`ScriptsState`, `ExtensionsUiState`) khỏi GPUI `Render` để unit test không cần GPU.
- Dùng lại `self.settings_store`, `agent_desk_core::scripts::{list_scripts, upsert_script, delete_script, run_script}` và các input hiện có (`script_name_input`, `script_command_input`, `script_timeout_input`).

## 4. Approaches đã cân nhắc

- **Cách A *(Đã chọn)* — Thêm tab `Scripts` vào `Extensions`, giữ `ScriptsState` & `settings_store` như cũ:**
  - Thay đổi gọn trong `crates/app`, tái sử dụng trực tiếp bố cục/bộ lọc/search của `Extensions` và toàn bộ logic script sẵn có.
  - Đánh đổi: chưa dùng chung pipeline dữ liệu với `ExtensionManager` (hiện chưa cần vì Scripts không đồng bộ CLI hay PWA).
- **Cách B — Đưa `Scripts` vào hẳn `ExtensionManager` (`crates/core/src/extensions/`):**
  - Đồng nhất một nguồn dữ liệu nếu sau này mở rộng ra server/PWA, nhưng hiện tại thừa độ phức tạp (YAGNI) và phải chạm cả `crates/core`/`crates/server`.
- **Cách C — Tách một màn `Scripts` riêng ngoài `Extensions`:**
  - Tách bạch khái niệm CLI-synced vs local shell script, nhưng tốn thêm entry điều hướng và phải dựng lại header/filter/search mà `Extensions` đã có.

## 5. Thiết kế chi tiết

1. **State thuần (`crates/app/src/extensions_state.rs`, `crates/app/src/scripts_state.rs`):**
   - Thêm `ExtensionsTab::Scripts` và `PendingExtensionDelete::Script(String)`.
   - Thêm hàm lọc thuần cho script theo `ExtensionsScopeFilter` (`All / Global / Project(ws)`) và `search_query` (match theo `name`, `description`, `command`, `workspace_path`), tách biệt khỏi `visible_scripts(&ws)` của popup (popup vẫn giữ hành vi chỉ hiện `Global + workspace đang mở`).
   - Khi lọc theo `Project(ws)`, tạo script mới sẽ mặc định scope là project đó; ngược lại mặc định `Global`.
2. **Giao diện tab `Extensions → Scripts` (`crates/app/src/extensions_view.rs`, `crates/app/src/scripts_view.rs`):**
   - Tab bar hiển thị `Scripts (N)` với `N` là số lượng script đang khớp scope/tổng (đồng bộ theo convention đếm hiện có của `Extensions`).
   - Khi mở `Extensions` hoặc bấm nút Rescan/Refresh, gọi `self.reload_scripts_from_store()` để số lượng và danh sách luôn mới.
   - Nút `+ New Script` ở header action bar của tab `Scripts` mở form tạo/sửa tái sử dụng `ScriptFormState` và các input `script_name_input`, `script_command_input`, `script_timeout_input` sẵn có.
   - Mỗi dòng script hiển thị: tên, badge `Global` hoặc tên project/path, lệnh shell, timeout, nút `Chạy` (hiển thị trạng thái chạy + panel output gần nhất khi có kết quả), `Sửa`, và `Xoá` (2 bước inline qua `pending_delete`).
3. **Spotlight & Popup nhanh (`crates/app/src/view.rs`):**
   - Giữ nguyên `SpotlightActionKind::OpenScripts` và `PromptMentionSelectionEffect::RunScript` mở `ActiveModal::Scripts` như hiện tại.
   - Thêm `SpotlightActionKind::OpenExtensionsScripts` gọi `self.open_extensions_view(ExtensionsTab::Scripts, false, cx)`.
   - Bổ sung một lối vào nhỏ (tuỳ chọn cho builder) trong popup để nhảy nhanh sang màn quản lý `Extensions → Scripts` khi cần.

## 6. Phần giao cho người triển khai (builder)

- Tinh chỉnh spacing/màu sắc card script và panel output trong tab `Extensions → Scripts` cho khớp các tab `Subagents / Skills / MCP`.
- Quyết định giữ form tạo/sửa script dạng inline ở đầu tab hay modal overlay dùng chung với popup `Scripts`, miễn tái sử dụng cùng handler và `ScriptFormState`.
- Quyết định có đặt thêm link nhỏ "Quản lý trong Extensions" trong header của popup `ActiveModal::Scripts` hay không.
