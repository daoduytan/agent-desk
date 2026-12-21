# Desktop Motion System Design (`agent-desk-app`)

**Date:** 2026-12-21  
**Status:** Draft (awaiting approval)  
**Scope:** `crates/app` only (không chạm `crates/core`, `crates/server`, hay `web/`)

---

## 1. Mục đích & Bối cảnh

Hiện tại ứng dụng desktop GPUI (`agent-desk`) chưa có bất kỳ chuyển động/animation nào:
- `toggle_sidebar()` trong `crates/app/src/view.rs` chỉ đảo `sidebar_collapsed: bool` rồi gọi `cx.notify()`, khiến cột Sidebar và thanh kéo 6px xuất hiện/biến mất tức thì.
- Các overlay (Tools dropdown, popover project, context menu, modal), panel Git Diff, section thu/mở trong Sidebar và phản hồi "Copied" đều nhảy trạng thái đột ngột.

Mục tiêu là xây dựng một **hệ thống chuyển động dùng chung** với cảm giác **nhanh, dứt khoát và tiết chế** (theo phong cách native macOS / Linear), tận dụng trực tiếp API có sẵn của `gpui 0.2.2` (`Animation`, `AnimationExt::with_animation`, easing có sẵn) mà **không kéo thêm dependency mới**.

---

## 2. Goals, Non-goals, Anti-goals

### Goals
- Tạo module thuần Rust `crates/app/src/motion.rs` chứa bộ thông số thời lượng, easing, helper nội suy và state chuyển động Sidebar — unit test đầy đủ không cần GPU.
- Chuẩn hóa phạm vi animation cho các bề mặt thường dùng nhất trong app theo 3 đợt nhỏ gọn:
  1. **Layout & Sidebar:** Toggle Sidebar trượt mượt **cả khi mở lẫn khi đóng** (giữ mount trong lúc thu lại rồi mới ẩn hẳn), xoay chevron/mở section và nhóm project trong Sidebar.
  2. **Overlay & Menu:** Enter animation (fade + dịch chuyển nhẹ) cho Tools dropdown, popover/context menu (`sidebar_popover`, `session_context_menu`, `header_popover`, `chat_selection_popover`) và các modal chính (Spotlight, Settings, Project Manager, Shortcuts, Extensions modal).
  3. **Panel phụ & Vi tương tác:** Enter animation khi mở panel Git Diff bên phải Chat và khi chuyển màn hình chính (`Chat` ↔ `Workflows` ↔ `PullRequests` ↔ `Extensions`); pulse nhẹ cho chấm trạng thái agent đang chạy; fade/pop ngắn cho phản hồi `"Copied"`.
- Đảm bảo nhấn `Cmd+B` (toggle sidebar) liên tục giữa chừng không bị kẹt trạng thái ẩn/hiện hay để sót thanh kéo 6px.

### Non-goals
- Không thêm cài đặt "Reduce motion" vào Settings UI trong đợt này (chỉ thiết kế `motion.rs` sạch để sau này dễ nối cờ tắt toàn cục nếu cần).
- Không xây dựng exit animation (fade-out/slide-out) cho modal, dropdown, popover hay context menu.
- Không thêm animation cho danh sách dài từng dòng (session rows, chat messages, diff lines) để tránh tốn GPU/CPU khi cuộn hoặc stream nhanh.
- Không kéo crate animation ngoài hoặc sửa `Cargo.toml`.

### Anti-goals (những điều sẽ coi là thất bại dù code chạy được)
- Animation chậm, nảy (bounce), hoặc phô trương làm người dùng có cảm giác app "lì" khi thao tác nhiều phiên agent song song.
- Phá vỡ logic click-outside, phím `Esc`, focus trap của modal/popover/dropdown.
- Gây giật layout ở `chat_w` / `inbox_w` hoặc sai lệch persistence của `ShellLayout`.
- Rò rỉ logic animation vào `agent-desk-core` hoặc `agent-desk-server`.

---

## 3. Ràng buộc kỹ thuật

