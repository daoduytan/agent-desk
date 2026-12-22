# Thống kê Quota & Usage cho Coding Agents — Design Spec

**Ngày:** 2026-12-22
**Trạng thái:** Đang triển khai
**Phạm vi:** Port tính năng thống kê Quota / Usage từ `../agent-manager` (`internal/codingagents/quota.go`) sang `agent-desk-with-rust` trên cả `crates/core`, `crates/server`, Desktop GPUI (`crates/app`), và Mobile PWA (`web/`).

---

## 1. Bối cảnh & Mục tiêu

Trong màn hình **Settings → Coding Agents**, ứng dụng hiện chỉ hiển thị trạng thái cài đặt binary và danh mục model, kèm ghi chú rằng tính năng quota polling từ server Go chưa được port.

Mục tiêu:
- Thu thập và hiển thị quota / usage cho 4 coding agent có hỗ trợ trong `../agent-manager`:
  1. **Antigravity** (`agy usage --json`): hiển thị các nhóm quota (`Gemini Models`) và các bucket (`Weekly Limit`, `5-Hour Limit`) kèm thanh tiến trình phần trăm còn lại và thời gian reset.
  2. **OpenCode** (`opencode stats --json --days 30`): hiển thị thống kê 30 ngày (`sessions`, `prompts`, `tokens`, `cost`).
  3. **Codex** (`codex app-server --stdio` → JSON-RPC `account/rateLimits/read`): hiển thị rate limit windows (`5-Hour Limit`, `Weekly Limit`, plan type nếu có).
  4. **Cline** (`cline history --json --limit 100`): tổng hợp 30 ngày gần nhất (`sessions`, `tokens`, `cost`) cho các phiên non-subagent. Hỗ trợ cả schema `metadata.usage`/`metadata.totalCost` lẫn top-level `usage`/`totalCost` của CLI Cline mới.
- **Cursor (Grok Build)** và **Devin** chưa có quota API ổn định (`quotaCapable = false`).
- Tự động quét quota ở background khi khởi động (không chặn UI hay HTTP bind) và cho phép người dùng bấm **Refresh** toàn bộ hoặc từng agent trên cả Desktop GPUI và Mobile PWA.
- Đồng bộ thời gian thực qua WebSocket (`CodingAgentQuotasUpdated` + `Hello`) và REST API (`GET /api/settings/coding-agents`, `POST /api/settings/coding-agents/quota/refresh`).

## 2. Ranh giới kiến trúc

- `crates/core/src/coding_agent_quota.rs`: domain types, parser thuần (có unit test), ANSI stripper, formatting helpers, và probe runner có timeout giới hạn (10s) không phụ thuộc `gpui` hay `axum`.
- `crates/server`: lưu `coding_agent_quotas` trong `ServerLiveState`, trả về trong `/api/state` và `/api/settings/coding-agents`, thêm `POST /api/settings/coding-agents/quota/refresh`, broadcast `WsServerMessage::CodingAgentQuotasUpdated`, và auto-probe nền khi startup.
- `crates/app`: thêm `coding_agent_quotas` + trạng thái loading vào `AgentDeskState`, background refresh handler trong `view.rs`, hiển thị progress bar / usage summary trong `append_coding_agents_tab` của `remote_access_view.rs`.
- `web/`: thêm types, `refreshCodingAgentQuotas`, helper `web/src/lib/quota.ts`, hiển thị trong `CodingAgentsSettingsSection.tsx`, đồng bộ trong `App.tsx`, và rebuild `web/dist/`.

## 3. Xử lý lỗi & An toàn

- Lỗi ở 1 agent không bao giờ làm fail các agent khác; trả về `CodingAgentQuota { kind: Unavailable, error: Some(...), updated_at_ms }`.
- Mọi subprocess probe đều có timeout giới hạn (10s) và kill child process khi quá hạn.
- Không chặn startup UI hay server bind.
- Không chạm vào mã nguồn hoặc dữ liệu của `../agent-manager`.
