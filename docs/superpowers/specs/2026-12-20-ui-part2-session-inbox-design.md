# Thiết kế Phần 2 — Session Inbox & `SessionCard` (Cột 2)

- **Ngày:** 2026-12-20
- **Repo đích:** `agent-desk-with-rust` (nhánh đề xuất `feat/ui-part2-session-inbox`, tách từ `feat/ui-part1-design-system-sidebar` HEAD `972b62a`)
- **Dự án tham chiếu (chỉ đọc):** `../agent-manager/web/src/{components/SessionInboxPane.tsx,components/SessionCard.tsx,components/SessionThreadRow.tsx,components/SessionContextMenu.tsx,lib/sessions.ts,lib/sessionLifecycle.ts,styles.css}`
- **Phạm vi:** **Phần 2 / 5** của đợt làm mới giao diện desktop GPUI theo bản Go (đồng bộ **tiếng Anh** & `ThemeTokens`): toàn bộ Cột 2 (**Session Inbox**, **Filter Popover**, **Active Filter Pills**, **Needs Approval**, **`SessionCard` / `SubSessionItem`**, **Session Context Menu**, **Recently Finished** sort + **Show more** pagination), và **gỡ ngoại lệ Light-mode cho Cột 2** (chỉ giữ Cột 3 tối đến Phần 3).

---

## 1. Mục tiêu & Lý do (Intent & Why)

Sau Phần 1 (`feat/ui-part1-design-system-sidebar`), app đã có nền Design System (`theme.rs`, `icons.rs`, `ui_kit.rs`, `shell_layout.rs`), Sidebar (Cột 1) mới bằng tiếng Anh và modal Settings hợp nhất. Tuy nhiên **Cột 2 (Session Inbox)** vẫn giữ giao diện cũ:

- Toàn bộ màu trong `render_inbox` và `render_session_card` hardcode hex tối (`0x111113`, `0x18181b`, `0x27272a`, `0x3b82f6`…) nên bị kẹt ở ngoại lệ Light-mode của `content_surfaces`.
- Header Cột 2 vẫn bày nhiều nút chữ tiếng Việt trùng lặp với Sidebar/Footer (`Tất cả`, `Đang chạy`, `Xóa lọc`, `Tìm ⌘K`, `?`, `+ Mới`, `»`) thay vì bố cục tối giản như bản Go (`[panel-left]` + tiêu đề động + `[sliders]` + `[+]`).
- Thiếu lọc theo **Agent** (`Antigravity`, `OpenCode`, `Codex`, `Cline`, `Grok Build`, `Devin`), thiếu filter popover hợp nhất và thanh active-filter pills có `×`.
- Thiếu mục **`Needs approval`** đầu danh sách Inbox để thấy ngay pending permissions và workflow checkpoints đang chờ duyệt.
- Thẻ phiên (`SessionCard`) nhét nhiều nút chữ inline (`★ Ghim`, `⊞`, `Nhánh`, `Con`, `Chờ subagent`), thiếu context menu (`⋯` / right-click), thiếu `unread` dot sau khi hoàn tất phiên, thiếu lifecycle icon, project pill theo màu/icon Phần 1, và thiếu phân trang `Show more`.

**Phần 2** đưa toàn bộ Cột 2 sát thiết kế bản Go bằng **tiếng Anh** và `ThemeTokens` (hoạt động sắc nét trên cả 8 bảng màu × Dark/Light).

---

## 2. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 (Đã chọn):** Tách module `inbox_state.rs` + `inbox_view.rs`, bổ sung icon SVG thiếu & `label_color_tokens`, gỡ ngoại lệ Light-mode cho Cột 2 | Giữ nguyên `gpui 0.2.2` và 0 crate ngoài mới; cô lập state thuần + render Cột 2 khỏi `view.rs` (~21.800 dòng); dùng lại `ui_kit`, `icons`, `theme`, `sidebar_view::ProjectAppearance` & `lifecycle_meta_en` từ Phần 1. | Cần thêm 2 file module gọn và cập nhật vài assertion test cũ từ tiếng Việt sang tiếng Anh; đổi lại dễ review, dễ unit-test không cần GPU, làm sạch `view.rs` cho Phần 3–5. |
| **Cách 2:** Sửa trực tiếp trong `view.rs` | Viết lại `render_inbox` / `render_session_card` và thêm filter popover/context menu ngay trong `view.rs`. | Ít file mới hơn nhưng tiếp tục phình to `view.rs` (>22.000 dòng) và trộn lẫn logic thuần với layout GPUI. |

