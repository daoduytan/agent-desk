# Thiết kế: Wave 3 — Nâng cấp tương tác UX đồng bộ Go (`agent-manager`)

**Ngày:** 2026-12-20  
**Nhánh:** `fix/ui-polish-go-parity`  
**Tham chiếu (chỉ đọc):** `../agent-manager/web/src/components/chat/{ToolGroup,BranchDivider,SessionChatPane,DiffPanel,chatStreamHelpers}.tsx`, `../agent-manager/web/src/components/ScrollToBottomButton.tsx`, `../agent-manager/web/src/components/MarkdownTextarea.tsx`, `../agent-manager/web/src/lib/markdownInput.ts`, `../agent-manager/web/src/components/spotlight/{SpotlightModal,SpotlightDetailPane}.tsx`, `../agent-manager/web/src/lib/spotlightActions.ts`.

---

## 1. Phạm vi & Ranh giới

- Chỉ chỉnh sửa trong `crates/app/src/` và tài liệu này; không thêm dependency mới, không sửa `crates/core`, `crates/server`, `web/`, `Cargo.toml`, `Cargo.lock`, hay `../agent-manager`.
- Không đụng các tệp Settings đang làm song song (`icons.rs`, `remote_access_state.rs`, `remote_access_view.rs`, `assets/icons/{mic,rotate-ccw,volume-2}.svg`, `docs/superpowers/{specs,plans}/2026-12-20-settings-page-go-parity*.md`). Settings hợp nhất nằm ngoài Wave 3.
- Chỉ dùng các biến thể `IconName` hiện có (ví dụ `IconName::ChevronDown` cho nút ScrollToBottom).
- Tách toàn bộ logic tính toán/trạng thái vào struct/hàm Rust thuần để unit test không cần GPU.

---

## 2. Năm hạng mục Wave 3

### 3A. Collapsible `ToolGroup` & inline `BranchDivider`
- **`crates/app/src/state.rs`:**
  - Mở rộng `ChatRow` với `BranchDivider` và `ToolGroup { message_indices: Vec<usize> }`.
  - Helper thuần `is_tool_only_message(&ChatMessage) -> bool` (đồng bộ `isToolOnlyStep` bên Go): `role == "tool"`, hoặc `role == "assistant"` không có `attachments`/`thinking` và nội dung rỗng hoặc bắt đầu bằng tiền tố tool kèm `tool_name`.
  - Helper thuần `tool_group_summary_badges(messages, indices) -> Vec<(String, usize)>` (giữ thứ tự xuất hiện, tối đa 4 badge, `tool_name` rỗng → `"thinking"`).
  - `WorkspaceState::build_chat_rows` gom các message tool-only liên tiếp thành `ChatRow::ToolGroup` và chèn `ChatRow::BranchDivider` tại ranh giới `is_branch_context` (hoặc đầu danh sách khi `branch_origin` có mặt, không có `is_branch_context` và `hidden_older == 0`).
  - Thêm `expanded_tool_groups: HashSet<String>` với `toggle_tool_group` và `is_tool_group_expanded`.
- **`crates/app/src/view.rs`:**
  - Thêm `handle_toggle_tool_group` splice 1 row trên `chat_list`.
  - Cập nhật `handle_load_more_messages` kiểm tra row đầu sau `LoadMore` còn khớp với `next_rows` sau dịch chuyển trước khi splice; nếu lệch (gộp `ToolGroup` qua ranh giới hoặc dịch `BranchDivider`) thì fallback `chat_list.reset(new_len)`.
- **`crates/app/src/chat_view.rs`:**
  - Helper thuần `expandable_tool_output(msg, formatted_label) -> Option<String>`.
  - Render `render_tool_group_row` (header thu gọn/mở rộng kèm tối đa 4 badge, từng step có tùy chọn `Quote` và hộp output `Menlo` cuộn ngang stateful) và `render_branch_divider_row` (pill `"Branched from"` giữa 2 đường kẻ ngang, click mở session gốc nếu còn tồn tại).
  - `branch_banner` phía trên chỉ hiển thị khi `chat_rows.is_empty()` để không trùng lặp với `BranchDivider`.

### 3B. Nút nổi `ScrollToBottom`
- **`crates/app/src/chat_view.rs`:**
  - Hằng `SCROLL_TO_BOTTOM_THRESHOLD_PX = 120.0` và hàm thuần `should_show_scroll_to_bottom(max_scroll_y, scroll_y, threshold_px) -> bool` (ẩn khi danh sách ngắn `<= 24px` hoặc khoảng cách tới đáy `< threshold_px`).
  - Nút tròn `34×34` (`chat-scroll-to-bottom-btn`, `IconName::ChevronDown`) đặt trực tiếp bằng `.absolute().bottom(px(14.0)).left(relative(0.5)).ml(px(-17.0))` để chỉ vùng nút bắt hit-test.
  - Click gọi `chat_list.scroll_to(ListOffset { item_ix: chat_rows.len(), offset_in_item: px(0.0) })` và `cx.notify()`.
  - `render_chat_toc_rail` gọi `cx.notify()` sau `scroll_to_reveal_item` để cập nhật nút ngay lập tức.

