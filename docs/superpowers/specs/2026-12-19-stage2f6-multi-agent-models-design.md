# Stage 2F-6 — Danh mục Model đa Agent & Model Picker (6 Agent) — Design Spec

**Ngày:** 2026-12-19
**Trạng thái:** Hoàn thành (Đã triển khai 2026-12-19)
**Phạm vi:** Nhịp thứ sáu của Chặng 2F (Đa Coding Agent): bổ sung `AgentModelCatalog`
theo từng agent (6 agent: **Antigravity**, **Cline**, **Grok Build/Cursor**, **Devin**,
**OpenCode**, **Codex**), khám phá song song có giới hạn thời gian, lưu cache trong
`state.db`, API `POST /api/models/refresh`, đồng bộ WebSocket, và mở khóa Model Picker +
nút Làm mới trên cả Desktop GPUI và Mobile PWA.

---

## 1. Bối cảnh & Mục tiêu

Sau nhịp 2F-5, cả 6 coding agent đã tạo/chạy phiên, streaming, duyệt quyền, Stop, lưu lịch
sử trong `state.db`, nhưng:
- `available_models` / `default_model_id` chỉ là một danh sách phẳng duy nhất, nên nếu
  Cline/OpenCode/Cursor/Devin phát `ModelsDiscovered` sẽ ghi đè danh sách của Antigravity.
- Chưa có cơ chế làm mới danh mục model theo từng agent (`agy models`, `opencode models`,
  `cursor/list_available_models`, `_cognition.ai/session/defaultConfigOptions`,
  Cline `session/new`, Codex `model/list` + fallback `~/.codex/models_cache.json`).
- UI Desktop GPUI và Mobile PWA vẫn đang khóa chọn model ở chế độ chỉ đọc cho 5 agent mới.

**Thành công của 2F-6:**
- Mỗi agent giữ danh mục model riêng trong `AgentModelCatalog` (không ghi đè lẫn nhau).
- Sự kiện `ModelsDiscovered` chỉ có `session_id` + `current_model_id` (`models: []`) cập
  nhật model đang dùng trên phiên mà không xóa danh mục hoặc đổi mặc định toàn cục.
- Làm mới model chạy song song qua `AgentRuntime::refresh_models`, chịu lỗi độc lập từng
  agent (agent lỗi/rỗng giữ nguyên cache cũ) và lưu vào `state.db` (`model_catalog`).
- `POST /api/models/refresh` trả `AgentModelCatalog`, cập nhật `GET /api/state` và đẩy
  `WsServerMessage::ModelsCatalogUpdated` về Mobile PWA + Desktop GPUI.
- Cả 6 agent đều mở khóa chọn model khi tạo phiên mới và trong phiên đang mở.

## 2. Phương án & Lựa chọn

| Phương án | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1:** Giữ danh sách phẳng `available_models` | Nhét chung model cả 6 agent vào một mảng. | Gãy tương thích Workflow/Branch (vốn chỉ Antigravity), ghi đè mặc định lẫn nhau. |
| **Cách 2 (Đã chọn):** `AgentModelCatalog` theo từng agent + discovery song song + cache `state.db` | Thêm `models_catalog` gồm 6 mảng riêng, giữ `available_models`/`default_model_id` phản chiếu riêng Antigravity để tương thích ngược. | Thêm một module nhỏ `model_catalog.rs` và trường `modelsCatalog` trên API/WS, đổi lại sạch sẽ, không làm gãy Workflow/Branch/Automation. |

## 3. Thiết kế chi tiết

### 3.1. `crates/core`
- **`acp/wire.rs`:**
  - `AgentModelInfo` thêm `provider: String` (`skip_serializing_if = "String::is_empty"`),
    `Default`, và alias `"default"` cho `is_default`.
  - Công khai và nâng cấp `parse_config_option_models`: ưu tiên `category == "model"` hơn
    `id`/`configId == "model"`, duyệt đệ quy mảng `options` lồng nhau, dedupe theo `value`,
    tách `provider` từ `entry.provider` hoặc tiền tố `<provider>/<model>`.
- **`acp/manager.rs`:**
  - `AcpEvent::ModelsDiscovered` thêm `agent_type: Option<AgentType>` (`skip_serializing_if = "Option::is_none"`).
  - `emit_models_discovered` cập nhật `cached_models` và gắn `agent_type`.
  - `ensure_session_model` phát `ModelsDiscovered { models: [], current_model_id: Some(target) }`
    sau khi đổi model thành công.
  - `AcpManager::discover_models(probe_workspace)` theo từng agent:
    - Antigravity: `agy models` (timeout 15s), fallback cache nếu lỗi/rỗng.
    - OpenCode: `opencode models` + đọc default từ `~/.config/opencode/opencode.jsonc`.
    - Cursor: RPC `cursor/list_available_models` `{}` (không gọi `session/new`).
    - Devin: RPC `_cognition.ai/session/defaultConfigOptions` `{ cwd }` (không gọi `session/new`).
    - Cline: RPC `session/new` `{ cwd, mcpServers: [] }` (+ ép `auto_approve=false` nếu bật).
    - Không spawn CLI khi `binary_path` là `None`.
