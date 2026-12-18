# Stage 2G Execution Plan — Antigravity LS Permission Interaction Polling

- **Trạng thái:** Đang triển khai
- **Nhánh:** `feat/stage2g-antigravity-ls-permission-polling`
- **Spec:** [2026-12-19-stage2g-antigravity-ls-permission-polling-design.md](./2026-12-19-stage2g-antigravity-ls-permission-polling-design.md)

---

## Phase 1 — Nhánh & Tài liệu
- [x] Tạo nhánh `feat/stage2g-antigravity-ls-permission-polling` từ `main`.
- [ ] Viết spec và plan cho Stage 2G và commit.

## Phase 2 — `crates/core` (TDD)
- [ ] `antigravity_ls.rs`: mở rộng `ALLOWED_LS_RPC_METHODS` (7 method), thêm `sha256_bytes`, `traj_id_hash`, `format_ls_permission_id`, `parse_ls_permission_id`, `is_ls_permission_id`, `WaitingInteraction`, `LsPermissionTarget`, `LsResolveError`.
- [ ] `antigravity_ls.rs`: thêm `fetch_cascade_trajectory_tail_with_rpc`, `fetch_cascade_trajectory_with_rpc`, `extract_waiting_interaction_from_steps`, cache 1s, `inspect_waiting_interaction_*`, `match_ask_option_id`, `resolve_targeted_interaction_*`.
- [ ] Viết unit test đầy đủ (SHA-256 vectors, ID roundtrip, tail pagination, mọi interaction kinds, multi-question `ask_question`, stale guard, fallback RPC, loopback HTTP `TcpListener` qua `curl`).
- [ ] Xác minh `cargo test -p agent-desk-core` và commit.

## Phase 3 — `crates/server` (TDD)
- [ ] `lib.rs` & `config`: thêm `pub mod ls_poller`, `enable_ls_permission_poller` (`false` mặc định / `true` từ env, tắt qua `AGENT_DESK_LS_POLL=0`), `ls_poll_interval_ms = 2_000`.
- [ ] `ls_poller.rs`: triển khai `is_external_permission_id`, `LsPermissionHooks`, `LsPermissionManager` (`poll_once`, `decide_permission_blocking`, `sweep_auto_approve_pending`, `clear_session_ls_permissions`) + unit tests.
- [ ] Đấu nối `live.rs`, `routes.rs`, `runtime.rs` (giữ quyền ngoại vi qua ACP events, định tuyến `/decide`, Stop, Auto-Approve sweep, background poller task, helper test trên `EmbeddedServerHandle`).
- [ ] `tests/http_ws_api.rs`: thêm integration tests đầy đủ cho LS polling, decide, 409 double-tap, stale mismatch, subagent rollup/auto-approve, Stop và survive `TurnCompleted`/`ProcessExited`.
- [ ] Xác minh `cargo test -p agent-desk-server` và commit.

## Phase 4 — `crates/app` & `web/` (TDD)
- [ ] `crates/app/src/state.rs`: dùng `is_external_permission_id` + unit test giữ quyền LS qua `TurnCompleted`/`ProcessExited`.
- [ ] `crates/app/src/view.rs`: dùng `is_external_permission_id`, thêm `deciding_ls_perm_ids` và dispatch `handle.decide_ls_permission` bất đồng bộ trên background executor.
- [ ] `web/src/lib/agents.ts`, `web/tests/agents.test.ts`, `web/src/App.tsx`: thêm `isExternalPermissionId` + test, dùng trong `turnCompleted`/`processExited`, build lại `web/dist/`.
- [ ] Xác minh test `app` + `web` và commit.

## Phase 5 — Cổng kiểm tra, Tài liệu & Merge
- [ ] Cập nhật trạng thái hoàn thành trong spec, plan, roadmap (đánh dấu hoàn thành **Chặng 2**) và `README.md`.
- [ ] Chạy đủ 7 cổng kiểm tra (`web` typecheck/test/build; `cargo fmt`, `clippy -D warnings`, `test --workspace`, `build --bin agent-desk`) 0 error, 0 warning.
- [ ] Fast-forward merge vào `main` và xóa nhánh feature.
