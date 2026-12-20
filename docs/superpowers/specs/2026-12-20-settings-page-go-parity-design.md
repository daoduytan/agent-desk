# Thiết kế: Cập nhật trang Settings Desktop theo giao diện & cấu trúc Go (`agent-manager`)

**Ngày:** 2026-12-20  
**Tham chiếu:** `../agent-manager/web/src/screens/SettingsScreen.tsx` và các panel con (`DevicePanel`, `CodingAgentsPanel`, `PushPanel`, `VoiceSettingsPanel`, `GitIntegrationPanel`, `ShortcutsSettingsPanel`).

## 1. Mục tiêu

Nâng cấp modal `ActiveModal::Settings` trong `agent-desk-app` từ modal 3 tab ngang (720px) thành giao diện **2 cột theo đúng cấu trúc và phong cách của bản Go**:

- Top bar có tiêu đề `Settings`, badge host node online/offline và nút đóng `×`.
- Cột trái (`224px`) gom nhóm điều hướng theo 3 nhóm (`Workspace`, `Alerts & Input`, `Integrations`), có icon Lucide, badge số lượng và chấm trạng thái.
- Cột phải có header (`title` + `description` + đường kẻ mảnh) và các thẻ `settings-card` phẳng đồng nhất theo `ThemeTokens`.
- Tái sử dụng toàn bộ state & handler sẵn có trong `agent-desk-app` (`theme`, `keep_awake`, `auto_approve`, `default_workspace_dir`, `editors`, `models_catalog`, `voice`, `gitforge`, `shortcuts`, `remote_access`, `tunnel_state`, `hooks_status`).
- Giữ nguyên các modal riêng (`VoiceSettings`, `GitForgeAccounts`, `Shortcuts`, `ProjectManager`) để không làm gãy bất kỳ entry point nào khác.

## 2. Cấu trúc các tab (`SettingsTab`)

| Nhóm | Tab | Icon | Nội dung chính |
| --- | --- | --- | --- |
| Workspace | `General` | `sliders` | Appearance (Dark/Light + 8 color schemes), Approvals (Remote Intercept status + Auto-Approve global & per-project), Workspace & Projects (Default workspace dir inline edit + Default local editor + Refresh), System (Keep Awake + host info) |
| Workspace | `Coding Agents` | `terminal` | Danh sách 6 agent tích hợp (`Antigravity`, `OpenCode`, `Codex`, `Cline`, `Grok Build`, `Devin`) kèm logo, số model từ `models_catalog`, nút Refresh models, và ghi chú trung thực rằng trình cài CLI/quota chưa được port |
| Alerts & Input | `Notifications` | `bell` | Trạng thái Web Push / VAPID của embedded server và nút mở nhanh `Remote Access & QR` |
| Alerts & Input | `Voice` | `mic` | Toàn bộ cài đặt TTS (macOS `say`: ngôn ngữ, auto-speak, mức độ tóm tắt, phạm vi, danh sách giọng, tốc độ, nghe thử/dừng) và các tùy chọn STT lưu sẵn cho 5D-2 |
| Integrations | `Git Integration` | `git-pull-request` | Tài khoản GitHub/GitLab (thêm/xóa, form mở rộng) và Watched repos (tìm repo, theo dõi, bật/tắt Push, gỡ) |
| Integrations | `Keyboard Shortcuts` | `command` | Danh sách phím tắt theo nhóm, ghi phím mới, xử lý xung đột, khôi phục từng phím hoặc toàn bộ mặc định |
| Integrations | `Remote Access & QR` | `smartphone` | Endpoint pills, QR code, Copy link, nhúng PIN, cảnh báo tunnel không PIN, ngrok HTTPS tunnel & auto-start |
| Integrations | `Server & Hooks` | `server` | PIN / Access Token, Machine Name, Listen Port, Allowed workspace roots, Antigravity Hooks (`~/.gemini/config/hooks.json`) |

## 3. Bảo toàn hành vi & kiểm thử

- `SettingsTab::default()` là `SettingsTab::General`.
- `SettingsTab::RemoteAccess` và `SettingsTab::Server` giữ nguyên tên variant để các lời gọi `open_settings_modal(SettingsTab::RemoteAccess, ...)` hoạt động nguyên vẹn.
- Mọi helper thuần cho metadata tab (`group()`, `label()`, `title()`, `description()`, `icon()`), chỉnh sửa inline `default_workspace_dir`, và `show_add_git_account` được viết unit test trong `remote_access_state.rs`.
- Cho phép `gf_account_*`, `gf_remote_query_input`, `pm_default_ws_input` cập nhật draft khi `ActiveModal::Settings` đang mở.
- Cho phép ghi phím tắt (`handle_shortcuts_recording_key`) hoạt động cả khi `ActiveModal::Settings` đang mở ở tab `Shortcuts`.
- Thêm 3 icon Lucide từ Go `Icon.tsx`: `mic.svg`, `rotate-ccw.svg`, `volume-2.svg`.
