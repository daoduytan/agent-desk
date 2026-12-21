# Sidebar menu items — Go parity (Design)

**Ngày:** 2026-12-20
**Phạm vi:** `crates/app/src/sidebar_view.rs`, `crates/app/src/state.rs`, `crates/app/src/view.rs` (chỉ phần khởi tạo state). Không sửa `../agent-manager`, `crates/core`, `crates/server`, `web/`.

## Bối cảnh

Sidebar GPUI đang hiển thị sub-header **“Groups”** và dòng **“No groups”** dưới dự án đang chọn. Đây là hành vi cũ của bản Rust được giữ lại trong spec UI Part 1 (§4.6.4/§4.6.6), khác bản Go (`../agent-manager/web/src/components/DesktopSidebar.tsx`). Người dùng yêu cầu bỏ chữ “Groups” và làm các menu item sidebar theo đúng bản Go.

## Phương án

1. **Chỉ bỏ chữ “Groups”/“No groups”** — nhanh nhưng còn lệch Go ở cơ chế mở/đóng nhóm và các item khác.
2. **Chỉ khu vực Groups theo Go** — bỏ sub-header, thêm chevron mở/đóng, group row như Go.
3. **Toàn bộ menu item sidebar theo Go *(đã chọn)*** — gồm phương án 2 cộng các khác biệt menu item còn lại (counts, Labels, project status dot, empty projects, Extensions/Workflows). Chọn vì yêu cầu nói “phần menu item sidebar làm theo như bên Go”.

## Thiết kế

### 1. Projects & Groups (theo `DesktopSidebar.tsx`)

- Bỏ hoàn toàn sub-header `Groups` và dòng `No groups`.
- Mỗi project có nhóm: hiện nút chevron (`chevron_right` khi đóng, `chevron_down` khi mở) ở gutter trái của project row; click chevron chỉ toggle mở/đóng (không chọn project).
- Trạng thái mở/đóng lưu theo key giống Go: `project.id` nếu có, ngược lại tên project đã trim. Persist vào `state.db` bucket `setting`, key `desktop_expanded_projects_v1`, JSON `{"schema":1,"keys":[...]}`; dữ liệu hỏng/schema lạ → rỗng, bỏ qua key rỗng, không panic.
- Chỉ render group list khi project có nhóm **và** đang mở. Chọn group từ Spotlight tự mở project tương ứng.
- Group list: thụt lề `ml(16) pl(8)` + viền trái `border_hairline`, không có heading.
- Group row: không có dot đầu (khác bản cũ); trailing gồm status dot (vàng `accent_amber` nếu có session waiting, xanh `status_positive` nếu có running), count, nút `…` (hover-reveal) mở Group Manager của project. Count = số thread gốc thuộc nhóm (giữ `group_usage_counts`); status xét cả session con trong thread như `getGroupThreadStats`.
- Khi danh sách project rỗng: dòng `No projects yet` + nút dashed `Add project` mở Project Manager (tab ImportLocal).

### 2. Project row & status dots

- Trailing theo thứ tự Go: shield Auto-Approve (nếu bật) → status dot (vàng nếu project có session waiting, xanh nếu running) → count (luôn hiện, kể cả 0) → nút `…`.
- `…` vẫn hover-reveal và giữ menu popover hiện tại.

### 3. Các menu item khác

- `Running sessions` / `Recently finished`: luôn hiện count kể cả `0`; chỉ dùng dot + count khi có running/waiting hoặc có unread finished (giống Go).
- `Workflows`: chỉ hiện trailing khi có checkpoint chờ hoặc có run active: dot vàng khi chờ + count; không còn dot xanh khi chỉ có run active; trạng thái offline giữ dot muted (đặc thù Rust). Count vẫn ẩn khi 0 như hiện tại. 
- `Extensions`: bỏ dot badge (Go không có).
- `Labels`: ẩn toàn bộ section khi chưa có nhãn; header action là `Clear` khi đang lọc nhãn (bỏ `Manage` khỏi sidebar — vẫn vào được Label Manager qua popover Labels ở chat header). Collapsed meta hiển thị số lượng (1 nếu đang lọc, ngược lại tổng số nhãn).
- `Status` collapsed meta hiển thị số filter đang bật (`1`) thay vì tên lifecycle.

### 4. Hover menu `…` trên project/group row (cập nhật 2026-12-21)

- Nút `…` không nằm trong luồng layout của trailing: đặt absolute `right: 5px`, kích thước 22×22, canh giữa theo chiều dọc của row (Go `.btn-sidebar-project-menu`), nên badge count/status dot không còn bị đẩy lùi bởi một khoảng padding bên phải.
- Mặc định nút `…` ẩn (`opacity 0`); khi hover row hoặc menu đang mở thì nút hiện.
- Đồng thời khi hover row hoặc menu đang mở, toàn bộ trailing badge (shield Auto-Approve, status dot, count) ẩn đi (`opacity 0`), giống `.sidebar-project-item:hover .sidebar-row-trailing { opacity: 0 }` của Go.
- Áp dụng cho cả project row và group row trong cây nhóm.

## Kiểm thử

- Unit test cho load/save expanded project keys (round-trip, sanitize, corrupt/schema lạ).
- Unit test cho `project_expand_key`, `group_row_stats`, `project_row_statuses`.
- Giữ xanh toàn bộ test hiện có + các cổng `fmt`, `clippy`, `test --workspace`, `build --bin agent-desk`.
