# Thiết kế Chặng 5C — Extensions (Custom Subagents, Skills & Model Bindings, MCP Servers & Probe)

- **Ngày:** 2026-12-19
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu:** `../agent-manager/internal/protocol/extensions.go`, `../agent-manager/internal/store/extensions.go`, `../agent-manager/internal/extensions/`, `../agent-manager/internal/hub/extensions.go`, `../agent-manager/web/src/screens/ExtensionsScreen.tsx`, `../agent-manager/web/src/components/extensions/`
- **Phạm vi:** Nhịp **5C** — Hoàn thiện trọn bộ hệ thống **Extensions** ngang bằng `agent-manager` (Custom Subagents, Skills & Model Bindings, MCP Servers kèm đồng bộ JSONC/TOML & Test/Probe trực tiếp, và tích hợp gợi ý ngay trong Composer) trên cả 4 tầng `core`, `server`, `web` (Mobile PWA) và `app` (Desktop GPUI).

---

## 1. Mục tiêu & Lý do (Intent & Why)

Sau Chặng 5B, `agent-desk` mới chỉ quét danh sách skills chỉ-đọc trong `crates/core/src/skills.rs`. Người dùng chưa có nơi quản lý tập trung **Custom Subagents**, chỉnh sửa/nhân bản **Skills (`SKILL.md`)**, gán **Model Binding** cho từng skill/subagent, hay cấu hình/đồng bộ/kiểm tra kết nối **MCP Servers** cho cả 3 CLI chính (Antigravity, OpenCode, Codex) cũng như chọn nhanh gợi ý model/subagent ngay trong khung soạn prompt.

Chặng **5C** đưa trọn bộ hệ sinh thái **Extensions** vào `agent-desk-with-rust` với ranh giới kiến trúc chặt chẽ của `AGENTS.md`:
- Giữ **0 dependency mới** trong `Cargo.toml` và `web/package.json`.
- Không kéo `reqwest`, `tokio`, `axum` hay `gpui` vào `crates/core`.
- Không bao giờ ghi vào `~/.agent-manager/hub.db` (đọc read-only để kế thừa dữ liệu cũ, ghi overlay và tombstones 100% vào `~/.agent-desk/state.db`).
- Tuyệt đối không lộ giá trị bí mật (`env` / `headers` secret của MCP server) ra API response, WebSocket state, UI state hay file config project-scope.

---

## 2. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 (Đã chọn):** Lõi `extensions` thuần trong `crates/core` dùng trait `McpHttpTransport` + patcher JSONC/TOML thuần Rust; `crates/server` cung cấp `ReqwestMcpHttpTransport` + 21 route `/api/extensions/*`; `web/` và `crates/app` triển khai UI đồng bộ kèm Composer hints | Tách ranh giới hoàn toàn theo `AGENTS.md`, dùng lại `SettingsStore` overlay, giữ 0 dependency mới; unit test cho provider/sync/probe chạy nhanh và deterministic không cần mạng ngoài. | Cần port bộ patcher JSONC/TOML thuần Rust (gọn, rõ ràng, kiểm soát chặt comment preservation & conflict detection). |
| **Cách 2:** Kéo crate `toml_edit` và `reqwest` vào `crates/core` | Dùng parser/serializer bên ngoài trực tiếp trong `core`. | Tăng dependency và vi phạm ranh giới giữ `crates/core` nhẹ, không phụ thuộc HTTP stack. |
| **Cách 3:** Tách 5C thành 2 đợt (Skills + MCP trước, Custom Subagents sau) | Bỏ qua Custom Subagents và `@handle` composer routing ở đợt đầu. | Phải sửa trùng nhiều lần trên `ExtensionsSnapshot`, `ExtensionsSummary`, SQLite overlay, REST router và 2 giao diện PWA + GPUI. |

**Lựa chọn:** **Cách 1** — triển khai trọn bộ 5C thống nhất trong một kiến trúc sạch sẽ, 0 dependency mới.

---

## 3. Goals, Non-Goals & Anti-Goals