**Lựa chọn của bạn:** **Cách 1**.

---

## 3. Goals, Non-Goals & Anti-Goals

### Goals
- **Không thêm dependency mới:** giữ nguyên `Cargo.toml` gốc và `crates/app/Cargo.toml`.
- **Chỉ thay đổi `crates/app`:** giữ nguyên `crates/core`, `crates/server`, `web/`, và `~/.agent-manager/hub.db` (read-only).
- **Bổ sung SVG icons còn thiếu (`crates/app/src/icons.rs` + `crates/app/assets/icons/`):** port Lucide stroke 1.5 từ `../agent-manager/web/src/components/Icon.tsx`: `panel-left`, `panel-left-close`, `sliders`, `pin`, `pencil`, `columns-2`, `rows-2`, `lock`, `arrow-right`, `git-branch-plus`.
- **Bổ sung `label_color_tokens(color: &str, mode: ThemeMode) -> LabelColorTokens` trong `crates/app/src/theme.rs`:** đủ 8 màu (`blue`, `red`, `purple`, `amber`, `green`, `teal`, `pink`, `slate`) tách riêng Dark & Light đúng `../agent-manager/web/src/styles.css:22147-22258` (dùng cho label chips, project pills, filter chips, active-filter pills).
- **Gỡ ngoại lệ Light-mode cho Cột 2 (`theme.rs::content_surfaces` + `view.rs`):**
  - `col2_bg` luôn lấy `p.bg_session_list`, `col2_border` luôn lấy `p.border_hairline` ở cả Dark và Light.
  - `col3_bg` vẫn giữ `LEGACY_CONTENT_BG` (`0x09090b`) trong Light mode, và wrapper Cột 3 trong `view.rs` đặt rõ `.text_color(rgb(0xf4f4f5))` để nội dung Cột 3 chưa migrate luôn dễ đọc.
- **`inbox_state.rs` (pure Rust, unit-test không cần GPU):**
  - `selected_agent: Option<AgentType>` (tích hợp vào `filtered_sessions_at`, `has_active_filters`, `clear_filters`).
  - `unread_completed_session_ids: HashSet<String>` (đánh dấu in-memory khi session chuyển sang `Idle` kèm `last_completed_at_ms` trong cửa sổ 10 phút sau turn hoàn tất/reload, tự xóa khi user mở session).
  - `visible_recent_count: usize` (mặc định `20`, mỗi lần `Show more` cộng thêm `20`, reset về `20` khi đổi bộ lọc).
  - `InboxHeaderModel`: tiêu đề động (`All sessions` / `Running sessions` / `Recently finished` / tên Project / tên Group), leading icon hoặc status dot, tooltip.
  - `InboxRow` mở rộng: `SectionHeader`, `Session`, `ShowMore { remaining: usize }` (hỗ trợ cả chế độ phân nhóm `Pinned` / `Active` / `Recent` và danh sách phẳng `Recently finished` sắp theo `last_completed_at_ms` giảm dần).
  - `SessionContextMenuState { session_id, position, source }` + `SessionContextMenuModel` (tính toán các action hợp lệ theo trạng thái session, parent/child, split pane, và delete blocker từ workflow/automation đang chạy).
  - `InboxFilterPopoverOpen: bool` (render ở root overlay giống `sidebar_popover`).
