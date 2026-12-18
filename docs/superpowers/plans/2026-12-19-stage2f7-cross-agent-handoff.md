# Stage 2F-7 Execution Plan — Cross-Agent Handoff & `message_order`

- **Trạng thái:** Hoàn thành
- **Nhánh:** `feat/stage2f7-cross-agent-handoff-and-message-order`
- **Spec:** [2026-12-19-stage2f7-cross-agent-handoff-design.md](./2026-12-19-stage2f7-cross-agent-handoff-design.md)

---

## Phase 1 — Nhánh & Tài liệu
- [x] Tạo nhánh `feat/stage2f7-cross-agent-handoff-and-message-order` từ `main`.
- [x] Viết spec và plan cho Stage 2F-7 và commit.

## Phase 2 — `crates/core` (TDD)
- [x] `models.rs`: thêm `backend_session_id`, `source_step_index` vào `ChatMessage` + test serde.
- [x] `branch.rs`: tách `pack_handoff_prompt` dùng chung với delta handoff.
- [x] `acp/manager.rs` & `codex/manager.rs`: thêm `suppress_create_failed_event` vào `StartSessionOptions`.
- [x] `hub_reader.rs`: thêm `load_hub_session_agent_meta`, `load_hub_peer_owners`.
- [x] `message_order.rs`: triển khai `canonical_message_order`, `remap_step_boundary`, `normalize_session_message_order`, `normalize_loaded_multi_agent_sessions` + unit tests.
- [x] `handoff.rs`: triển khai `SessionAgentMeta`, `build_delta_handoff_prompt`, CRUD `state.db`, `delete_multi_agent_session_data`, `record_multi_agent_acp_event`, `dispatch_session_prompt` + unit tests E2E.
- [x] `agent_runtime.rs`: peer routing, rewriting `SessionCreated -> TurnStarted`, `active_backend_by_primary`, `pending_peer_startups`, ghi bền vững một điểm duy nhất + unit tests.
- [x] `workspace.rs`: overlay `state.db` `session_agent_meta`, ẩn `state_peer_owners`, nạp `multi_agent_message` + unit tests.
- [x] Xác minh `cargo test -p agent-desk-core` và commit.

## Phase 3 — `crates/server` (TDD)
- [x] `runtime.rs`: gắn `settings_store` vào `AgentRuntime`, gọi `normalize_loaded_multi_agent_sessions` lúc startup, bỏ ghi trùng, phát `Resync` cho phiên multi-agent.
- [x] `routes.rs`: thêm `agent_type` vào `SendPromptRequest`, bỏ chặn `is_multi_agent`, dispatch qua `handoff::dispatch_session_prompt`, dọn peer/meta khi `DELETE /api/sessions/{id}`.
- [x] `tests/http_ws_api.rs`: thêm integration test cross-agent handoff + delta watermark + Stop + Delete + startup `message_order`.
- [x] Xác minh `cargo test -p agent-desk-server` và commit.

## Phase 4 — `crates/app` (TDD)
- [x] `main.rs`: gắn `settings_store` vào `AgentRuntime`, chạy `normalize_loaded_multi_agent_sessions`.
- [x] `state.rs`: bỏ `DisabledMultiAgent`, thêm `selected_agent_by_session`, `selected_model_by_session_agent`, `agent_picker_open`, `QueuedPrompt.agent_type` + unit tests.
- [x] `view.rs`: bỏ ghi trùng ở `handle_acp_event`, thêm Agent switcher chip + popover, dispatch qua `handoff::dispatch_session_prompt`, dọn peer/meta khi xóa, badge agent trên message.
- [x] Xác minh `cargo test -p agent-desk-app` và commit.

## Phase 5 — `web/` (TDD)
- [x] `types.ts`, `api.ts`, `lib/agents.ts`, `tests/agents.test.ts`: thêm `backendSessionId`, `sourceStepIndex`, `agentType`, helper `resolveSessionModelForTargetAgent`.
- [x] `components/SessionDetail.tsx` (& `styles.css`): mở khóa multi-agent, thêm Agent pill + bottom sheet, gắn `.msg-agent-badge`.
- [x] Chạy `typecheck`, `node --test`, `build` và commit.

## Phase 6 — Cổng kiểm tra, Tài liệu & Merge
- [x] Cập nhật trạng thái hoàn thành trong spec, plan, roadmap và `README.md`.
- [x] Chạy đủ 7 cổng kiểm tra (`web` typecheck/test/build; `cargo fmt`, `clippy -D warnings`, `test --workspace`, `build --bin agent-desk`) 0 error, 0 warning.
- [x] Fast-forward merge vào `main` và xóa nhánh feature.