### Goals
- **`crates/core/src/extensions/`:**
  - **Models & Validation (`models.rs`):** `ExtensionScope` (`global`|`project`), `ExtensionSyncTargets`, `ExtensionSyncState` (`synced`|`disabled`|`unsupported`|`conflict`|`error`|`auto_loaded`), `ExtensionCLISyncEntry`, `ExtensionSyncStatus`, `ExtensionModelMode` (`inherit`|`per_agent`|`pinned`), `ExtensionModelBinding` (hỗ trợ đủ 6 `AgentType` tích hợp sẵn + `antigravitySubagentTier`), `CustomSubagent`, `ManagedSkillOverlay`, `ExtensionSkillOrigin` (`custom`|`external`|`plugin`|`builtin`), `ExtensionSkillRecord`, `MCPTransport` (`stdio`|`http`), `MCPServerRecord`, `SecretKVEntry`, `SecretKVInput`, `MCPServerPublic`, `MCPTestSummary`, `MCPToolInfo`, `MCPTestResult`, `ExternalSubagentItem`, `ExternalMCPItem`, `ExtensionsSnapshot`, `ExtensionsSummary`, `ManagedFileManifest`. Các hàm kiểm tra/tiện ích: `validate_subagent_handle`, `validate_mcp_server_name`, `validate_skill_slug`, `validate_model_binding`, `derive_antigravity_subagent_tier` (token `mini` phân tách rõ để không bắt nhầm `gemini`), `is_likely_secret_key`, `derive_project_mcp_env_var_name`, `skill_overlay_key`, `sanitize_mcp_server_public`, `build_subagent_hidden_context`, `parse_leading_subagent_mention`.
  - **SQLite Overlay (`store.rs`):** Đọc read-only 4 bucket từ `hub.db` (`ext_subagents`, `ext_skill_overlays`, `ext_mcp_servers`, `ext_sync_manifest`) và đọc/ghi kèm tombstones trong `state.db` (`deleted_ext_subagents`, `deleted_ext_skill_overlays`, `deleted_ext_mcp_servers`, `deleted_ext_sync_manifest`). Đảm bảo uniqueness `(scope, scope_conflict_key, handle|name)`.
  - **JSONC & TOML Patchers (`jsonc_patch.rs`, `toml_patch.rs`):** Giữ nguyên comment/trailing comma/sibling keys khi vá `opencode.json(c)` và `.codex/config.toml` (khối `# >>> agent-manager-managed-mcp >>> ... # <<< agent-manager-managed-mcp <<<`), phát hiện xung đột unmanaged và hỗ trợ `forceAdopt`.
  - **Skills (`skills.rs`):** Khám phá skills từ global/project/plugin/builtin roots (có kiểm tra chống path traversal & symlink escape), đọc/tạo/sửa/xóa/nhân bản `SKILL.md` (chặn xóa plugin/builtin), symlink sync sang Antigravity/OpenCode (copy fallback với marker `.agent-manager-managed`), Codex đánh dấu `auto_loaded`, gắn `ManagedSkillOverlay` cho mọi skill kể cả plugin/builtin.
  - **Custom Subagents (`subagents.rs`):** Đồng bộ sang OpenCode (`agents/<handle>.md`), Codex (`agents/<handle>.toml`), và catalog Antigravity (`skills/agent-manager-subagents/SKILL.md`); nhận diện cả marker `managed-by: agent-manager` và `managed-by: agent-desk`; dọn file cũ khi đổi handle/scope; khám phá & import external subagents (OpenCode/Codex/Claude).
  - **MCP Sync & Discovery (`mcp_sync.rs`):** Đồng bộ Antigravity (`~/.gemini/config/mcp_config.json`, chỉ hỗ trợ Global), OpenCode (`opencode.jsonc`/`opencode.json`), Codex (`config.toml`); backup `.bak` đúng 1 lần theo manifest; cách ly secret ở project scope (`{env:...}`, `env_vars`, `bearer_token_env_var`, `env_http_headers`); parse nhập JSON/JSONC (`mcpServers`, `mcp`, hoặc map trực tiếp); khám phá & import external MCP (che secret).
  - **MCP Probe (`mcp_probe.rs`):** Giao thức `initialize` → `notifications/initialized` → `tools/list` với timeout 10s, giới hạn stdout/HTTP 256 KiB và stderr 2 KiB; `stdio` dùng process group `setpgid`/`killpg` dọn tiến trình sạch trên Unix; `http` hỗ trợ JSON và SSE (`text/event-stream`) + `Mcp-Session-Id` thông qua trait `McpHttpTransport`.
  - **Manager (`manager.rs`):** Điều phối đồng bộ, `preserveExisting` cho secret env/header khi cập nhật hoặc `test-draft`, `attach_skill_model_bindings` để `/api/skills` và GPUI nhận luôn `modelBinding`.
