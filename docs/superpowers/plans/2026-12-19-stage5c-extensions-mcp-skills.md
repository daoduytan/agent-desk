# Kế hoạch Triển khai Chặng 5C — Extensions (Custom Subagents, Skills & Model Bindings, MCP Servers & Probe)

- **Ngày:** 2026-12-19
- **Spec:** `docs/superpowers/specs/2026-12-19-stage5c-extensions-mcp-skills-design.md`
- **Nhánh Git:** `feat/stage5c-extensions-mcp-skills`

---

## Giai đoạn 1 — Lõi `crates/core/src/extensions/` (TDD)

1. **Models & Validation (`crates/core/src/extensions/models.rs`):**
   - Toàn bộ enum/struct domain & DTO (`ExtensionScope`, `ExtensionSyncState`, `ExtensionSyncTargets`, `ExtensionCLISyncEntry`, `ExtensionSyncStatus`, `ExtensionModelMode`, `ExtensionModelBinding`, `CustomSubagent`, `ManagedSkillOverlay`, `ExtensionSkillOrigin`, `ExtensionSkillRecord`, `MCPTransport`, `MCPServerRecord`, `SecretKVEntry`, `SecretKVInput`, `MCPServerPublic`, `MCPTestSummary`, `MCPToolInfo`, `MCPTestResult`, `ExternalSubagentItem`, `ExternalMCPItem`, `ExtensionsSnapshot`, `ExtensionsSummary`, `ManagedFileManifest`, `ExtensionsError`).
   - Validators & helpers: `validate_subagent_handle`, `validate_mcp_server_name`, `validate_skill_slug`, `validate_model_binding`, `derive_antigravity_subagent_tier`, `is_likely_secret_key`, `derive_project_mcp_env_var_name`, `skill_overlay_key`, `sanitize_mcp_server_public`, `build_subagent_hidden_context`, `parse_leading_subagent_mention`.
2. **SQLite Overlay Store (`crates/core/src/extensions/store.rs`):**
   - 4 bucket đọc read-only từ `hub.db` + 8 bucket đọc/ghi & tombstones trên `state.db`.
   - Ràng buộc uniqueness `(scope, scope_conflict_key, handle|name)` cho subagent và MCP server.
3. **JSONC & TOML Patchers (`jsonc_patch.rs`, `toml_patch.rs`):**
   - Vá `opencode.json(c)` giữ nguyên comments/trailing commas/sibling keys.
   - Vá `.codex/config.toml` bằng khối `# >>> agent-manager-managed-mcp >>>`, phát hiện unmanaged conflict, hỗ trợ `forceAdopt` và cô lập secret cho Project scope.
4. **Skills, Subagents & MCP Sync (`skills.rs`, `subagents.rs`, `mcp_sync.rs`):**
   - Khám phá/CRUD/nhân bản/symlink sync `SKILL.md` có kiểm tra path traversal & symlink escape.
   - Đồng bộ & khám phá external Custom Subagents (OpenCode/Codex/Antigravity/Claude).
   - Đồng bộ `.bak`/manifest, cô lập secret project-scope, nhập JSON/JSONC (`dryRun`/apply), khám phá external MCP (che secret).
5. **MCP Probe & Manager (`mcp_probe.rs`, `manager.rs`, `mod.rs`):**
   - `McpHttpTransport` trait + `probe_mcp_server` (`stdio` có `setpgid`/`killpg` + deadline; `http` hỗ trợ JSON/SSE + `Mcp-Session-Id`).
   - `ExtensionsManager` + `attach_skill_model_bindings` vào `SkillInfo.model_binding` trong `crates/core/src/skills.rs`.

---

## Giai đoạn 2 — Tích hợp `crates/server`

1. **`crates/server/src/extensions_bridge.rs`:** `ReqwestMcpHttpTransport` (chặn cross-origin redirect, giới hạn 256 KiB) + `ServerExtensionsNotifier`.
2. **`crates/server/src/extensions_routes.rs`:** 21 REST endpoint `/api/extensions/*` (auth, body limit 1 MiB, `spawn_blocking`, mapping mã lỗi chuẩn).
3. **`lib.rs`, `live.rs`, `routes.rs`, `runtime.rs`:**
   - Thêm `WsServerMessage::ExtensionsUpdated`, `ServerUiEvent::ExtensionsUpdated`.
   - Thêm `extensions: ExtensionsSummary` vào `StateResponse`.
   - Gọi `attach_skill_model_bindings` trong `GET /api/skills`.
   - Hỗ trợ `hiddenContext` tùy chọn trong `POST /api/sessions` và `POST /api/sessions/{id}/messages`.
   - Khởi tạo `ExtensionsManager` trong `runtime.rs` & expose `EmbeddedServerHandle::extensions()`.
4. **Integration Tests (`crates/server/tests/extensions_api.rs`):** auth, CRUD, secret masking, `preserveExisting`, JSON import, conflict/`forceAdopt`, HTTP probe mock, path traversal 403, `hiddenContext` validation.

---

## Giai đoạn 3 — Giao diện Mobile PWA (`web/`)

1. `web/src/types.ts`, `web/src/api.ts`, `web/src/lib/extensions.ts` (toàn bộ types, 21 API client functions, pure helpers).
2. `web/src/components/ExtensionsView.tsx` + `web/src/styles.css` (3 tab Subagents / Skills / MCP, scope filter, search, Rescan, modals tạo/sửa/nhân bản/import JSON/model binding/secret KV, inline MCP Test Result panel, Force Adopt).
3. Nối nút `Extensions` trên `SessionInbox.tsx`, hash route `/#/extensions[/tab]` + WS handler trong `App.tsx`, **SkillModelHint** + `@handle` subagent mention preview/hiddenContext trong `SessionDetail.tsx` và `NewSessionSheet.tsx`.

---

## Giai đoạn 4 — Giao diện Desktop GPUI (`crates/app`)

1. `crates/app/src/extensions_state.rs`: State thuần GPU-free + unit test đầy đủ (filter, modal drafts, secret KV preserve, skill model hint apply/undo, subagent `@handle` mention).
2. `crates/app/src/state.rs`: `ChatViewMode::Extensions`, `extensions: ExtensionsUiState`, composer hint/dismiss state, Spotlight `Cmd+K` actions.
3. `crates/app/src/extensions_view.rs` & `crates/app/src/view.rs`: Sidebar entry, màn hình 3 tab đầy đủ, modals tạo/sửa/import/test draft, sync WS/UI event `ExtensionsUpdated`, và Composer integration (Skill Picker model binding badge + hint pill/undo + `@handle` subagent preview bar & `hiddenContext`).

---

## Giai đoạn 5 — Xác minh & Hoàn tất

1. Chạy đầy đủ cổng kiểm tra:
   - `cd web && npx tsc --noEmit && npm run build`
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `cargo build --bin agent-desk`
2. Cập nhật lộ trình `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md` và `README.md`.
3. Commit sạch sẽ trên `feat/stage5c-extensions-mcp-skills` và merge vào `main`.