### 3C. Khung Diff chia phải có thể kéo giãn
- **`crates/app/src/shell_layout.rs`:**
  - Hằng `DIFF_SPLIT_DEFAULT_PCT = 46.0`, `DIFF_SPLIT_MIN_PCT = 28.0`, `DIFF_SPLIT_MAX_PCT = 72.0`, `DIFF_SPLIT_MIN_CONTAINER_WIDTH = 760.0`.
  - Thêm `diff_split_pct: f32` vào `ShellLayout` và JSON persistence (`#[serde(default)]` giữ mặc định `46.0` cho JSON cũ).
  - Thêm `clamp_diff_split_pct`, `diff_split_widths`, `DiffSplitDrag`, `compute_diff_split_drag_pct`.
- **`crates/app/src/view.rs` & `crates/app/src/desktop_ux_view.rs`:**
  - Thêm `diff_split_drag: Option<DiffSplitDrag>`, xử lý trong `on_root_mouse_move` / `on_root_mouse_up` và lưu lại qua `persist_shell_layout()`.
  - Truyền `available_width: f32` vào `render_chat`.
- **`crates/app/src/chat_view.rs`:**
  - Thêm `render_diff_split_header` (`IconName::FileDiff`, `"Git Diff"`, số file, nút Refresh và Close).
  - Khi `is_diff_mode` và container `>= 760px`: dựng Chat đầy đủ bên trái + resizer 6px (double-click reset về `46%`) + Diff bên phải. Khi hẹp hơn `760px`: giữ Diff 1 cột kèm header Refresh/Close.

### 3D. Soạn thảo Markdown & Preview trong Composer
- **`crates/app/src/composer.rs`:**
  - Mở rộng vùng chọn UTF-8 an toàn (`extend_selection_left/right/home/end`) cùng `Shift+Arrow` / `Cmd+Shift+Arrow` / `Shift+Home/End`.
  - Các hàm thuần từ Go `markdownInput.ts`: `is_inside_unclosed_code_fence`, `apply_markdown_newline`, `apply_markdown_indent`, `apply_markdown_shortcut` (`Bold`, `Italic`, `Code`), `apply_markdown_paste_url`.
  - Cờ `markdown_editing` và callback `on_tab` trên `ComposerView`. Giữ `Cmd+B` truyền ra `ToggleSidebar` khi không bôi đen text; chỉ áp Bold với `Cmd+B` khi có vùng chọn và luôn hỗ trợ `Cmd+Shift+B`.
- **`crates/app/src/view.rs`:**
  - Bật `set_markdown_editing(true)` cho `self.composer`.
  - Thêm `composer_preview_mode: bool` (tự reset khi gửi, đổi session, ô nhập rỗng hoặc disabled) cùng nút toggle `Preview`/`Edit` (`IconName::Eye`) trong toolbar Composer.

### 3E. Spotlight 2 cột kiểu Raycast (`Cmd+K`)
- **`crates/app/src/state.rs`:**
  - Thêm `SpotlightTypeFilter` (`All`, `Sessions`, `Projects`, `Groups`, `Actions`), `SpotlightPaneFocus` (`Results`, `Actions`), `SpotlightContextActionId`, `SpotlightContextAction`, `SpotlightPreview`.
  - Thêm helper thuần `filter_spotlight_rows_by_type`, `SpotlightState::{set_type_filter, focus_actions_pane, focus_results_pane, move_action_selection}`, `build_spotlight_preview`, `build_spotlight_context_actions`.
  - Giữ nguyên chữ ký `build_spotlight_rows(...)` để tương thích các unit test sẵn có.
- **`crates/app/src/view.rs`:**
  - Nối `set_on_tab` chuyển đổi pane `Results`/`Actions` mà không mất focus ô tìm kiếm; `Escape` lùi từ `Actions` về `Results` trước khi đóng modal.
  - `render_spotlight_modal` theo bố cục 2 cột đáp ứng (`560..=860px`): chip lọc loại ở đầu, danh sách kết quả bên trái (`spotlight-results-scroll`), khung preview + danh sách action bên phải (`spotlight-actions-scroll`), footer phím tắt theo ngữ cảnh.

---

## 3. Tiêu chí kiểm chứng
- Viết trước các unit test thuần (TDD RED → GREEN) cho 3A, 3B, 3C, 3D, 3E.
- Qua sạch 4 cổng bắt buộc: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` (0 lỗi, 0 cảnh báo).
- Kiểm tra `git status -sb` bảo đảm đúng phạm vi Wave 1–3.