- **`codex/client.rs` & `codex/manager.rs`:**
  - `CodexConfig` thêm `home_dir: Option<PathBuf>`.
  - `CodexManager::discover_models()`: thử RPC `model/list { limit: 100 }`; lỗi/rỗng thì
    fallback `~/.codex/models_cache.json` (`visibility == "list"`, sort `priority`).
  - `create_thread` / `run_send_prompt_worker` đọc `thread.model` (fallback `options.model`)
    và phát `ModelsDiscovered` (`models: []`, `current_model_id: Some(model)`) với
    `AgentType::Codex`.
- **`model_catalog.rs` (mới, không thêm dependency regex):**
  - `AgentModelCatalog` (`antigravity`, `opencode`, `codex`, `cline`, `cursor`, `devin`,
    `updated_at_ms`).
  - `merge_model_lists`, `set_models_for`, `merge_models_for`, `seed_missing_from`,
    `models_for`, `default_model_id_for`, `find_model`.
  - Lưu/đọc cache SQLite qua `SettingsStore` (`bucket = "model_catalog"`, `id = "default"`).
  - Pure parsers: `strip_ansi_escapes`, `parse_agy_models_output`, `strip_jsonc`,
    `read_default_opencode_model`, `parse_opencode_models_output`,
    `parse_cursor_available_models`, `parse_codex_models_list_response`,
    `read_cached_codex_models`.
  - `run_command_with_timeout` đọc stdout/stderr trên thread riêng tránh deadlock pipe buffer,
    kill tiến trình khi quá hạn.
- **`agent_runtime.rs`:**
  - Giữ `models_catalog: Mutex<AgentModelCatalog>` và `model_refresh_mu: Mutex<()>`.
  - Forwarder chặn `ModelsDiscovered`, suy `effective_agent`, cập nhật `models_catalog` khi
    `models` không rỗng và luôn gắn `agent_type: Some(effective_agent)`.
  - `models_catalog()`, `seed_models_catalog()`, `refresh_models(probe_workspace)` dùng
    `std::thread::scope` chạy song song.

### 3.2. `crates/server`
- **`live.rs`:** thêm `models_catalog`, `apply_models_catalog`, sửa `SessionCreated` suy
  `agent_type` từ prefix; `ModelsDiscovered` cập nhật `models_catalog` theo đúng agent, chỉ
  phản chiếu Antigravity sang `available_models` / `default_model_id`; thêm
  `WsServerMessage::Hello.models_catalog` và `WsServerMessage::ModelsCatalogUpdated`.
- **`routes.rs`:** thêm `ServerUiEvent::ModelsCatalogUpdated`, `StateResponse.models_catalog`,
  và route `POST /api/models/refresh`.
- **`runtime.rs`:** seed cache từ `state.db` khi khởi động, lưu lại mỗi khi nhận
  `ModelsDiscovered` có `models` không rỗng, thêm `EmbeddedServerHandle::update_models_catalog`.

### 3.3. `crates/app` (Desktop GPUI)
- **`state.rs`:** thêm `models_catalog`, `models_refreshing`, `models_refresh_error`; helper
  `active_composer_agent_type`, `models_for_agent`, `default_model_id_for_agent`,
  `apply_models_catalog`, `model_display_label_for_agent`; đổi agent draft xóa
  `draft_selected_model` và đóng popover.
- **`main.rs`:** seed cache vào `AgentRuntime` và `AgentDeskView`.
- **`view.rs`:** mở khóa `agent_model_locked` cho cả 6 agent (chỉ khóa `AgentType::Other`);
  bỏ cắt `model` khi gửi/xếp hàng cho 5 agent mới; nâng cấp `render_model_picker_popover`
  hiển thị theo agent + badge `provider` + nút `Làm mới`; xử lý
  `ServerUiEvent::ModelsCatalogUpdated`.

### 3.4. `web/` (Mobile PWA)
- **`types.ts` & `api.ts`:** thêm `provider`, `AgentModelCatalog`, `agentType` trong
  `modelsDiscovered`, `modelsCatalog` trong `StateResponse`/`hello`, message
  `modelsCatalogUpdated`, và `api.refreshModels()`.
- **`lib/agents.ts`:** `isModelReadOnlyAgent` trả `false` cho cả 6 agent;
  `buildCreateSessionAgentFields` gửi `model` cho cả 6 agent; bổ sung helper thuần
  `inferAgentTypeFromSessionId`, `modelsForAgent`, `defaultModelIdForAgent`,
  `mergeDiscoveredModelsIntoCatalog`, `formatModelOptionLabel`.
- **`App.tsx`, `NewSessionSheet.tsx`, `SessionDetail.tsx`:** đồng bộ `modelsCatalog`,
  mở khóa chọn model + nút `Làm mới` cho cả 6 agent; giữ nguyên Workflow/Automation/Branch
  dùng danh sách Antigravity.

## 4. Ngoài phạm vi 2F-6
- Cross-agent handoff giữa 6 agent và chuẩn hóa thứ tự tin nhắn (`message_order`) — để nhịp 2F-7.
- Mở khóa Workflow / Automation / Branch / Sub-session / `@` mention cho 5 agent mới.
- Import lịch sử phiên CLI có sẵn.
- Throttle ghi assistant `Update` vào `state.db`.