- **`inbox_view.rs` (GPUI render & handlers cho Cột 2):**
  1. **Header Cột 2:**
     - Trái: nút icon thu gọn/mở rộng Sidebar (`panel-left-close` khi mở, `panel-left` khi ẩn — tái sử dụng `toggle_sidebar`), tiếp theo là **tiêu đề động** (`All sessions` / `Running sessions` / `Recently finished` / tên project·group kèm `ProjectAppearance` icon/color hoặc status dot).
     - Phải: nút icon `sliders` mở **Filter Popover** (hiển thị badge số lượng filter đang bật) + nút icon `plus` (`New session`, ưu tiên project đang chọn). Bỏ hẳn các nút chữ thừa (`Tìm ⌘K`, `?`, `Tất cả`, `Đang chạy`, `Xóa lọc`, `»`).
  2. **Filter Popover (root overlay, đóng bằng click ngoài / `Escape` trước modal):**
     - **Status segmented:** `All` / `Running` / `Finished` kèm count trong phạm vi project/group/agent/lifecycle/label đang chọn.
     - **Project selector:** danh sách project kèm count + `All projects` (chọn nhanh không cần rời Inbox).
     - **Agent selector:** `All agents` + 6 coding agents tích hợp (`Antigravity`, `OpenCode`, `Codex`, `Cline`, `Grok Build`, `Devin`).
     - **Session state chips:** `Active`, `On Hold`, `Complete`, `Dropped` (dùng `lifecycle_meta_en`).
     - **Labels chips:** toàn bộ label với `label_color_tokens`.
     - Nút `Clear` khi có filter đang bật.
  3. **Active Filter Pills Bar (hiện dưới header khi có ≥ 1 filter đang bật):**
     - Pill có nút `×` cho: Status (`Running` / `Finished`), Project, Group, Agent, Lifecycle, Label.
     - Nút `Clear filters` bên phải.
     - Giữ **Project Auto-Approve bar** gọn (tiếng Anh: `Auto-Approve: On` / `Off`) khi đang lọc 1 project cụ thể.
  4. **Section `Needs approval` (đầu danh sách cuộn, chỉ hiện khi có ≥ 1 mục chờ):**
     - Đếm tổng `pending_permissions + checkpoint_workflow_runs`.
     - Render thẻ gọn cho từng **Workflow Checkpoint** (`WaitingCheckpoint`) và từng **Pending Permission** (`PendingPermissionInfo`), bấm vào mở đúng session (hoặc chuyển sang Workflows/Subagent view tương ứng).
  5. **`SessionCard` & `SubSessionItem` chuẩn Go:**
     - **Bỏ nút chữ `★ Ghim` và `⊞` chen trên dòng tiêu đề.**
     - **Dòng tiêu đề:** lifecycle icon (`lifecycle_meta_en`, tô theo token; riêng `Active` giữ sạch hoặc icon mảnh), unread dot (chấm xanh `accent_primary` khi `Idle` + vừa hoàn tất chưa đọc), tiêu đề truncate, trailing gồm nút `⋯` (`more-horizontal`) và relative time tabular (`Just now`, `5m`, `2h`, `3d`).
     - **Dòng giữa (tùy chọn):** activity line khi `Running` (dot xanh + activity text), hoặc summary line rút gọn 1 dòng khi `Idle` (nếu khác title), và dòng active subagents (amber dot nếu chờ duyệt, green dot nếu đang chạy).
     - **Dòng meta:** agent badge text/icon gọn, pin icon nhỏ (`pin`, bấm để unpin nhanh) nếu đang ghim, project pill (icon + màu từ `ProjectAppearance`), group chip (`layers` + tên group), label chips (tối đa 3 chip trên root / 2 trên child, dùng `label_color_tokens`); trailing gồm status badge tiếng Anh (`Running`, `Waiting`, `Waiting subagent`, `Error`, hoặc `Just now` cho unread completed) + nút chevron expand/collapse thread (`▸/▾ N`) cho parent có con.
     - **Thẻ con (`SubSessionItem`):** thụt lề có đường kẻ dọc hairline (màu cyan nhẹ nếu là nhánh `branch_origin`), icon `git-branch` gọn thay chữ `"Nhánh"` / `"Con"`.
     - **Trạng thái card:** nền `bg_card` / transparent theo trạng thái, hover `bg_session_hover`, selected nổi rõ với viền `accent_primary` + wash nhẹ, `waiting_permission` viền `accent_amber_border` + nền `accent_amber_surface`, `error` viền `status_negative_border` + nền `status_negative_surface`, `dropped` giảm `opacity(0.65)`.
     - **Right-click & nút `⋯`:** mở **Session Context Menu** (root overlay, `clamp_menu_position`, backdrop đóng khi click ngoài, `Escape` đóng trước modal).
  6. **Session Context Menu (dùng `ui_kit::menu_item_row` / `menu_divider`):**
     - `Open`
     - `Create sub-session` (nếu session gốc là Antigravity)
     - `Detach from parent` (nếu là child có `parent_session_id`)
     - Divider
     - `Split right` (`columns-2`)
     - `Split down` (`rows-2`) *(gọi `handle_open_session_in_split(sid, SplitDirection::Row, cx)`)*
     - Divider
     - `Pin session` / `Unpin session`
     - `Rename` *(mở `open_session_and_start_rename` — chọn session đó rồi bật inline rename ở header)*
     - `Move to project` (`open_move_project_modal`)
     - `Attach to parent` (chỉ khi `can_attach_parent(sid)`)
     - Divider
     - `Delete session` (tone danger; disable + icon `lock` + tooltip lý do nếu session đang active hoặc bị workflow/automation chặn)
  7. **Danh sách & Phân trang:**
     - Section headers tiếng Anh: `Pinned`, `Active`, `Recent` (tabular count).
     - Chế độ `Recently finished`: danh sách phẳng sắp theo `last_completed_at_ms` giảm dần (mới xong lên đầu).
     - Nút `Show more (N remaining)` cuối danh sách khi còn thread ẩn.
     - Empty states gọn bằng tiếng Anh (`No sessions yet` + nút `New session`; `No matching sessions found` + nút `Clear filters`).