- **GPUI `0.2.2`:** Có sẵn `Animation::new(Duration)`, `.repeat()`, `.with_easing(...)`, `AnimationExt::with_animation(id, animation, |el, delta| ...)`, và các easing (`linear`, `quadratic`, `ease_in_out`, `ease_out_quint`, `bounce`, `pulsating_between`).
- **Giới hạn mount của `with_animation`:** Animation chỉ chạy khi element còn đang nằm trong cây render. Vì vậy muốn có exit animation thì phải chủ động giữ element lại trong cây render cho tới khi timer/transition kết thúc.
- **Quy tắc repo (`AGENTS.md`):** Tách state & phép tính thuần khỏi `gpui::Render`; giữ nguyên hành vi persistence của `ShellLayout` (`sidebar_collapsed` luôn lưu đúng trạng thái đích ngay khi bấm toggle).

---

## 4. Các hướng tiếp cận đã cân nhắc

| Hướng | Mô tả | Đánh đổi | Quyết định |
| --- | --- | --- | --- |
| **Cách A** *(Đã chọn)* | Module `motion.rs` thuần Rust dùng chung + `with_animation` (enter cho overlay, enter+exit cho Sidebar). | Gọn, an toàn với lifecycle modal/popover/dropdown trong `view.rs` (~20.000 dòng); không phát sinh lỗi click-outside/focus. Đổi lại, overlay khi *đóng* tắt ngay. | **Chọn** vì cân bằng tốt nhất giữa trải nghiệm, độ an toàn và quy tắc test thuần. |
| **Cách B** | `MotionController` chạy loop `window.request_animation_frame` với `progress: f32` (enter & exit đầy đủ cho mọi bề mặt). | Interrupt và exit animation đồng nhất nhất trên mọi overlay, nhưng buộc giữ snapshot dữ liệu và chặn input trên mọi modal/menu đang đóng — phạm vi refactor lớn và dễ sinh bug vặt. | Loại ở giai đoạn này; có thể nâng cấp lẻ từng bề mặt từ `motion.rs` sau nếu cần. |
| **Cách C** | Gọi `with_animation` rải rác từng file, không có module chung. | Nhanh cho 1 tính năng đơn lẻ nhưng dễ lệch nhịp giữa các màn và không unit test được helper thuần. | Loại vì không đáp ứng mục tiêu định hình chuẩn chung cho toàn app. |

---

## 5. Thiết kế chi tiết

### 5.1. Module nền tảng: `crates/app/src/motion.rs`

Khai báo trong `crates/app/src/main.rs` (`mod motion;`). Chỉ phụ thuộc `std::time::Duration` và `gpui` (chỉ ở helper tùy chọn tạo `Animation` / easing, giữ phần tính số là Rust thuần):

1. **Bộ token thời lượng (macOS / Linear feel):**
   - `MICRO_MS = 110` (`Duration::from_millis(110)`) — phản hồi `"Copied"`, hover/state nhỏ.
   - `OVERLAY_MS = 140` (`Duration::from_millis(140)`) — dropdown, popover, context menu.
   - `MODAL_MS = 160` (`Duration::from_millis(160)`) — Spotlight, Settings, Project Manager, Shortcuts, Extensions modal.
   - `LAYOUT_MS = 190` (`Duration::from_millis(190)`) — toggle Sidebar (cả mở & đóng), mở panel Git Diff, chuyển màn hình chính.
   - `PULSE_MS = 1400` (`Duration::from_millis(1400)`) — chu kỳ lặp nhẹ của chấm trạng thái agent đang chạy (`pulsating_between(0.45, 1.0)`).

2. **Easing & hằng số dịch chuyển:**
   - Đường cong chính: `ease_out_quint` (vào nhanh, hãm êm, không nảy).
   - Biên độ dịch chuyển nhỏ để giữ cảm giác tiết chế:
     - Overlay / Dropdown / Popover: trượt dọc `OVERLAY_OFFSET_Y = 4.0` px, opacity `0.0 -> 1.0`.
     - Modal: trượt dọc `MODAL_OFFSET_Y = 8.0` px, opacity `0.0 -> 1.0`.
     - Màn hình chính / Diff panel: trượt dọc/ngang nhỏ `PANEL_OFFSET = 6.0` px (hoặc fade thuần `0.0 -> 1.0`).
     - Không dùng `bounce`.

