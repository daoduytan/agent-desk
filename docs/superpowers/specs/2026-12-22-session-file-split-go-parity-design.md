# Thiết kế: Session File Split Panel & Inline Review (Go Parity)

**Ngày:** 2026-12-22  
**Nhánh:** `feat/session-file-split` (worktree `.worktrees/session-file-split`, tách từ `main`)  
**Tham chiếu (chỉ đọc):**
- `../agent-manager/internal/protocol/markdown.go`
- `../agent-manager/internal/node/markdown.go`
- `../agent-manager/internal/hub/markdown.go`
- `../agent-manager/web/src/lib/markdownFiles.ts`
- `../agent-manager/web/src/lib/markdownReview.ts`
- `../agent-manager/web/src/components/chat/{MarkdownPanel,CodeReadView,MarkdownFileChips,DiffFileCard,ChatModeBar,MessageBubble,SessionChatPane}.tsx`
- `../agent-manager/web/src/components/MarkdownContent.tsx`

---

## 1. Mục tiêu & Phạm vi

Đạt parity đầy đủ với `../agent-manager` (Go + React) cho luồng **mở & review file trong right-split panel** trên cả **GPUI Desktop** và **Web PWA**:

1. **Mở cả Markdown lẫn Code/Text read-only** trong right-split panel:
   - File `.md` / `.markdown`: chế độ **Read / Edit / Save** (có optimistic concurrency check qua SHA-256 `expectedHash`, cờ `force` khi conflict, atomic write giữ nguyên quyền file) + Reload + Copy + Open in Editor.
   - File Code / Config / Text (~80+ extension + extensionless như `Makefile`, `Dockerfile`, `.gitignore`, `.env.example`...): chế độ **Read-only (`CodeReadView`)** với số dòng 1-based, badge ngôn ngữ (`Rust · Read-only`, `TypeScript · Read-only`...), cuộn mượt cho file lớn, nhảy & highlight dòng `#L10` / `#L10-L20`.
   - Hỗ trợ cả **Workspace scope** (workspace chính + fallback Git repo root) và **Brain Artifact scope** (`@artifact/...` & `@artifact/subagents/<sub_id>/...` cho file `.md`/`.markdown`, chặn `.system_generated` và thư mục nhạy cảm).
   - Chặn tuyệt đối path traversal, symlink thoát root (kể cả broken symlink), file secret (`.env`, `.env.*` trừ example/sample/template, `.pem`, `.key`, `id_rsa*`, `.npmrc`, `.netrc`, `.pypirc`, `.git/...`), file nhị phân (extension + NUL/invalid UTF-8), và file vượt quá `2 MiB`.
2. **Đủ mọi điểm nhấn mở split (Entry Points):**
   - **Link file trong nội dung Markdown** (chat stream chính, secondary split pane, subagent pane, và ngay trong MarkdownPanel Read view): hỗ trợ link tương đối, đường dẫn tuyệt đối trong allowed roots, `file://...`, `@artifact/...`, kèm fragment `#L10` hoặc `#L10-L20` / `#L10-20`.
   - **Chip file đính kèm (workspace attachments)** trong user message bubble.
   - **Chip `.md` (`Created` / `Updated`) dưới `ToolGroup`**.
   - **Nút `Open & review` trong Diff Viewer** cho **mọi file text không bị xoá** (cả Markdown lẫn Code).
   - **Nút `Files` trên thanh header chat** (cạnh nút `Diff`, có số lượng file session + chấm dirty/comments) để mở panel duyệt danh sách file của session kèm bộ lọc `All` / `Markdown` / `Code`.
3. **Inline Review Comments & Review Tray (Desktop GPUI + Web PWA):**
   - Chia tài liệu Markdown thành semantic blocks có `startLine..=endLine` + heading gần nhất; chọn đoạn/block hoặc chọn dòng / khoảng dòng trên `CodeReadView` để thêm/sửa/xoá inline review comment.
   - Review Tray (thu gọn/mở rộng ở đáy panel) liệt kê toàn bộ comment, nhấn để nhảy & highlight đúng block/dòng, nhập `Overall note`, và bấm **Send review** để gửi prompt đúng định dạng bản Go về session chat.
   - Hỗ trợ nút **Notify agent about edits** / copy tóm tắt sau khi lưu file Markdown.
