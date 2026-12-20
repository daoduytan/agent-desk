# Thiết kế: Wave 4 (`MarkdownPanel` & `MarkdownFileChips`) và Wave 5 (`web/` PWA Go Parity)

**Ngày:** 2026-12-20  
**Nhánh:** `fix/ui-polish-go-parity`  
**Tham chiếu (chỉ đọc):** `../agent-manager/web/src/components/chat/{MarkdownPanel,MarkdownFileChips,ToolGroup,BranchDivider}.tsx`, `../agent-manager/web/src/components/{CodingAgentIcon,ScrollToBottomButton}.tsx`, `../agent-manager/web/src/lib/markdownFiles.ts`.

---

## 1. Phạm vi & Ranh giới

- **Chỉnh sửa:** `docs/superpowers/specs/` (tài liệu này), `crates/app/src/{main,markdown_panel_state,markdown_panel_view,chat_view,diff_view,desktop_ux_view,view}.rs`, `web/public/agent-logo/*`, `web/src/**/*`, `web/tests/**/*`, và rebuild `web/dist/**/*`.
- **Không đụng:** `crates/core/`, `crates/server/`, `Cargo.toml`, `Cargo.lock`, `web/package.json`, `web/package-lock.json`, `../agent-manager`, và các tệp Settings đang làm song song (`icons.rs`, `remote_access_state.rs`, `remote_access_view.rs`, `assets/icons/{mic,rotate-ccw,volume-2}.svg`, `docs/superpowers/{specs,plans}/2026-12-20-settings-page-go-parity*.md`).
- **Không thêm dependency mới** (Rust hay npm); chỉ dùng các biến thể `IconName` hiện có.

### Các mục chủ động hoãn (ghi nhận trung thực)
- **`CodingAgentsPanel`:** Đã được bao phủ bởi nhánh Settings song song (`SettingsTab::CodingAgents`).
- **Màn hình `Tasks` và `Errors`:** `crates/core` / `crates/server` hiện chưa có storage/API cho Tasks CRUD hay ErrorLog; không tạo màn hình giả theo nguyên tắc YAGNI.

---

## 2. Wave 4 — Desktop `MarkdownPanel` & `MarkdownFileChips`

### State & I/O thuần (`crates/app/src/markdown_panel_state.rs`)
- `MAX_MARKDOWN_PANEL_BYTES = 2 * 1024 * 1024` (2 MiB).
- `is_markdown_path(path: &str) -> bool` (`.md` / `.markdown`, không phân biệt hoa thường).
- `extract_markdown_tool_files(messages, indices) -> Vec<MarkdownToolFileChip>`: quét JSON `tool_args` của `file_change`, `write_file`/`write_to_file`/`create_file`, `edit_file`/`replace_file_content`/`multi_replace_file_content`, chỉ giữ file Markdown, đánh nhãn `Created` (write/create không phải `Overwrite: true`) hoặc `Updated`, khử trùng theo đường dẫn chuẩn hóa, tối đa 8 chip.
- `load_workspace_markdown_file` & `save_workspace_markdown_file`: luôn kiểm tra containment qua `agent_desk_core::workspace_files::{validate_attachment_workspace_root, resolve_workspace_regular_file}`, chặn path traversal, symlink thoát root, file secret, file không phải `.md/.markdown`, và vượt quá 2 MiB.
- `MarkdownPanelState`: quản lý `session_id`, `workspace_path`, `rel_path`, `doc`, `mode` (`Read` / `Edit`), `dirty`, `error`, `notice`, `recent_files`.

### Giao diện GPUI (`crates/app/src/markdown_panel_view.rs`, `chat_view.rs`, `diff_view.rs`, `view.rs`, `desktop_ux_view.rs`)
- Dùng chung khung chia phải kéo giãn `ShellLayout::diff_split_widths` với Git Diff: mở `MarkdownPanel` tự chuyển từ `Diff` về `Chat`, chuyển sang `Diff` hoặc đổi session tự đóng `MarkdownPanel`, nhấn `Escape` thuần đóng `MarkdownPanel`.
- Header có `IconName::Book`, `rel_path` (chấm `•` khi `dirty`), nút `Read`/`Edit`, `Save` (khi ở `Edit`), `Copy`, `Reload`, `Open in Editor`, `Close`, cùng thanh pill `recent_files` khi mở >1 tài liệu.
- Chế độ `Read` render bằng `crate::markdown::render_markdown`; chế độ `Edit` dùng `markdown_panel_editor: Entity<ComposerView>` (đã đưa vào `all_text_inputs`, tổng 54 input).
- Gắn `MarkdownFileChips` ngay dưới `ChatRow::ToolGroup` trong `chat_view.rs` và nút `"View"` (`IconName::Book`) cho file `.md` chưa xóa trong `diff_view.rs`.

---

## 3. Wave 5 — Đồng bộ `web/` PWA theo bản Go

- **5A. Logo 6 coding agent:** Copy 5 logo còn thiếu từ `crates/app/assets/agent-logo/` sang `web/public/agent-logo/`; tạo `web/src/components/CodingAgentIcon.tsx` (hỗ trợ đảo màu SVG đơn sắc ở chế độ tối) và gắn vào `SessionInbox`, `SessionDetail`, `NewSessionSheet`, `ExtensionsView`.
- **5B. Markdown renderer (`web/src/lib/markdown.ts`, `web/src/components/MarkdownContent.tsx`):** Zero-dep parser (heading, paragraph, fenced code block kể cả chưa đóng khi streaming, bullet/task/ordered list, blockquote, GFM table cuộn ngang, hr, bold/italic/strike/inline code/link HTTP an toàn).
- **5C. Stream UX (`web/src/lib/chatStream.ts`, `ToolGroup.tsx`, `BranchDivider.tsx`, `ScrollToBottomButton.tsx`):** Gom các bước tool-only thành `ToolGroup` thu gọn được, hiển thị `BranchDivider` tại ranh giới `isBranchContext` (chỉ giữ banner đầu khi stream rỗng), và nút nổi `ScrollToBottom` khi cuộn lên >= 120px. Áp dụng cho `SessionDetail.tsx` và `SubagentDetail.tsx`.
- **5D. Theme Dark / Light / System (`web/src/lib/theme.ts`, `main.tsx`, `SettingsSheet.tsx`, `styles.css`):** Token `:root[data-theme="light"]` đồng bộ bảng màu xám trung tính của bản Go, lưu `localStorage`, lắng nghe `prefers-color-scheme` khi chọn `System`.

---

## 4. Kiểm chứng
- Web: `cd web && npm run typecheck && node --test tests/*.test.ts && npm run build`.
- Rust: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (gồm test `RustEmbed` cho `web/dist/` mới), `cargo build --bin agent-desk`.
- `git status -sb` bảo đảm đúng phạm vi Wave 1–5.
