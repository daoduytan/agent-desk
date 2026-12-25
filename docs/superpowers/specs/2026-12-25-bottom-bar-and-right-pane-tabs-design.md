# Thiết kế: Bottom Status Bar toàn cục & Right Pane 2 tab (`Diff` / `Files`)

- **Ngày:** 2026-12-25
- **Trạng thái:** Chờ duyệt
- **Phạm vi:** `crates/app` (không thay đổi `crates/core` hay `crates/server`)

---

## 1. Mục tiêu & Lý do

Bổ sung một thanh **bottom status bar** toàn chiều ngang (~28px) ở đáy cửa sổ desktop `agent-desk`, lấy cảm hứng từ bố cục status bar gọn gàng, chuyên nghiệp của các công cụ dev native hiện đại.

Hiện tại, các thông tin và nút điều khiển đang nằm rải rác ở 3 nơi:
- **Top bar** (`crates/app/src/top_bar.rs`): nút `toggle_sidebar`, `context_usage_pill`, `Features`, `Tools`, `Settings`.
- **Sidebar footer** (`crates/app/src/sidebar_view.rs:2460`): trạng thái `node:port`, badge update, phím tắt, nút đổi theme (chỉ có icon).
- **Chat bottom bar** (`crates/app/src/chat_view.rs:2200`): tên project, nhánh git, `+add -del`, nút `Auto approve`, nút `Diff`, nút `Files`.

Việc gom thành **một thanh đáy duy nhất** và hợp nhất `Diff` / `Files` thành **2 tab trong `right_pane`** giúp:
1. Header gọn và sạch hơn (ẩn nút `toggle_sidebar` và `context_usage_pill` khỏi top bar).
2. Mọi trạng thái quan trọng (git diff stats, session cần chú ý, auto-approve, context usage, theme, version) luôn nằm cùng một tầm mắt ở đáy cửa sổ.
3. Mở/chuyển `Diff` và `Files` từ cùng một nút đóng/mở sidebar phải với 2 tab rõ ràng, thay vì 2 nút/panel rời rạc.

---

## 2. Goals, Non-goals & Anti-goals

### Goals
- Một thanh bottom bar toàn chiều ngang (`crates/app/src/bottom_bar.rs`) gắn ở đáy `root` trong `view.rs`.
- **Nhóm trái:**
  - Nút `toggle_sidebar` (ẩn nút này khỏi `top_bar.rs`).
  - Tên project / chấm trạng thái + nhánh git + thống kê `+add -del` của session đang mở (ẩn hoặc gọn lại khi không có session hoặc đang ở tool screen).
- **Nhóm giữa:**
  - Badge `▲ N need you` dùng dữ liệu từ `inbox_state::collect_needs_approval_items(&self.state)` (click sẽ chuyển/focus về khu vực `Needs approval` hoặc chọn item đầu tiên).
  - Nút `Auto approve` cho session đang mở (tái sử dụng `toggle_auto_approve` và trạng thái kế thừa từ project/global).
- **Nhóm phải:**
  - `context usage %` (di chuyển từ `top_bar.rs`, giữ tooltip chi tiết từ `format_context_usage_breakdown`).
  - Theme hiện tại (icon + tên mode `Dark` / `Light`, click để đổi mode).
  - Phiên bản app `v{CARGO_PKG_VERSION}` (kèm chấm báo nếu `update_state.should_show_sidebar_badge()`).
  - Nút đóng/mở sidebar phải (`PanelRight` / `PanelRightClose`) để bật/tắt `right_pane` (`Diff` / `Files`).
- **Sidebar phải (`right_pane`):**
  - Thêm thanh tab `Diff | Files` ở đầu `right_pane` hiện có trong `chat_view.rs:1613`.
  - Tái sử dụng nguyên `render_diff_body`, `render_markdown_panel` và thanh kéo `chat-diff-split-resizer` (`diff_split_pct`).
  - Ghi nhớ tab gần nhất khi đóng rồi mở lại từ nút ở bottom bar.
- Dọn các control trùng lặp ở `top_bar.rs`, `sidebar_view.rs` (`render_sidebar_footer`) và `chat_view.rs` (`render_chat_bottom_bar`).

### Non-goals
- Không bổ sung terminal tích hợp (`Terminals`).
- Không đo RAM thực tế của tiến trình.
- Không tách `right_pane` lên thành Cột 4 độc lập ở cấp `ShellLayout` (đã chọn Phương án A).
- Không sửa `crates/core`, `crates/server`, hoặc `web/`.