4. **Backend HTTP API (`crates/server`) + Embedded PWA (`web/`):**
   - `GET /api/sessions/{id}/markdown` (`?kind=all|markdown|code`)
   - `GET /api/sessions/{id}/markdown/file?path=...` (`&ifNoneMatch=...` trả `304 Not Modified`)
   - `PUT /api/sessions/{id}/markdown/file` (body cap `2 MiB + 64 KiB`, `409 Conflict` kèm `{ error, code: "conflict", current }`)
   - Rebuild `web/dist/` để `RustEmbed` nhúng đầy đủ giao diện PWA mới.

---

## 2. Ranh giới kiến trúc & Phương án thiết kế

Tuân thủ chiều phụ thuộc một hướng trong `AGENTS.md`:

```text
crates/core/src/session_files.rs
  ↑ (domain models, path/root containment, discovery, read/save SHA-256, href parser, markdown block splitter, review prompt formatter)
  ├── crates/server/src/routes.rs (HTTP routes /api/sessions/{id}/markdown[/file])
  └── crates/app/src/{markdown_panel_state,markdown_panel_view,markdown,chat_view,diff_view,desktop_ux_view,view}.rs
        + web/src/{api,types,lib/markdownFiles,lib/markdownReview,lib/markdown,components/MarkdownContent,components/MarkdownFileChips,components/CodeReadView,components/MarkdownPanel,components/DiffPanel,components/SessionDetail,components/SubagentDetail}.*
```

### Các phương án đã cân nhắc
- **Phương án A (Chọn):** Đặt toàn bộ engine xử lý file session (`session_files.rs`) trong `crates/core` dùng `sha2` + `url` đã có sẵn trong `[workspace.dependencies]`; `crates/server` expose đúng 3 HTTP route parity Go; GPUI Desktop và Web PWA dùng chung quy ước JSON/prompt.
  - *Ưu điểm:* Không thêm dependency ngoài; Desktop GPUI gọi trực tiếp `agent_desk_core::session_files` (nhanh, không qua HTTP loopback) còn Web PWA gọi qua `crates/server` dùng đúng cùng một engine; dễ test đơn vị thuần không cần GPU.
- **Phương án B (Loại):** Để logic file trong `crates/app` và lặp lại trong `crates/server`.
  - *Nhược điểm:* Trùng lặp code bảo mật containment/symlink/secret check và dễ lệch hành vi giữa Desktop và Mobile PWA.

---

## 3. Ràng buộc toàn cục (Global Constraints)

- **Không thêm crate mới vào `Cargo.toml` gốc** (`sha2 = "0.10"`, `url = "2"`, `serde`, `serde_json` đã có sẵn; chỉ khai báo `sha2.workspace = true` trong `crates/core/Cargo.toml`). Không thêm package npm mới vào `web/package.json`.
- **Giới hạn kích thước:** `MAX_SESSION_FILE_BYTES = 2 * 1024 * 1024` (2 MiB); giới hạn body `PUT` trên server = `2 MiB + 64 KiB`; danh sách discovery tối đa `200` file, duyệt brain artifact tối đa độ sâu `4`.
- **An toàn & Containment:**
  - Chặn `.git/`, `.env`, `.env.*` (trừ `.env.example`, `.env.sample`, `.env.template`), `.npmrc`, `.netrc`, `.pypirc`, `id_rsa*`, `id_dsa*`, `id_ecdsa*`, `id_ed25519*`, `.pem`, `.key`, `.p12`, `.pfx`, `.jks`, `.keystore`, `.kdbx`.
  - Chặn thư mục nhạy cảm dưới `$HOME`: `.ssh`, `.gnupg`, `.agent-manager`, `Library/Keychains`.
  - `@artifact/...` chỉ cho phép file `.md` / `.markdown` và chặn `.system_generated`.
  - `PUT` save chỉ cho phép file `.md` / `.markdown` (chặn lưu đè file code read-only).
- **Cổng kiểm tra bắt buộc:**
  - Web: `cd web && npm run typecheck && node --test tests/*.test.ts && npm run build`
  - Rust: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`.