- **`crates/server`:**
  - `extensions_bridge.rs`: `ReqwestMcpHttpTransport` (chặn cross-origin redirect, giới hạn 256 KiB) + `ServerExtensionsNotifier` phát `WsServerMessage::ExtensionsUpdated { skillsChanged }` và `ServerUiEvent::ExtensionsUpdated { skillsChanged }`.
  - `extensions_routes.rs`: 21 REST endpoint `/api/extensions/*` (yêu cầu auth, giới hạn body 1 MiB, map mã lỗi HTTP rõ ràng, chạy I/O/probe trong `spawn_blocking`).
  - `routes.rs` & `runtime.rs`: Thêm `extensions: ExtensionsSummary` vào `StateResponse`, gọi `attach_skill_model_bindings` trong `GET /api/skills`, hỗ trợ `hiddenContext` tùy chọn trong `POST /api/sessions` và `POST /api/sessions/{id}/messages` (tối đa 64 KiB, chặn NUL byte, bọc bằng `prepend_hidden_context` nhưng giữ nguyên `display_prompt`).
- **`web/` (Mobile PWA):**
  - `types.ts`, `api.ts`, `lib/extensions.ts`, `components/ExtensionsView.tsx`, `styles.css`.
  - Nút **Extensions** trên `SessionInbox` + route hash `/#/extensions[/subagents|skills|mcp]`.
  - 3 tab đầy đủ **Subagents**, **Skills**, **MCP** với filter scope, tìm kiếm, `Quét lại`, modal tạo/sửa/nhân bản/nhập JSON/model binding/secret KV, `Ghi đè` (Force Adopt) khi xung đột, import external items, và panel kết quả **Kiểm tra MCP** inline.
  - Composer (`SessionDetail.tsx`, `NewSessionSheet.tsx`): **SkillModelHintPill** tự áp dụng model khi chọn skill có `modelBinding` kèm nút Hoàn tác 1 chạm; preview bar & inject `hiddenContext` khi prompt bắt đầu bằng `@<handle>` của custom subagent.
- **`crates/app` (Desktop GPUI):**
  - State thuần `extensions_state.rs` (unit test không cần GPU) + view `extensions_view.rs`.
  - Mục **Extensions** trên Sidebar (`ChatViewMode::Extensions`) mở không gian 3 tab đầy đủ ngang bằng Mobile PWA.
  - Lệnh Spotlight `Cmd+K`: Mở Subagents, Mở Skills, Mở MCP Servers, Quét lại Extensions.
  - Composer: badge model binding trong Skill Picker, pill gợi ý `SkillModelHint` + Hoàn tác 1 chạm, preview bar `@<handle>` custom subagent + tự chèn `hiddenContext` khi gửi.

### Non-Goals
- Không thêm dependency mới (`toml_edit`, `reqwest` trong `core`, v.v.).
- Không hỗ trợ MCP cho Antigravity ở phạm vi Project (chỉ Global, trả trạng thái `unsupported`).
- Không tự sửa mã nguồn hay dữ liệu của `../agent-manager`.

### Anti-Goals
- Không ghi vào `~/.agent-manager/hub.db`.
- Không trả plaintext secret env/header qua bất kỳ REST/WS/UI payload nào.
- Không ghi plaintext secret env/header vào file config project-scope (`opencode.json(c)`, `.codex/config.toml`).
- Không để tiến trình `stdio` MCP probe treo hoặc rò rỉ process con sau timeout.
- Không cho phép thao tác skill ghi/xóa ngoài danh sách root được phép hoặc xóa plugin/builtin skills.

---

## 4. Cổng kiểm tra hoàn thành
- `cd web && npx tsc --noEmit && npm run build` (0 error, cập nhật `web/dist/`).
- `cargo fmt --all -- --check` (0 diff).
- `cargo clippy --workspace --all-targets -- -D warnings` (0 warning, 0 error).
- `cargo test --workspace` (100% pass).
- `cargo build --bin agent-desk` (0 warning, 0 error).
- Cập nhật trạng thái hoàn thành **Extensions & MCP/Skills** trong `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`.