### Anti-goals
- Không để lặp nút `toggle_sidebar`, `context_usage_pill`, `Auto approve`, hay theme toggle ở cả top bar / sidebar footer lẫn bottom bar.
- Không phá vỡ hành vi phím tắt (`ToggleSidebar`, `ToggleTheme`, `OpenSettings`, `OpenShortcutsHelp`) hoặc chế độ `ChatViewMode::Diff` full-pane hiện tại.
- Không nhét logic tính toán vào `Render`; giữ model thuần tách riêng để unit test chạy nhanh không cần GPU.

---

## 3. Ràng buộc

- Tuân thủ kiến trúc `AGENTS.md`: pure state/model tách khỏi `gpui::Render`, không kéo dependency mới.
- Rust Edition 2024, xử lý an toàn (`saturating_*`), không `unwrap()` trong code sản phẩm.
- Đảm bảo cửa sổ vẫn hoạt động tốt ở chiều rộng tối thiểu (`WINDOW_MIN_WIDTH = 880.0`): các phần tử không được tràn hoặc đè nhau (dùng `truncate()` / `flex_shrink_0()` hợp lý).

---

## 4. Các phương án đã cân nhắc (Approaches)

### Phương án A — 1 thanh bottom bar toàn cục + tab `Diff | Files` trong `right_pane` hiện có *(Đã chọn)*
- Tạo `crates/app/src/bottom_bar.rs` gắn ở đáy `root` (`view.rs`).
- Tái sử dụng `right_pane` sẵn có trong `chat_view.rs:1613`, thêm thanh tab `Diff | Files`.
- **Ưu điểm:** Phạm vi gọn, tận dụng tối đa `render_diff_body`, `render_markdown_panel`, và kéo resize `diff_split_pct` sẵn có; rủi ro hồi quy thấp.
- **Nhược điểm:** Sidebar phải chỉ hiện trong khung chat chính (chưa hiện trên tool screens full-width hay split chat nhiều khung).

### Phương án B — Nâng Right Sidebar thành Cột 4 độc lập ở cấp `root` (`ShellLayout`)
- Thêm `right_sidebar_width`, `right_sidebar_open` vào `ShellLayout` (lưu `state.db`) và render ở cấp `view.rs`.
- **Ưu điểm:** Độc lập với chat, có thể mở trên nhiều chế độ hơn.
- **Nhược điểm:** Đụng rộng vào `shell_layout.rs`, `view.rs`, `chat_view.rs`, `split_layout.rs` và migration layout; vượt quá nhu cầu hiện tại.

**Lý do chọn A:** Đạt đầy đủ UX bottom bar và sidebar phải 2 tab `Diff | Files` với chi phí thay đổi nhỏ nhất, an toàn nhất.

---

## 5. Thiết kế chi tiết

### 5.1. Module mới: `crates/app/src/bottom_bar.rs`
Theo đúng mẫu `top_bar.rs`:
- **Pure model (`BottomBarModel` / `BottomBarInput`):**
  - `sidebar_collapsed: bool`
  - `project_label: Option<String>`, `branch_label: Option<String>`, `diff_stats: Option<(usize, usize)>`
  - `need_you_count: usize`
  - `auto_approve: Option<AutoApproveChipModel>` (direct / inherited / off / pending)
  - `context_usage: Option<SessionContextUsage>`
  - `theme_mode: ThemeMode` (`"Dark"` / `"Light"`)
  - `app_version: &'static str` (`env!("CARGO_PKG_VERSION")`)
  - `update_available: bool`
  - `right_pane_open: bool`, `right_pane_available: bool`
  - Hàm helper thuần: `format_need_you_label(count: usize) -> String`, `theme_mode_label(mode: ThemeMode) -> &'static str`, `build_bottom_bar_model(...)`.