- **Đồng bộ tiếng Anh cho các helper trạng thái/thời gian dùng ở Cột 2:**
  - `format_relative_time`: `"Just now"`, `"{m}m"`, `"{h}h"`, `"{d}d"`.
  - `status_badge_meta`: `"Running"`, `"Approval"`, `"Ready"`, `"Error"`.
  - `inbox_status_badge_meta`: `"Subagents"` (khi `Running && waiting_subagents`), còn lại gọi `status_badge_meta`.
  - `inbox_active_subagents_summary`: `"Working: {names}"` (hoặc `"+{extra}"`).
  - `lifecycle_label`: `"Active"`, `"On Hold"`, `"Complete"`, `"Dropped"`.
  - Cập nhật các unit test cũ assert chuỗi tiếng Việt tương ứng trong `state.rs` và `view.rs`.

### Non-Goals (tạm hoãn hoặc thuộc Phần 3–5)
- **Không làm chip `unmerged` (`gitMergeStatus`)** — vì `Session` trong `crates/core/src/models.rs` chưa có trường này.
- **Không làm `Create task` trong context menu** — vì Kanban Tasks chưa được triển khai.
- **Không làm `Open in new window`** — app GPUI hiện là cửa sổ đơn.
- **Không thêm ảnh logo `.webp` cho coding agent** — Phần 2 dùng badge agent gọn sắc nét theo `ThemeTokens`; có thể bổ sung logo sau nếu cần.
- **Không thiết kế lại Cột 3** (Chat Header, Markdown Stream, Thinking/ToolGroup, Diff viewer — Phần 3), Composer/Split Panes/Spotlight (Phần 4), hay các màn phụ (Phần 5).
- **Không đổi `crates/core`, `crates/server`, `web/`.**

### Anti-Goals
- Không hardcode mã màu hex mới trong `inbox_view.rs` hay `inbox_state.rs` (mọi màu lấy từ `ThemeTokens` hoặc `label_color_tokens`).
- Không để Light mode làm chữ trong Cột 3 bị tối-trên-tối (bắt buộc giữ explicit `.text_color(rgb(0xf4f4f5))` trên wrapper Cột 3).
- Không để Filter Popover hoặc Session Context Menu bị cắt bởi `gpui::list` hoặc nằm sau modal.
- Không phá vỡ phím tắt `Cmd+B`, `Cmd+R`, `Cmd+K`, `Escape`, kéo giãn cột (Phần 1), hoặc kéo split pane (Chặng 4E).
- Không làm gãy workflow/automation delete guards khi xóa session từ context menu.

