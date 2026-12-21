# Sidebar menu items — Go parity (Plan)

**Spec:** `docs/superpowers/specs/2026-12-20-sidebar-menu-go-parity-design.md`

## Task 1 — Pure helpers + tests (RED → GREEN)

1. Viết test cho:
   - `project_expand_key(Some("proj-a"), "Alpha") == "proj-a"`, `project_expand_key(None, "  Alpha ") == "Alpha"`.
   - `load_expanded_project_keys` / `save_expanded_project_keys`: round-trip set, bỏ key rỗng, payload hỏng/schema lạ trả rỗng.
   - `group_row_stats`: đếm thread gốc theo `group_id`, `has_waiting`/`has_running` xét cả session con theo `effective_session_status`.
   - `project_row_statuses`: waiting thắng running theo tên project chuẩn hoá.
2. Chạy test xác nhận fail do thiếu hàm/kiểu.
3. Thêm field `expanded_project_ids: HashSet<String>` vào `WorkspaceState` + implement helpers, persist.

## Task 2 — Render sidebar theo Go

1. Projects section: chevron mở/đóng project có nhóm, bỏ `Groups`/`No groups`, group row mới (không dot đầu, status dot + count + `…` mở Group Manager), empty state `No projects yet` + `Add project`.
2. Project row: trailing shield → status dot → count → `…`; count luôn hiện.
3. Running/Finished counts luôn hiện; Workflows/Extensions trailing theo Go; Labels ẩn khi rỗng + `Clear`; Status/Labels collapsed meta theo Go.
4. `view.rs` nạp expanded keys từ `settings_store`; Spotlight chọn group tự mở project.

## Task 3 (2026-12-21) — Hover `…` overlay & ẩn badge

1. Tách nút `…` khỏi trailing; đặt absolute right 5px/top 5px trong wrapper `relative` của row.
2. Thêm `group_hover` cho trailing để ẩn badge khi hover; giữ `…` hiện khi hover hoặc menu mở.
3. Áp dụng tương tự cho group row.

## Task 4 — Verification

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `cargo build --bin agent-desk`