- **Layout GPUI (`render_bottom_bar`):**
  - Chiều cao `28.0px`, `border_t_1()`, `bg(p.bg_deep)`, `border_color(p.border_hairline)`, `flex_row`, `justify_between`, `items_center`.
  - **Left:** `toggle_sidebar_btn` | divider | project dot + name | git icon + branch | `+N` (`p.diff_add_ink`) `-M` (`p.diff_del_ink`).
  - **Center:** `▲ N need you` button (màu `p.accent_amber_ink` khi `N > 0`, ẩn khi `N == 0`) | `Auto approve` chip cho session hiện tại.
  - **Right:** `context_usage` pill | theme button (`icon + Dark/Light`) | version label (`vX.Y.Z` + chấm update nếu có; click mở `SettingsTab::General`) | `right_pane` toggle button (`PanelRight` / `PanelRightClose`, disabled/ẩn khi không có session hoặc đang ở tool screen).

### 5.2. Hợp nhất Right Pane 2 tab (`Diff` / `Files`)
- Thêm enum thuần `RightPaneTab { Diff, Files }` (mặc định `Diff`) trong state (ví dụ `shell_layout.rs` hoặc `state.rs`).
- Khi `right_pane` mở:
  - Render thanh tab gọn ở đầu `right_pane`: tab `Diff` (kèm số file thay đổi nếu có), tab `Files` (kèm chấm báo nếu `has_dirty_or_comments_for_session`), và nút đóng `×`.
  - Tab `Diff`: hiển thị `render_diff_split_header` (hoặc gọn lại để không lặp nút đóng) + `render_diff_body`.
  - Tab `Files`: hiển thị `render_markdown_panel`.
- Nút toggle sidebar phải ở bottom bar:
  - Nếu đang đóng → mở `right_pane` ở tab gần nhất (`Diff` hoặc `Files`).
  - Nếu đang mở → đóng cả `Diff` split / `markdown_panel`.
- Chuyển tab giữa `Diff` và `Files` sẽ tự đồng bộ cờ `ChatViewMode` / `markdown_panel` tương ứng mà không làm mất draft/comment chưa lưu trong `markdown_panel`.

### 5.3. Dọn trùng lặp ở các thanh hiện có
- **`top_bar.rs`:** Bỏ `toggle_sidebar_btn` và `context_usage_pill` (giữ `Features`, `Tools`, `Settings` và vùng kéo cửa sổ `WindowControlArea::Drag`).
- **`sidebar_view.rs`:** Loại bỏ `render_sidebar_footer` hoặc chỉ giữ lại `node:port` khi cần (quyết định builder: mặc định bỏ `render_sidebar_footer` để tránh 2 thanh footer chồng nhau ở cột trái; thông tin `node:port` vẫn truy cập qua `Settings → Remote Access`).
- **`chat_view.rs`:** Bỏ `render_chat_bottom_bar` vì toàn bộ nội dung (`project`, `branch`, `+add -del`, `Auto approve`, `Diff`, `Files`) đã được chuyển sang bottom bar toàn cục và tab header của `right_pane`.

### 5.4. Hành vi click
- **`toggle_sidebar`:** gọi `this.toggle_sidebar(cx)`.
- **`project / branch / +add -del`:** mở/chuyển sang tab `Diff` ở `right_pane` (nếu có session & git diff).
- **`need you`:** mở/focus inbox ở mục `Needs approval` (hoặc chọn item chờ duyệt đầu tiên từ `collect_needs_approval_items`).
- **`Auto approve`:** gọi `this.toggle_auto_approve(AutoApproveScope::Session, ...)`.
- **`theme`:** gọi `this.toggle_theme_mode(cx)`.
- **`version`:** gọi `this.open_settings_modal(SettingsTab::General, window, cx)`.
- **`right_pane toggle`:** gọi `this.toggle_right_pane(cx)`.

---

## 6. Quyết định để lại cho bước triển khai (Builder's calls)

- **Chiều cao bottom bar:** `28px` (khớp `chat_bottom_bar` cũ, gọn giống ảnh mẫu).
- **Xử lý khi không có session hoặc đang ở tool screen:** vẫn giữ `toggle_sidebar`, `need you`, `theme`, `version`; tự ẩn nhóm `project/branch/+add -del`, `Auto approve`, `context usage`, và `right_pane toggle`.
- **Hiển thị `node:port` & phím tắt:** giữ `Shortcuts` trong menu Settings / `⌘/` (`OpenShortcutsHelp`) và `node:port` trong `Settings → Remote Access` để bottom bar thoáng đúng yêu cầu người dùng.
- **Vị trí thanh tab `Diff | Files`:** gộp gọn vào 1 dòng header cao ~30px của `right_pane`, tránh chồng 2 dòng header.
