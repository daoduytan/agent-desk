# Kế hoạch triển khai: Trang Settings Desktop theo Go (`agent-manager`)

1. **Assets icon:** Thêm `mic.svg`, `rotate-ccw.svg`, `volume-2.svg` vào `crates/app/assets/icons/` và đăng ký trong `crates/app/src/icons.rs`.
2. **State thuần + TDD (`crates/app/src/remote_access_state.rs`):**
   - Viết unit test trước (RED) cho `SettingsNavGroup`, `SettingsTab::ALL`, metadata (`group`, `label`, `title`, `description`, `icon`), và state UI inline (`editing_workspace_dir`, `show_add_git_account`).
   - Cập nhật `SettingsTab` & `RemoteAccessModalState` tối thiểu để test pass (GREEN).
3. **Giao diện 2 cột (`crates/app/src/remote_access_view.rs`):**
   - Dựng shell Settings mới: topbar (Settings + host node badge + close button), sidebar trái `224px` nhóm 3 section với badge/dot động, vùng nội dung phải cuộn với pane header và `settings-card` chuẩn Go.
   - Dựng 8 tab: `General`, `Coding Agents`, `Notifications`, `Voice`, `Git Integration`, `Keyboard Shortcuts`, `Remote Access & QR`, `Server & Hooks`.
   - Làm mới live data trong `open_settings_modal` (`default_workspace_dir`, `editors`, `gitforge`, `voice` voices).
4. **Kết nối observer & phím tắt (`crates/app/src/view.rs`, `crates/app/src/desktop_ux_view.rs`):**
   - Cho phép observer của `pm_default_ws_input` và `gf_*` hoạt động khi `ActiveModal::Settings` đang mở.
   - Cho phép `handle_shortcuts_recording_key` chạy khi ở tab `SettingsTab::Shortcuts`.
   - Đóng form/nhạy cảm khi đóng Settings modal hoặc rời tab.
5. **Kiểm tra đầy đủ:**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `cargo build --bin agent-desk`
