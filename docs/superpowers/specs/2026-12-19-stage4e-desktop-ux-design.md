# Thiết kế Chặng 4E — Trải nghiệm Desktop (Quote Reply, Phím tắt tùy chỉnh & Split Panes)

- **Ngày:** 2026-12-19
- **Repo đích:** `agent-desk-with-rust` (nhánh `feat/stage4e-desktop-ux`, git worktree cô lập từ `main` để chạy song song Chặng 3C)
- **Dự án tham chiếu:** `../agent-manager/web/src/lib/{quotedSelection.ts,shortcuts.ts,splitLayout.ts}`, `../agent-manager/web/src/components/{ShortcutsHelpModal.tsx,ShortcutsSettingsPanel.tsx,chat/SplitWorkspaceGrid.tsx}`
- **Phạm vi:** Nhịp **4E** — hoàn thiện 3 nâng cao trải nghiệm Desktop GPUI còn lại của Chặng 4: **Quote Reply**, **Phím tắt tùy chỉnh**, và **Split Panes**.

---

## 1. Mục tiêu & Lý do (Intent & Why)

Khi người dùng làm việc nhiều phiên agent song song trên macOS Desktop GPUI, ba thao tác còn thiếu khiến nhịp làm việc bị đứt quãng:
1. **Quote Reply:** muốn phản hồi đúng một đoạn trong tin nhắn trợ lý / người dùng hoặc output của tool mà không phải copy-paste thủ công sang ô soạn prompt.
2. **Phím tắt tùy chỉnh:** muốn điều khiển nhanh sidebar, tìm kiếm, split pane, diff, workflows bằng bàn phím theo thói quen riêng và xem bảng phím tắt bất kỳ lúc nào.
3. **Split Panes:** muốn mở song song nhiều phiên hoặc xem runtime subagent ngay cạnh phiên cha thay vì chuyển qua lại che mất ngữ cảnh.

Chặng **4E** đưa cả ba tính năng lên `agent-desk-app` hoàn toàn độc lập với `crates/core`, `crates/server` và `web/`, để merge song song an toàn với Chặng 3C.

---

## 2. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 (Đã chọn):** Module thuần trong `crates/app` + lưu `state.db` qua `SettingsStore::get_kv`/`set_kv` | Tách logic `quote_reply.rs`, `shortcuts.rs`, `split_layout.rs` và phần render/helper `desktop_ux_view.rs`; không đụng `core`, `server`, `web`, hay `Cargo.toml` gốc. | Chỉ thêm `serde`/`serde_json` (đã có sẵn trong workspace) vào `crates/app/Cargo.toml`. Đổi lại cô lập tuyệt đối với Chặng 3C, gần như không có xung đột khi merge. |
| **Cách 2:** Đẩy struct Shortcuts & Split Layout xuống `crates/core` và thêm API REST đồng bộ Web | Dùng chung giữa Desktop GPUI và Mobile PWA qua HTTP/WS. | Đụng `crates/core`, `crates/server`, `web/` đang thay đổi ở Chặng 3C; dư thừa vì Split Panes và phím tắt desktop là nhu cầu riêng của cửa sổ GPUI. |
| **Cách 3:** Chỉ giữ state tạm trên RAM, không lưu `state.db` | Bỏ persistence cho phím tắt và bố cục split. | Nhanh nhất nhưng mất tùy chỉnh mỗi lần khởi động lại app. |

**Lựa chọn:** **Cách 1** — bền vững qua `state.db` sẵn có, tách biệt sạch state thuần khỏi GPUI `Render` để unit test không cần GPU, và an toàn tuyệt đối khi phát triển song song Chặng 3C.

---

## 3. Goals, Non-Goals & Anti-Goals

### Goals
- **`crates/app/Cargo.toml`:** chỉ bổ sung `serde.workspace = true` và `serde_json.workspace = true`.
- **`quote_reply.rs`:**
  - Chuẩn hóa văn bản trích dẫn (`\r\n`/`\r` → `\n`, trim, giới hạn `4000` ký tự an toàn UTF-8 + `"..."`).
  - Định dạng Markdown blockquote (`> ...`, dòng rỗng giữ `>`).
  - Tự phát hiện token skill đầu dòng (`/review`, `$brainstorming`, không nhầm đường dẫn file `/Users/dev/file.rs`) và giữ nguyên token ở vị trí 0 khi ghép quote vào prompt.
  - Trích quote từ `ChatMessage` (ưu tiên `content`, fallback `tool_output`/`tool_args`) và trích riêng output tool card.
  - `QuoteReplyState` theo từng target (`"draft"` hoặc `"session:<id>"`), hỗ trợ chỉnh sửa đoạn trích, gửi chỉ có quote, tách phiên con kèm quote, khôi phục lại quote khi gửi thất bại.