3. **Hàm nội suy thuần (có unit test):**
   - `lerp(from: f32, to: f32, t: f32) -> f32` (clamp `t` vào `[0.0, 1.0]`, xử lý `NaN` an toàn).
   - `ease_out_quint_f32(t: f32) -> f32` (clamp `t` vào `[0.0, 1.0]`).
   - `fade_opacity(delta: f32) -> f32` (`0.0..=1.0`).
   - `slide_offset_px(delta: f32, distance_px: f32) -> f32` (từ `distance_px` về `0.0`).
   - `sidebar_anim_width(from_w: f32, to_w: f32, delta: f32) -> f32` (nội suy độ rộng an toàn, không âm).
   - `sidebar_content_opacity(progress_open: f32) -> f32` (fade nhanh khi thu/mở để nội dung bên trong không bị bóp méo khó chịu).

4. **State chuyển động Sidebar (`SidebarTransition`):**
   ```rust
   #[derive(Debug, Clone, Copy, PartialEq, Eq)]
   pub enum SidebarTransitionPhase {
       Idle,
       Opening,
       Closing,
   }

   #[derive(Debug, Clone, Copy, PartialEq)]
   pub struct SidebarTransition {
       pub phase: SidebarTransitionPhase,
       pub generation: u64,
       pub from_width: f32,
       pub to_width: f32,
   }
   ```
   - Dùng `generation: u64` tăng bằng `saturating_add(1)` mỗi lần `toggle_sidebar()` được gọi (giống pattern `copied_feedback_seq` đang có trong `view.rs`).
   - Khi timer `LAYOUT_MS` kết thúc, chỉ clear `phase = Idle` nếu `seq == self.sidebar_transition.generation` — tránh timer của lần toggle cũ tắt nhầm lần toggle mới khi bấm `Cmd+B` liên tiếp.
   - Hàm thuần `should_render_sidebar(collapsed: bool, transition: &SidebarTransition) -> bool`:
     - Trả về `true` khi `!collapsed` **hoặc** `transition.phase == Closing`.
   - `animation_id_for_generation(generation: u64)` tạo `ElementId` riêng cho mỗi lần mở/đóng để GPUI khởi chạy lại animation đúng từ `delta = 0.0`.

### 5.2. Cách hoạt động theo từng bề mặt

1. **Sidebar Toggle (`crates/app/src/view.rs`):**
   - Trong `toggle_sidebar()`:
     - Đảo `self.state.sidebar_collapsed` và lưu `ShellLayout` **ngay lập tức** (persistence không phụ thuộc animation).
     - Cập nhật `self.sidebar_transition` (`Opening` từ `0.0 -> sidebar_w`, hoặc `Closing` từ `sidebar_w -> 0.0`), tăng `generation`.
     - Spawn timer `Duration::from_millis(motion::LAYOUT_MS)` (dùng `cx.background_executor().timer(...)`), xong việc thì kiểm tra khớp `generation`, đưa `phase = Idle` và gọi `cx.notify()`.
   - Trong `render()`:
     - Nếu `should_render_sidebar(...)`:
       - Bọc cột Sidebar trong container `.overflow_hidden()` có `with_animation(...)` nội suy `.w(px(sidebar_anim_width(from_w, to_w, delta)))` và `opacity` nhẹ khi gần `0`.
       - Cột nội dung bên trong vẫn giữ width đích (`target_sidebar_w`) để text/item **không bị reflow liên tục** khi đang trượt.
       - Thanh kéo `column-resize-sidebar` chỉ hiển thị khi `!collapsed && phase == Idle` (hoặc fade theo khi mở xong) để tránh nhảy lệch pixel.
     - Trong lúc Sidebar đang kéo resize bằng chuột (`self.column_drag.is_some()`), không chạy animation width.

2. **Sidebar Sections & Project Groups (`crates/app/src/sidebar_view.rs`):**
   - Section (`Projects`, `Status`, `Labels`) và nhóm project khi mở lại: chạy enter fade/slide rất ngắn (`OVERLAY_MS`, `2–4px`).
   - Icon chevron khi chuyển trạng thái: xoay mượt bằng `Transformation::rotate(...)` nếu `gpui::svg()` hỗ trợ tốt ở `0.2.2`, hoặc giữ fallback đổi icon `ChevronRight`/`ChevronDown` kèm fade nhẹ.