---

## 4. Ràng buộc kỹ thuật & Thiết kế chi tiết

### 4.1. Cấu trúc file

**File mới (`crates/app/src/`):**
- `crates/app/src/inbox_state.rs` — hằng số (`DEFAULT_VISIBLE_RECENT_THREADS = 20`), struct `InboxFilterState` / `SessionContextMenuState`, `InboxHeaderModel`, `SessionMenuItem`, `SessionMenuAction`, `InboxDeleteBlocker`, hàm thuần `is_session_unread_completed`, `session_menu_model`, `sort_recently_finished_threads`, `format_inbox_title`, `active_filter_count`.
- `crates/app/src/inbox_view.rs` — `impl AgentDeskView` cho `render_inbox`, `render_inbox_header`, `render_inbox_active_filters`, `render_inbox_needs_approval`, `render_session_card`, `render_sub_session_row`, `render_inbox_filter_popover`, `render_session_context_menu`, và các handlers (`open_session_context_menu`, `close_inbox_overlays`, `toggle_inbox_filter_popover`, `handle_session_menu_action`, `handle_show_more_sessions`).
- `crates/app/assets/icons/*.svg` — thêm 10 icon SVG từ Lucide/`Icon.tsx`: `panel-left.svg`, `panel-left-close.svg`, `sliders.svg`, `pin.svg`, `pencil.svg`, `columns-2.svg`, `rows-2.svg`, `lock.svg`, `arrow-right.svg`, `git-branch-plus.svg`.

**File sửa:**
- `crates/app/src/main.rs` — khai báo `mod inbox_state; mod inbox_view;`.
- `crates/app/src/icons.rs` — thêm 10 biến thể vào `IconName` + `IconName::ALL` + `include_bytes!`.
- `crates/app/src/theme.rs` — thêm `LabelColorTokens` + `label_color_tokens(color, mode)` cho 8 màu × Dark/Light; cập nhật `content_surfaces` bỏ ngoại lệ Light-mode cho `col2_bg`/`col2_border` (giữ `col3_bg` tối đến Phần 3).
- `crates/app/src/state.rs` — thêm `selected_agent: Option<AgentType>`, `unread_completed_session_ids: HashSet<String>`, `visible_recent_count: usize`; thêm `InboxRow::ShowMore { remaining }`; cập nhật `filtered_sessions_at`, `build_inbox_rows_at`, `select_session`, `clear_filters`, `has_active_filters`, `format_relative_time` sang tiếng Anh.
- `crates/app/src/view.rs` — gắn `inbox_filter_open: bool`, `session_context_menu: Option<SessionContextMenuState>`; xóa `render_inbox` & `render_session_card` cũ; bổ sung `handle_open_session_in_split(sid, direction, cx)` (hoặc helper trong `desktop_ux_view.rs`); tích hợp `close_inbox_overlays` vào `on_root_key_down` (Escape đóng popover/context menu trước modal) và khi mở modal/collapse sidebar; render 2 overlay mới dưới modal/lightbox; đặt `.text_color(rgb(0xf4f4f5))` lên `col3_wrapped`; chuyển `status_badge_meta`, `inbox_status_badge_meta`, `inbox_active_subagents_summary`, `lifecycle_label` sang tiếng Anh; cập nhật unit test liên quan.
- `crates/app/src/desktop_ux_view.rs` — mở rộng `handle_open_session_in_right_split` thành wrapper gọi `handle_open_session_in_split(sid, SplitDirection::Column, cx)` để context menu dùng chung cho cả `Split right` và `Split down`.

### 4.2. Thứ tự ưu tiên `Escape`
Trong `on_root_key_down` (khi `!focused_composing`):
1. Mention popup (nếu đang capture)
2. `session_context_menu` (đóng menu ngữ cảnh phiên)
3. `inbox_filter_open` (đóng Filter Popover)
4. `sidebar_popover` (đóng Project `…` menu)
5. `resolve_root_escape_action(...)` (modals, inline rename, header popovers, v.v.)

