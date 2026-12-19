# Kế hoạch triển khai Chặng 4E — Trải nghiệm Desktop (Quote Reply, Phím tắt tùy chỉnh & Split Panes)

- **Ngày:** 2026-12-19
- **Spec:** `docs/superpowers/specs/2026-12-19-stage4e-desktop-ux-design.md`
- **Nhánh / Worktree:** `feat/stage4e-desktop-ux` tại `.worktrees/feat-stage4e-desktop-ux`
- **Nguyên tắc:** TDD (RED → GREEN → REFACTOR), chỉ sửa `crates/app` và `docs/`, không chạm `crates/core`, `crates/server`, `web/`, `Cargo.toml` gốc.

---

## Task 1 — Cô lập worktree & kiểm tra baseline
- Thêm `/.worktrees` vào `.git/info/exclude`.
- Tạo worktree từ `main` (`feat/stage4e-desktop-ux`).
- Chạy `cargo test -p agent-desk-app` xác nhận baseline xanh.

## Task 2 — Spec & Plan
- Tạo spec và plan cho Chặng 4E trong worktree.
- Commit: `docs: add Stage 4E desktop UX (split panes, shortcuts, quote reply) spec and plan`.

## Task 3 — `crates/app/Cargo.toml` + `quote_reply.rs` (TDD)
- Thêm `serde.workspace = true`, `serde_json.workspace = true` vào `crates/app/Cargo.toml`.
- Viết unit test trước trong `crates/app/src/quote_reply.rs` (chuẩn hóa CRLF, cắt UTF-8 tiếng Việt, blockquote markdown, `detect_leading_skill_token` bỏ qua path `/Users/...`, giữ skill token ở đầu prompt, trích từ message/tool, `QuoteReplyState`).
- Chạy test RED → triển khai → chạy test GREEN.

## Task 4 — `shortcuts.rs` (TDD)
- Viết unit test trước trong `crates/app/src/shortcuts.rs` (parse/canonicalize, GPUI `Keystroke` cho `?`, `Mod+K`, `Mod+Shift+K`, từ chối `Escape`/`Space` đơn, conflict & reassign, system/text-edit reserved, roundtrip `SettingsStore`, `ShortcutsModalState`).
- Chạy test RED → triển khai → chạy test GREEN.

## Task 5 — `split_layout.rs` (TDD)
- Viết unit test trước trong `crates/app/src/split_layout.rs` (split cùng/khác chiều, `MAX_SPLIT_PANES`, close + xẹp nhánh + giữ tổng tỷ lệ, maximize, resize kẹp biên `MIN_SPLIT_PANE_PCT`, reset đều, `branch_axis_fraction`, `cycle_focus_pane`, `open_or_focus_subagent`, `prune_missing_sessions`, LRU > 20 project, roundtrip `SettingsStore`).
- Chạy test RED → triển khai → chạy test GREEN.

## Task 6 — Nối state vào `crates/app/src/state.rs`
- Thêm `ActiveModal::Shortcuts`, `SpotlightActionKind::OpenShortcuts`.
- Thêm `quote_reply`, `shortcut_overrides`, `shortcuts_modal`, `split_workspace` vào `WorkspaceState`.
- Cập nhật `spotlight_quick_actions` (6 action) và test liên quan.
- Thêm helper `current_quote_target_key`, `active_pending_quote`, `take_active_pending_quote`, `active_split_scope`, `sync_split_layout_with_selection`.

## Task 7 — `desktop_ux_view.rs` + nối `view.rs` & `main.rs`
- Xây dựng `desktop_ux_view.rs` (modal Shortcuts 2 tab, Quote Reply preview/editor bar, SplitWorkspaceGrid đệ quy, Secondary session pane & Subagent split pane, thanh ngăn kéo thả, helper thuần có unit test).
- Nối `on_root_key_down`, `composer.set_on_escape`, `quote_edit_input`, `submit_prompt`, `sync_composer_state`, `render_message_item`, `render_message_tool`, `render_inbox`, `render_session_card`, `render_chat_header`, `render_subagents_card`, `on_root_mouse_move`/`up`/`up_out`, và chọn/xóa phiên trong `view.rs`.

## Task 8 — Cập nhật Roadmap & Cổng kiểm tra cuối
- Đánh dấu hoàn thành trong `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`.
- Chạy đủ 4 lệnh:
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  cargo build --bin agent-desk
  ```
- Kiểm tra `git status` trong worktree và repo gốc, hoàn tất commit trên `feat/stage4e-desktop-ux`.