3. **Overlays & Menus (`crates/app/src/view.rs`, `crates/app/src/top_bar.rs`, `crates/app/src/sidebar_view.rs`):**
   - Áp dụng helper dùng chung trong `motion.rs` (ví dụ `enter_overlay_animation`, `enter_modal_animation`):
     - `render_tools_dropdown_overlay` (`top_bar.rs` / `view.rs`)
     - `render_sidebar_popover` (`sidebar_view.rs`)
     - `render_session_context_menu`
     - `render_header_popover`
     - `render_chat_selection_popover`
     - `render_ext_modal` và các modal chính qua `ActiveModal` (Spotlight, Settings, Project Manager, Shortcuts, ...).
   - **Quan trọng:** Không thay đổi điều kiện đóng/mở, click-outside hay xử lý phím `Esc` hiện có.

4. **Panel phụ & Vi tương tác:**
   - **Git Diff split pane:** Khi bật chế độ xem Diff cạnh Chat, bọc pane Diff với enter animation (`LAYOUT_MS`, opacity `0 -> 1`, dịch ngang nhỏ `6px -> 0`). Khi người dùng đang kéo thanh chia Diff thì không chạy animation.
   - **Chuyển màn hình chính:** Gắn key theo `ChatViewMode` để chạy fade ngắn (`LAYOUT_MS` hoặc `OVERLAY_MS`, opacity `0 -> 1`) khi chuyển giữa `Chat`, `Workflows`, `PullRequests`, `Extensions`.
   - **Chấm trạng thái agent đang chạy:** Dùng `Animation::new(PULSE_DURATION).repeat().with_easing(pulsating_between(0.45, 1.0))` ở chấm status `Working`/`Running` (dễ nhìn, không chói).
   - **Phản hồi `"Copied"`:** Enter micro-animation (`MICRO_MS`, fade + nhích lên `2px -> 0`).

### 5.3. Lộ trình triển khai gọn (3 đợt)

1. **Đợt 1:** `crates/app/src/motion.rs` (+ unit tests) → Sidebar toggle enter/exit + unit tests cho `SidebarTransition` → Sidebar section/group reveal & chevron.
2. **Đợt 2:** Overlays, dropdown, popover, context menus & modals enter animations (tận dụng helper từ `motion.rs`).
3. **Đợt 3:** Git Diff split pane enter, `ChatViewMode` switch fade, running dot pulse, `"Copied"` badge feedback.

---

## 6. Kiểm thử & Nghiệm thu

- Unit tests thuần trong `crates/app/src/motion.rs`:
  - `lerp` clamp biên, `NaN`, giá trị âm/lớn hơn 1.
  - `ease_out_quint_f32` đơn điệu tăng từ `0.0` đến `1.0`.
  - `sidebar_anim_width` và `sidebar_content_opacity` ở `0.0`, `0.5`, `1.0`.
  - `SidebarTransition`: open → close → rapid toggle (kiểm tra `generation` guard và `should_render_sidebar`).
- Cổng kiểm tra bắt buộc của repo sau mỗi đợt:
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  cargo build --bin agent-desk
  ```
- Kiểm tra thủ công trên macOS: bấm `Cmd+B` chậm và nhanh liên tục, kéo resize cột ngay sau khi mở lại Sidebar, mở Tools dropdown / Spotlight / Settings / popover project, mở Diff panel, chuyển tab `Chat` ↔ `Workflows` ↔ `PullRequests` ↔ `Extensions`.

---

## 7. Những điểm để dành cho bước triển khai (Builder calls)

- Kiểm tra trực tiếp method transform/rotate có sẵn trên `gpui 0.2.2` `div()`/`svg()` để chọn cách mượt nhất cho chevron và `translate_y`/`mt` offset mà không làm tràn khung scroll.
- Đặt `ElementId` duy nhất cho từng `with_animation` để không xung đột animation giữa các overlay mở cùng lúc hoặc hai pane trong split workspace.
- Không thêm animation nếu một modal/overlay đang re-render theo timer polling liên tục (tránh animation bị khởi chạy lại mỗi giây).