- **`shortcuts.rs`:**
  - 12 hành động thực thi thật trên GPUI (`ToggleSidebar`, `OpenSpotlight`, `ToggleRunningFilter`, `OpenWorkflows`, `ToggleDiffView`, `FocusPrompt`, `NewSession`, `SplitRight`, `SplitDown`, `FocusNextPane`, `ClosePane`, `OpenShortcutsHelp`).
  - Parser/canonicalizer/matcher tương thích GPUI 0.2.2 `Keystroke` (xử lý chuẩn phím `?` trên macOS qua `key_char`, `Mod++`, phím đơn `+`, từ chối modifier thuần, `Escape`, `Dead`, `Tab`/`Enter`/`Space` đơn).
  - Phát hiện xung đột, gán lại (reassign), gỡ gán (Unassigned), khôi phục 1 phím / tất cả, cảnh báo tổ hợp hệ thống macOS (`Mod+Q/W/H/M`).
  - Lưu bền vững trong `state.db` (`bucket = "setting"`, `id = "desktop_shortcuts_v1"`).
  - `ShortcutsModalState` thuần cho modal 2 tab: **Bảng phím tắt** & **Tùy chỉnh**.
- **`split_layout.rs`:**
  - Cây bố cục đệ quy `SplitLayoutNode` (`Leaf` / `Split`) với 2 hướng `Column` (trái/phải) & `Row` (trên/dưới), tối đa `6` pane, tỷ lệ tối thiểu `15%`.
  - Hỗ trợ `SplitLeafTarget::{Session, Subagent}` và tách scope theo `"inbox"` hoặc `"project:<name>"` (LRU tối đa `20` project).
  - Đầy đủ thao tác: split cùng chiều / khác chiều lồng nhau, focus, cycle focus, mở hoặc focus session, mở hoặc focus subagent cạnh phiên cha, đóng pane (phân bổ lại tỷ lệ, tự xẹp nhánh 1 con), phóng to 1 pane, kéo resize cặp anh em (kẹp biên, giữ tổng tỷ lệ), double-click đặt lại tỷ lệ đều, tính `branch_axis_fraction` cho nhánh lồng nhau, prune session đã xóa/ẩn.
  - Lưu bền vững trong `state.db` (`bucket = "setting"`, `id = "desktop_split_layouts_v1"`).
- **`desktop_ux_view.rs` & nối `view.rs` / `state.rs` / `main.rs`:**
  - `ActiveModal::Shortcuts`, `SpotlightActionKind::OpenShortcuts`.
  - `Esc` khi focus composer (không popup/picker/IME) thoát focus về root để dùng phím tắt đơn.
  - Quote Reply bar trong composer (xem trước, `Sửa đoạn` qua `quote_edit_input`, `Tách phiên con`, `×`).
  - Nút `"Trích dẫn"` trên `render_message_item`, `render_message_tool` và secondary split pane.
  - Nút `"?"` ở header inbox mở bảng phím tắt.
  - Nút `Chia phải` / `Chia dưới` / `Phóng to` / `Đóng pane` ở header chat, nút `"⊞"` trên session card inbox, mở subagent trong Split Pane (fallback toàn màn hình khi chạm giới hạn pane).
  - Thanh ngăn kéo thả 6px giữa các pane (drag theo `on_mouse_move` + `on_mouse_up`/`on_mouse_up_out`, double-click reset 50/50).
  - Khi không split (`!is_split()`), cột 3 giữ nguyên bố cục `render_chat` hiện tại.

### Non-Goals
- Không sửa `crates/core`, `crates/server`, `web/`, hay `Cargo.toml` gốc.
- Không thêm đồng bộ phím tắt/bố cục split lên Mobile PWA.
- Không thay đổi định dạng `~/.agent-manager/hub.db` (giữ 100% read-only).
- Không triển khai Kanban Tasks (4B) trong nhịp này.

### Anti-Goals
- Không nuốt phím khi người dùng đang gõ text hoặc compose IME tiếng Việt/CJK.
- Không cắt chuỗi UTF-8 theo byte index (luôn an toàn với dấu tiếng Việt).
- Không để kẹt trạng thái kéo resize khi nhả chuột ngoài cửa sổ hoặc thả button.
- Không làm mất quote hay lặp blockquote khi `submit_prompt` bị từ chối hoặc lỗi.

---

## 4. Cổng kiểm tra hoàn thành
Trong worktree `.worktrees/feat-stage4e-desktop-ux`:
- `cargo fmt --all -- --check` (0 diff).
- `cargo clippy --workspace --all-targets -- -D warnings` (0 warning, 0 error).
- `cargo test --workspace` (100% pass).
- `cargo build --bin agent-desk` (0 warning, 0 error).
- Đánh dấu hoàn thành mục Split Panes / phím tắt tùy chỉnh / Quote Reply trong `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`.
- Xác nhận repo gốc trên nhánh `feat/stage3c-remote-access-qr-tunnel` không bị tác động.