### 4.3. Chi tiết kỹ thuật cần lưu ý (Calls Made)
- **Inline Rename từ Context Menu:** app hiện có `start_inline_rename` cho active session ở header Cột 3; khi user bấm `Rename` trong context menu của một phiên bất kỳ, ta gọi `select_session(sid)` trước rồi gọi `start_inline_rename(window, cx)` — tái sử dụng 100% logic lưu title hiện có mà không phải tạo thêm modal mới trong Phần 2.
- **Delete Blocker:** kiểm tra `has_active_workflow_for_session` và `is_session_active_for_metadata` ngay trong `session_menu_model` để vô hiệu hóa mục `Delete session` kèm icon `lock` và lý do rõ ràng (khớp `confirm_delete_session` hiện có).
- **Unread Completed:** theo dõi hoàn toàn in-memory trong `unread_completed_session_ids` (không ghi thêm key mới vào `state.db` ở Phần 2); thêm vào set khi một turn ACP hoàn tất thành công hoặc session chuyển từ `Running` → `Idle` trong runtime, và xóa ngay khi user click mở phiên đó.
- **Mặc định phân trang:** `DEFAULT_VISIBLE_RECENT_THREADS = 20`, tính theo số **thread gốc** (không cắt đôi parent–child); khi một phiên con trong thread đang được chọn thì giữ nguyên tự động bung thread như hiện tại.
- **Project & Label Filter trong Popover:** vì `state.rs` hiện hỗ trợ chọn đơn `selected_project`, `selected_lifecycle`, `selected_label_id`, `selected_agent`, Phần 2 giữ nguyên semantics chọn đơn/toggle cho từng loại (nhất quán 100% với Sidebar Phần 1) thay vì đổi sang multi-select array gây lệch hành vi giữa Cột 1 và Cột 2.

---

## 5. Phần để ngỏ cho bước lập kế hoạch & triển khai (Left to Builder)

- Cách bố trí chi tiết `session_context_menu` và `inbox_filter_popover` trong `inbox_view.rs` (tái sử dụng `ui_kit::clamp_menu_position`, `popover_menu_bg`, `menu_item_row`, `menu_divider`).
- Cách tô viền/nền card theo từng `SessionStatus` miễn đảm bảo độ tương phản rõ ở cả 8 bảng màu × Dark/Light.
- Cấu trúc chi tiết các test case mới cho `inbox_state.rs`, `theme.rs::label_color_tokens`, `icons.rs`, `state.rs` (filter agent, `Recently finished` sorting, `Show more` pagination, `unread_completed`), và Escape dismissal ordering.

---

## 6. Cổng kiểm tra hoàn thành (Verification)

1. `cargo fmt --all -- --check` — 0 diff.
2. `cargo clippy --workspace --all-targets -- -D warnings` — 0 warning, 0 error.
3. `cargo test --workspace` — 100% pass (gồm test mới của Phần 2 và các test cũ đã cập nhật nhãn tiếng Anh).
4. `cargo build --bin agent-desk` — 0 warning, 0 error.
5. **Smoke test thủ công:** mở app ở Dark & Light mode (thử vài bảng màu như Gruvbox, Catppuccin, Nord), kiểm tra:
   - Cột 1 & Cột 2 đổi sáng/tối mượt mà, Cột 3 giữ tối và chữ luôn dễ đọc.
   - Nút `panel-left-close` / `panel-left` ở đầu Cột 2 hoạt động tốt, không đè traffic lights.
   - Filter Popover (Status / Project / Agent / Lifecycle / Labels) + Active Filter Pills + `Clear filters`.
   - Mục `Needs approval` hiện khi có pending permission / workflow checkpoint và bấm mở đúng phiên.
   - `SessionCard` & `SubSessionItem` gọn đẹp, `⋯` / right-click mở Session Context Menu đủ action (`Split right`, `Split down`, `Pin`, `Rename`, `Move project`, `Attach/Detach`, `Delete`), Escape đóng đúng thứ tự.
   - `Recently finished` sắp đúng mới xong lên đầu & nút `Show more (N remaining)` hoạt động.
