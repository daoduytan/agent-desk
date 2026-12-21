# Cài đặt Coding Agents, Model mặc định & Khám phá Model chủ động — Design Spec

**Ngày:** 2026-12-21
**Trạng thái:** Đang chờ duyệt
**Phạm vi:** Nâng cấp toàn diện phần cài đặt **Coding Agents** (chọn agent mặc định, bật/tắt từng agent có guardrail, chọn model mặc định riêng cho từng agent) đồng bộ giữa Desktop GPUI và Mobile PWA, đồng thời sửa dứt điểm lỗi các agent (điển hình là Antigravity) không load được danh sách model trước khi gửi tin nhắn đầu tiên.

---

## 1. Bối cảnh & Nguyên nhân gốc

Người dùng cần một màn hình cài đặt Coding Agents thực sự dùng được để quản lý 6 agent tích hợp (`Antigravity`, `OpenCode`, `Codex`, `Cline`, `Grok Build / Cursor`, `Devin`), chọn **model mặc định** cho từng agent, và load được danh sách model hỗ trợ ngay mà không phải gửi tin nhắn thật.

Qua kiểm tra mã nguồn và chạy thử trực tiếp CLI `agy models` trên máy, nguyên nhân gốc của vấn đề gồm 4 điểm:

1. **Lỗi parser `agy models` ở chế độ non-TTY (piped stdout):** Khi `agent-desk` chạy `agy models` qua `Stdio::piped()`, `agy` xuất định dạng TSV ngăn cách bằng **1 ký tự Tab (`\t`)** (ví dụ `gemini-4-neon-high\tGemini Neon (High)`). Hàm `split_agy_model_line` trong `crates/core/src/model_catalog.rs` lại yêu cầu `ws_count >= 2`, khiến toàn bộ 18 dòng model bị loại bỏ và trả về danh sách rỗng.
2. **Không tự động refresh nền khi khởi động:** `main.rs` và `crates/server/src/runtime.rs` chỉ nạp cache từ `state.db` lúc mở app; nếu cache trống hoặc cũ, danh sách model chỉ xuất hiện khi người dùng bấm Refresh thủ công hoặc gửi tin nhắn (`session/new`).
3. **Nuốt toàn bộ lỗi discovery và thiếu fallback `probe_workspace`:** `AgentRuntime::refresh_models` bỏ qua mọi `Err(...)` của từng agent (`and_then(Result::ok).unwrap_or_default()`), nên người dùng không biết vì sao một agent trả rỗng. Ngoài ra, Cline và Devin trả rỗng ngay lập tức nếu `probe_workspace` là `None`.
4. **Không có fallback ACP khi lệnh CLI/RPC nhẹ thất bại:** Các agent dùng probe riêng (`agy models`, `opencode models`, `cursor/list_available_models`, `_cognition.ai/session/defaultConfigOptions`) chưa có nhánh fallback sang probe `session/new` không gửi prompt khi probe chính lỗi/trả rỗng.

Đồng thời, màn hình Settings hiện tại:
- Tab **Coding Agents** ở Desktop GPUI (`crates/app/src/remote_access_view.rs`) đang ở dạng chỉ đọc, hardcode `Antigravity` là Default, không có mục chọn model mặc định hay bật/tắt agent.
- Mobile PWA (`web/src/components/SettingsSheet.tsx`) chưa có mục Coding Agents.
- `default_model_id_for` hiện chỉ dựa vào cờ `is_default` từ CLI, chưa có cấu hình model mặc định do người dùng chọn và lưu riêng trong `state.db`.

---

## 2. Mục tiêu, Ngoài phạm vi & Anti-goals

### Mục tiêu
- **Load model chủ động & bền vững không cần gửi tin nhắn:**
  - Sửa `split_agy_model_line` nhận đúng cả định dạng TSV (`\t`) lẫn căn cột nhiều khoảng trắng (`>= 2` whitespace).
  - Tự động chạy refresh model nền 1 lần khi ứng dụng khởi động (không chặn UI hay quá trình bind server).
  - Bổ sung chuỗi fallback cho `probe_workspace` (`workspace phiên đang chọn` → `project đầu tiên` → `default_workspace_dir` → `home_dir`) để Cline/Devin không bị bỏ qua khi chưa mở phiên hoặc chưa đăng ký project.
  - Bổ sung nhánh fallback ACP `session/new` (chỉ đọc danh sách model, **không gửi prompt**) khi probe nhẹ của agent thất bại hoặc trả rỗng trong khi binary đã cài.
  - Báo cáo trạng thái khám phá chi tiết theo từng agent (`installed`, `binary_path`, `source`, `last_error`, `updated_at_ms`) thay vì nuốt lỗi.
  - Hỗ trợ Refresh toàn bộ các agent đang bật hoặc Refresh riêng từng agent.
- **Cài đặt Coding Agents bền vững (`state.db`), tách bạch với cache model:**
  - Chọn **Agent mặc định** cho phiên mới.
  - Bật/tắt từng agent tích hợp, chặn tắt agent mặc định hoặc agent đang có phiên `Running` / `WaitingPermission` (riêng Antigravity tính thêm Workflow run và Automation run đang chạy).
  - Khi một agent bị tắt: **chặn triệt để** mọi lượt gửi tin nhắn mới tới agent đó (kể cả trên các phiên cũ đang rảnh, tạo phiên mới, handoff, và queue); riêng khi Antigravity bị tắt, chặn luôn việc tạo/chạy các tính năng chỉ hỗ trợ Antigravity (**Branch**, **Sub-session**, **Workflow**, **Automation**).
  - Chọn **Model mặc định riêng cho từng agent** (hoặc `Auto (Agent default)` để quay về mặc định của agent). Lựa chọn của người dùng không bao giờ bị ghi đè khi refresh danh mục model.
  - Áp dụng model mặc định của người dùng thực sự xuống backend khi tạo phiên mới, handoff lần đầu sang agent đó, và cả **Workflow / Automation** khi để mục model trống ("Mặc định") đối với Antigravity.
- **Đồng bộ thời gian thực giữa Desktop GPUI và Mobile PWA:**
  - Giao diện cài đặt đầy đủ trên cả tab **Coding Agents** (Desktop GPUI) và **SettingsSheet** (Mobile PWA).
  - Đồng bộ qua HTTP API + WebSocket + `ServerUiEvent`.

### Ngoài phạm vi (Non-goals)
- Trình cài đặt CLI ngay trong app (`brew`/`npm`/`curl` runner, log drawer) — để tách thành chặng riêng nếu cần sau này.
- Theo dõi Quota / Usage / chi phí token theo từng hãng agent.
- Cho người dùng nhập tay đường dẫn binary hoặc tham số CLI tùy chỉnh (tiếp tục dùng các hàm `resolve_*_binary` sẵn có).
- Mở khóa Workflows / Automations / Branching / Sub-sessions cho 5 agent ngoài Antigravity.

### Anti-goals (Những điều tuyệt đối tránh)
- **Không bao giờ** gửi tin nhắn giả hoặc tạo phiên rác hiện lên hộp thư / lưu vào bảng session của `state.db` chỉ để lấy danh sách model.
- **Không để** lỗi của 1 agent làm mất cache cũ của agent đó hoặc chặn các agent khác hoàn tất refresh.
- **Không để** `refresh_models` ghi đè `default_models` mà người dùng đã chọn trong Settings.
- **Không phá vỡ** ranh giới phụ thuộc crate (`core` không phụ thuộc `gpui`/`axum`; `server` không phụ thuộc `gpui`) và không chạm vào `~/.agent-manager/hub.db`.

---

## 3. Ràng buộc kỹ thuật

- **Workspace & Ngôn ngữ:** Rust Edition 2024 (`crates/core`, `crates/server`, `crates/app`) + React/TypeScript (`web/`). Không thêm crate ngoài mới.
- **Lưu trữ:** Toàn bộ cấu hình mới lưu trong `~/.agent-desk/state.db` qua `SettingsStore` (`kv_records`).
- **Tương thích ngược API/WS:** Giữ nguyên các trường `availableModels`, `defaultModelId`, `modelsCatalog` trên `GET /api/state`, `WsServerMessage::Hello`, `WsServerMessage::ModelsCatalogUpdated`, và giữ tương thích phản hồi của `POST /api/models/refresh`.
- **An toàn kiểm thử & GPUI:** Tách logic thuần ra struct không phụ thuộc GPU; mọi probe CLI/RPC đều có timeout giới hạn (`DEFAULT_MODEL_DISCOVERY_TIMEOUT = 15s`); mọi mock TCP server trong test tuân thủ quy tắc non-blocking + deadline.

---

## 4. Phương án đã cân nhắc & Lựa chọn

| Phương án | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách A — Sửa gọn parser & cài đặt cơ bản** | Sửa parser `\t` cho `agy models`, thêm auto-refresh lúc mở app, fallback `probe_workspace`, thêm `CodingAgentSettings` cho Desktop + Mobile. | Làm nhanh, ít chạm lớp ACP; nhưng nếu CLI/RPC của agent nào lỗi hoặc đổi format về sau thì không có lớp fallback ACP và không thấy chi tiết lỗi từng agent. |
| **Cách B (Đã chọn) — Cách A + Discovery bền vững & báo trạng thái từng agent** | Toàn bộ Cách A, cộng thêm: tách riêng `CodingAgentSettings` khỏi `AgentModelCatalog`, trả trạng thái/lỗi theo từng agent + Refresh riêng từng agent, và fallback an toàn sang ACP `session/new` (không gửi prompt) khi probe nhẹ lỗi/trả rỗng. | Thêm một ít mã ở `crates/core` cho struct trạng thái và nhánh probe ACP cô lập, đổi lại xử lý triệt để cả Antigravity lẫn các agent khác, dễ chẩn đoán lỗi, và cấu hình người dùng không bao giờ bị cache ghi đè. |
| **Cách C — Full Go-parity Coding Agents Manager** | Toàn bộ Cách B + port thêm installer CLI trong app và hiển thị Quota/Usage từng hãng giống `../agent-manager`. | Phạm vi quá lớn, kéo theo nhiều logic đặc thù từng hãng và UI phức tạp, vượt xa nhu cầu hiện tại. |

**Lý do chọn Cách B:** Giải quyết tận gốc bài toán load model không cần gửi tin nhắn cho cả hiện tại và khi CLI thay đổi về sau, tách bạch sạch giữa cấu hình người dùng và cache khám phá, đồng thời giữ phạm vi gọn gàng.

---

## 5. Thiết kế chi tiết

### 5.1. `crates/core`

#### A. Module mới `crates/core/src/coding_agents.rs`
- Hằng số `INTEGRATED_CODING_AGENTS: [AgentType; 6]` theo thứ tự hiển thị thống nhất:
  `[Antigravity, OpenCode, Codex, Cline, Cursor, Devin]`.
- Struct `CodingAgentSettings` (Serialize/Deserialize `camelCase`, lưu ở `SettingsStore` bucket `"setting"`, key `"coding_agent_settings_v1"`):
  ```rust
  pub struct CodingAgentSettings {
      pub default_agent: AgentType,                    // mặc định: Antigravity
      pub disabled_agents: Vec<AgentType>,             // chỉ chứa agent tích hợp, không trùng, không chứa default_agent
      pub default_models: BTreeMap<String, String>,    // key = canonical agent key ("antigravity", "opencode", ...), value = model id đã trim
  }
  ```
- Quy tắc bất biến & chuẩn hóa (`normalize()`):
  - Nếu `default_agent` không thuộc 6 agent tích hợp, đưa về `Antigravity`.
  - Lọc `disabled_agents` chỉ giữ các agent tích hợp khác `default_agent` và loại trùng.
  - Lọc `default_models` chỉ giữ key thuộc 6 agent tích hợp và value khác rỗng sau khi `trim()`.
- Các hàm nghiệp vụ thuần:
  - `is_enabled(&self, agent: &AgentType) -> bool`: trả `true` cho 6 agent tích hợp nếu không nằm trong `disabled_agents`; `false` cho `Other(_)`.
  - `effective_default_agent(&self) -> AgentType`: trả `self.default_agent` nếu đang bật, ngược lại lấy agent đầu tiên đang bật trong `INTEGRATED_CODING_AGENTS` (fallback `Antigravity`).
  - `default_model_for(&self, agent: &AgentType) -> Option<&str>`: trả user override đã lưu (nếu có).
  - `resolve_effective_default_model(&self, catalog: &AgentModelCatalog, agent: &AgentType) -> Option<String>`:
    1. Nếu `default_models[agent]` có giá trị khác rỗng → trả giá trị đó.
    2. Ngược lại → trả `catalog.default_model_id_for(agent)`.
  - `set_default_agent(&mut self, agent: AgentType) -> Result<(), CodingAgentSettingError>`: từ chối nếu không phải agent tích hợp (`InvalidAgent`) hoặc đang bị tắt (`AgentDisabled`).
  - `set_agent_enabled(&mut self, agent: AgentType, enabled: bool, active_sessions: usize) -> Result<(), CodingAgentSettingError>`: khi `enabled == false`, từ chối nếu là `default_agent` (`CannotDisableDefault`) hoặc `active_sessions > 0` (`HasActiveSessions(active_sessions)`).
  - `set_default_model(&mut self, agent: &AgentType, model_id: Option<&str>) -> Result<(), CodingAgentSettingError>`: đặt hoặc xóa (`None` / rỗng) model mặc định của agent.
- Struct trạng thái khám phá theo từng agent:
  ```rust
  pub enum ModelDiscoverySource {
      None,
      Cli,
      Rpc,
      AcpSessionProbe,
      CacheFile,
      Cached,
  }

  pub struct AgentDiscoveryStatus {
      pub agent_type: AgentType,
      pub installed: bool,
      pub binary_path: Option<String>,
      pub source: ModelDiscoverySource,
      pub last_error: Option<String>,
      pub updated_at_ms: Option<i64>,
  }

  pub struct RefreshModelsResult {
      pub catalog: AgentModelCatalog,
      pub statuses: Vec<AgentDiscoveryStatus>,
  }
  ```
- Bổ sung trên `SettingsStore` (`crates/core/src/settings_store.rs`):
  - `get_coding_agent_settings(&self) -> Result<CodingAgentSettings, CoreError>` (trả default nếu chưa lưu; nếu payload hỏng thì log cảnh báo và trả default).
  - `set_coding_agent_settings(&self, settings: &CodingAgentSettings) -> Result<(), CoreError>` (luôn `normalize()` trước khi ghi).

#### B. Sửa parser `agy models` trong `crates/core/src/model_catalog.rs`
- Cập nhật `split_agy_model_line(line: &str)`:
  - Sau khi đọc token `id` (`[A-Za-z0-9][A-Za-z0-9._:/-]*`), duyệt toàn bộ khoảng trắng liền sau `id`, đếm `ws_count` và ghi nhận `has_tab` (`ch == '\t'`).
  - Chấp nhận dòng hợp lệ khi `has_tab || ws_count >= 2` (vẫn từ chối dòng chỉ có 1 dấu cách đơn như câu thông báo hoặc log).
- Bổ sung unit test cho:
  - Output TSV thực tế của `agy models` ở chế độ pipe (`gemini-4-neon-high\tGemini Neon (High)`).
  - Output căn cột TTY (`gemini-4-neon-high            Gemini Neon (High)`).
  - Dòng có spinner `\r` + ANSI escape + header `ID\tNAME`.
  - Dòng văn bản thường chỉ cách 1 space không bị nhận nhầm.

#### C. Nâng cấp `discover_models` & ACP fallback cô lập (`acp/manager.rs`, `codex/manager.rs`)
- Bổ sung `binary_path(&self) -> Option<&Path>` trên `AcpManager` và `CodexManager`.
- Thêm hàm helper `probe_models_via_acp_session_new(&self, workspace_path: &str, cancel: &AtomicBool) -> Result<AcpProbeModelsResult, CoreError>` (trả `{ models, probed_session_id }`) trong `acp/manager.rs`:
  - Gọi `ensure_process(&self.inner, cancel)` và `session/new` với `build_session_new_params(workspace_path)`.
  - Áp dụng guardrail an toàn tương tự phiên thật: nếu `forces_auto_approve_off()` (Cline) và `auto_approve == true` thì gửi `session/set_config_option auto_approve=false`; nếu Devin thì gọi `enforce_devin_safe_mode`.
  - **Không** phát `AcpEvent::SessionCreated`, **không** ghi vào `loaded_sessions` / `active_turns` / `session_projects`, **không** gửi prompt.
  - Parse model bằng `parse_acp_models(&res)` và trả kèm `probed_session_id` (nếu response có `sessionId`).
  - **Chống phiên rác cho Antigravity:** riêng khi `AgentType::Antigravity` buộc phải dùng nhánh fallback này (chỉ xảy ra khi `agy models` thất bại/rỗng), `AgentRuntime` lập tức ghi tombstone `deleted_session` vào `state.db` cho `probed_session_id` để `conversation_summaries.db` không bao giờ làm lộ phiên rỗng lên Inbox.
- Nâng cấp `AcpManager::discover_models_detailed(&self, probe_workspace: Option<&str>) -> Result<(Vec<AgentModelInfo>, ModelDiscoverySource), CoreError>` (giữ `discover_models` gọi lại hàm này để không gãy caller/test cũ):
  - Nếu `binary_path` là `None` → trả lỗi rõ ràng `"CLI binary not found"` (không spawn tiến trình).
  - **Antigravity:**
    1. Thử `discover_antigravity_models` (`agy models`, đã sửa parser `\t`). Nếu có kết quả không rỗng → merge với `cached_models`, trả `(merged, ModelDiscoverySource::Cli)`.
    2. Nếu lỗi hoặc rỗng và có `probe_workspace` → thử `probe_models_via_acp_session_new`. Nếu không rỗng → merge với `cached_models`, trả `(merged, ModelDiscoverySource::AcpSessionProbe)`.
    3. Nếu vẫn rỗng/lỗi → trả `Err(...)` (giữ nguyên cache cũ ở tầng `AgentRuntime`).
  - **OpenCode:** Thử `discover_opencode_models` (`Cli`) → fallback `probe_models_via_acp_session_new` (`AcpSessionProbe`) khi lỗi/rỗng và có `probe_workspace`.
  - **Cursor (Grok Build):** Thử `cursor/list_available_models` (`Rpc`) → fallback `probe_models_via_acp_session_new` (`AcpSessionProbe`) khi lỗi/rỗng và có `probe_workspace`.
  - **Devin:** Thử `_cognition.ai/session/defaultConfigOptions` (`Rpc`) với `probe_workspace` → fallback `probe_models_via_acp_session_new` (`AcpSessionProbe`) khi lỗi/rỗng.
  - **Cline:** Gọi `probe_models_via_acp_session_new` (`AcpSessionProbe`) với `probe_workspace` (trả lỗi rõ ràng nếu thiếu `probe_workspace`).
- Nâng cấp `CodexManager::discover_models_detailed(&self) -> Result<(Vec<AgentModelInfo>, ModelDiscoverySource), CoreError>`:
  - Thử `model/list` (`Rpc`) → fallback `~/.codex/models_cache.json` (`CacheFile`) → trả lỗi rõ ràng nếu cả hai thất bại (vẫn giữ cache cũ ở tầng `AgentRuntime`).

#### D. Nâng cấp `AgentRuntime` (`crates/core/src/agent_runtime.rs`)
- Lưu `discovery_statuses: Mutex<Vec<AgentDiscoveryStatus>>` khởi tạo đủ 6 agent từ `binary_path` của từng manager (nếu đã seed cache model từ `state.db`, đặt `source = Cached` cho agent có cache).
- Thêm:
  - `discovery_statuses(&self) -> Vec<AgentDiscoveryStatus>`
  - `refresh_models_with_options(&self, probe_workspace: Option<&str>, target_agent: Option<&AgentType>, enabled_agents: Option<&HashSet<AgentType>>) -> RefreshModelsResult`
  - `refresh_models_for_agent(&self, agent: &AgentType, probe_workspace: Option<&str>) -> RefreshModelsResult`
  - Giữ `refresh_models(&self, probe_workspace: Option<&str>) -> AgentModelCatalog` làm wrapper gọi `refresh_models_with_options(..., None, None).catalog` để tương thích ngược.
- Hành vi khi refresh:
  - Khi `target_agent` là `None`: chạy song song qua `std::thread::scope` cho mọi agent được bật (agent bị tắt sẽ bỏ qua probe và giữ nguyên trạng thái/cache).
  - Khi `target_agent` là `Some(agent)`: chỉ probe đúng 1 agent đó (kể cả khi đang mở Settings xem lại agent đã cài).
  - Với mỗi agent được probe:
    - Thành công và có model → cập nhật `models_catalog`, đặt `source`, `last_error = None`, `updated_at_ms = Some(now_ms)`, phát `AcpEvent::ModelsDiscovered` nếu danh sách đổi.
    - Lỗi hoặc rỗng → **giữ nguyên** danh sách model cũ trong `models_catalog`, ghi rõ `last_error = Some(reason)`, giữ `source = Cached` nếu còn cache cũ hoặc `None` nếu chưa có cache.

#### E. Đồng bộ độ ưu tiên model khi handoff (`crates/core/src/handoff.rs`)
- Mở rộng `DispatchSessionPromptRequest` thêm trường tùy chọn `settings_default_model: Option<String>` (ưu tiên thấp hơn lựa chọn tay và `model_by_agent`).
- Thứ tự độ ưu tiên nhất quán giữa cả Desktop và Server khi chạy `dispatch_session_prompt`:
  1. `req.model` (người dùng chọn tay cho lượt này).
  2. `existing_meta.model_for_agent(&target_agent)` (nếu phiên đa agent đã từng dùng `target_agent` trước đó, giữ đúng model phiên đang nhớ thay vì ghi đè về Settings) hoặc `session.model` (khi giữ nguyên agent hiện tại và `session.model` khác rỗng).
  3. `req.settings_default_model` (model mặc định của `target_agent` trong `CodingAgentSettings` — áp dụng khi handoff lần đầu sang agent mới trong phiên hoặc khi phiên cùng agent chưa có `session.model`).
  4. `None` (để backend tự dùng mặc định CLI).

---

### 5.2. `crates/server`

- **State & Khởi động (`live.rs`, `runtime.rs`):**
  - `LiveRuntimeState` bổ sung `coding_agent_settings: CodingAgentSettings` và `agent_discovery_statuses: Vec<AgentDiscoveryStatus>`.
  - `LiveRuntimeState::apply_coding_agent_settings(&mut self, settings: CodingAgentSettings)` cập nhật settings và tính lại `default_model_id` cho Antigravity bằng `settings.resolve_effective_default_model(&self.models_catalog, &AgentType::Antigravity)`.
  - `LiveRuntimeState::apply_models_catalog_with_statuses(&mut self, catalog, statuses)` cập nhật cả catalog, statuses và `default_model_id` (vẫn tôn trọng `coding_agent_settings`).
  - Khi khởi động embedded server (`start_embedded_server`):
    1. Đọc `CodingAgentSettings` từ `SettingsStore` và nạp vào `LiveRuntimeState`.
    2. Khởi tạo `agent_discovery_statuses` từ `acp.discovery_statuses()`.
    3. Spawn **1 tác vụ nền** chạy `refresh_models_with_options` (lọc theo các agent đang bật, dùng `probe_workspace` fallback chain `project đầu tiên → default_workspace_dir → home_dir`), lưu cache vào `state.db`, cập nhật `LiveRuntimeState`, phát `WsServerMessage::ModelsCatalogUpdated` và `ServerUiEvent::ModelsCatalogUpdated`. Tác vụ chạy hoàn toàn bất đồng bộ, không chặn quá trình start server hay mở cửa sổ Desktop.
  - Bổ sung trên `EmbeddedServerHandle`:
    - `update_coding_agent_settings(&self, settings: CodingAgentSettings)`
    - `update_models_catalog_with_statuses(&self, catalog: AgentModelCatalog, statuses: Vec<AgentDiscoveryStatus>)` (giữ `update_models_catalog` gọi lại với statuses hiện có).

- **WebSocket & UI Events (`live.rs`, `routes.rs`):**
  - `WsServerMessage::Hello`: thêm `coding_agent_settings: CodingAgentSettings` và `agent_discovery_statuses: Vec<AgentDiscoveryStatus>`.
  - `WsServerMessage::ModelsCatalogUpdated`: thêm `#[serde(default)] agent_discovery_statuses: Vec<AgentDiscoveryStatus>`.
  - Thêm `WsServerMessage::CodingAgentSettingsUpdated { coding_agent_settings: CodingAgentSettings, default_model_id: Option<String> }`.
  - `ServerUiEvent`:
    - Thêm `CodingAgentSettingsUpdated(CodingAgentSettings)`.
    - Cập nhật `ModelsCatalogUpdated { catalog: AgentModelCatalog, statuses: Vec<AgentDiscoveryStatus> }` (hoặc thêm trường `statuses`).

- **HTTP API (`routes.rs`):**
  - `GET /api/state`: bổ sung `codingAgentSettings` và `agentDiscoveryStatuses` vào `StateResponse`.
  - `GET /api/settings/coding-agents`: trả `{ settings, statuses, activeSessionCounts }` (map `agent -> usize` đếm phiên `Running`/`WaitingPermission` chưa xóa, không tính peer session; riêng `Antigravity` cộng thêm số Workflow run và Automation run đang chạy).
  - `POST /api/settings/coding-agents`: nhận JSON cập nhật (hỗ trợ gửi 1 hoặc nhiều trường trong cùng request):
    ```json
    {
      "defaultAgent": "codex",
      "agentEnabled": { "agentType": "cline", "enabled": false },
      "defaultModel": { "agentType": "antigravity", "modelId": "gemini-4-neon-high" }
    }
    ```
    - Kiểm tra guardrail với `activeSessionCounts` thực tế từ snapshot + `LiveRuntimeState` + Workflow/Automation runs đang hoạt động:
      - Tắt agent mặc định hoặc agent còn phiên (hoặc Workflow/Automation run đối với Antigravity) đang chạy → `409 Conflict` với `code` rõ ràng (`cannot_disable_default_agent` / `agent_has_active_sessions`) và thông báo dễ hiểu.
      - Đặt agent đang tắt làm mặc định → `409 Conflict` (`agent_disabled`).
      - Agent không hợp lệ → `400 Bad Request` (`unsupported_agent`).
    - Lưu `state.db`, cập nhật `LiveRuntimeState`, phát WS + `ServerUiEvent`, trả `{ settings, statuses, activeSessionCounts }`.
  - `POST /api/models/refresh`:
    - Chấp nhận body rỗng **hoặc** JSON `{ "agentType"?: "antigravity" | ... }` (tương thích ngược hoàn toàn với client cũ gọi không body).
    - Giải quyết `probe_workspace` theo chuỗi: `project đầu tiên trong workspace → default_workspace_dir trong state.db → home_dir`.
    - Phản hồi JSON giữ nguyên tất cả field của `AgentModelCatalog` ở top-level (`#[serde(flatten)]`) và kèm thêm `statuses: Vec<AgentDiscoveryStatus>` để tương thích ngược tuyệt đối.
  - **Áp dụng cài đặt vào tạo phiên, gửi tin nhắn, Workflow & Automation (`routes.rs`, `workflow_bridge.rs`, `automation_bridge.rs`):**
    - Trong `create_session`:
      - Khi `body.agent_type` rỗng và không phải branch/sub-session → dùng `coding_agent_settings.effective_default_agent()`.
      - Nếu `agent` đang bị tắt trong `coding_agent_settings` (bao gồm cả branch/sub-session khi Antigravity bị tắt) → trả `409 Conflict` (`code: "agent_disabled"`, message `"Coding agent is disabled in Settings"`).
      - Nếu `body.model` rỗng → tra `coding_agent_settings.default_model_for(&agent)`. Nếu người dùng có cấu hình model mặc định, truyền trực tiếp vào `StartSessionOptions.model`.
    - Trong `send_prompt` (bao gồm cả enqueue khi phiên đang bận, và kiểm tra lại trước khi dequeue):
      - Xác định `target_agent` (từ `body.agent_type` nếu handoff, hoặc agent hiện tại của phiên).
      - Nếu `target_agent` đang bị tắt (kể cả trên phiên cũ đang rảnh) → trả `409 Conflict` (`code: "agent_disabled"`, message `"Coding agent is disabled in Settings"`); nếu tin nhắn đã xếp hàng trước khi agent bị tắt thì hủy/bỏ sạch khi dequeue kèm thông báo thay vì dispatch vào agent đã tắt.
      - Truyền `req.model` (chỉ khi người dùng chọn tay) và `settings_default_model: coding_agent_settings.default_model_for(&target_agent)` vào `handoff::dispatch_session_prompt` để giữ nguyên `model_by_agent` khi quay lại agent cũ trong phiên và áp dụng Settings default khi handoff lần đầu.
    - Trong **Workflow** (`workflow_bridge.rs`, các route khởi chạy workflow) và **Automation** (`automation_bridge.rs`, các route chạy tay & scheduler tick):
      - Khi Antigravity đang bị tắt: từ chối khởi chạy Workflow/Automation qua HTTP với `409 Conflict` (`code: "agent_disabled"`); với tick hẹn giờ tự động (scheduler) khi Antigravity bị tắt thì ghi nhận bỏ qua/lỗi rõ ràng và không gửi prompt sang Antigravity.
      - Khi bước Workflow hoặc Automation job để trống model (`None` / rỗng) và Antigravity đang bật: tự động điền `coding_agent_settings.default_model_for(&AgentType::Antigravity)` vào `WorkflowSendPromptParams.model` (nhất quán 100% với nhãn `Mặc định (<defaultModelId>)` trên UI).

---

### 5.3. `crates/app` (Desktop GPUI)

- **State thuần (`state.rs`, `remote_access_state.rs`):**
  - `WorkspaceState` bổ sung:
    - `coding_agent_settings: CodingAgentSettings`
    - `agent_discovery_statuses: Vec<AgentDiscoveryStatus>`
    - `refreshing_agent: Option<AgentType>` (spinner riêng cho 1 agent; `models_refreshing` cho Refresh All)
  - Helper thuần (có unit test đầy đủ):
    - `default_model_id_for_agent(&self, agent)` → ưu tiên `coding_agent_settings.resolve_effective_default_model(&self.models_catalog, agent)` (fallback `self.default_model_id` cho Antigravity nếu catalog trống).
    - `begin_new_session_draft()` → lấy `agent_type` từ `self.coding_agent_settings.effective_default_agent()` (giữ `Antigravity` cho sub-session và branch).
    - `is_agent_enabled(&self, agent)`, `enabled_agents(&self)`, `active_session_count_for_agent(&self, agent)` (riêng Antigravity cộng thêm Workflow/Automation runs đang chạy), `can_disable_agent(&self, agent) -> Result<(), String>`.
    - `discovery_status_for(&self, agent) -> Option<&AgentDiscoveryStatus>`.
  - `RemoteAccessModalState` bổ sung:
    - `open_agent_model_picker: Option<AgentType>` (agent đang mở dropdown chọn model mặc định trong tab Coding Agents).
    - `agent_settings_error: Option<String>`.

- **Giao diện Settings → Coding Agents (`remote_access_view.rs`):**
  - Thanh đầu trang: số agent đang bật / tổng số agent đã cài binary, nút **Refresh All** (hiện `Scanning...` khi đang quét).
  - Banner lỗi nhỏ nếu `agent_settings_error` khác `None`.
  - Danh sách 6 agent tích hợp (mỗi agent 1 block gọn gàng, ngăn cách bằng `border_hairline`):
    - **Dòng chính:** Logo agent, tên agent, badge `Default` (hoặc nút `Set Default` khi đang bật và chưa phải mặc định), nút Refresh riêng cho agent đó (icon `RefreshCw`), và công tắc bật/tắt (`Toggle`). Khi không thể tắt (đang là mặc định hoặc còn phiên đang chạy), công tắc ở trạng thái khóa kèm dòng giải thích ngắn gọn.
    - **Dòng trạng thái binary & discovery:** chấm trạng thái (xanh nếu đã cài & có model, vàng nếu đã cài nhưng chưa có model/có lỗi, xám nếu chưa tìm thấy binary) + nhãn `"Installed"` (kèm đường dẫn rút gọn) hoặc `"CLI not found"` + số lượng model (`"18 models"` / `"No models yet"`). Nếu `last_error` tồn tại, hiển thị dòng lỗi ngắn màu `status_danger` ngay bên dưới để chẩn đoán tức thì.
    - **Dòng Default Model:** nhãn `"Default model"` + nút dropdown hiện model đang cấu hình (`"Auto (Agent default)"` hoặc tên model người dùng chọn; nếu model đã lưu không còn trong danh sách hiện tại thì hiện kèm nhãn `(saved)`). Khi click sẽ mở danh sách cuộn ngay bên dưới gồm lựa chọn `Auto (Agent default)` và toàn bộ model đã khám phá của agent đó (kèm badge `provider` nếu có).

- **Composer, Agent/Model Picker & Khởi động (`view.rs`, `main.rs`):**
  - `AgentDeskView::new`: nạp `coding_agent_settings` từ `SettingsStore` và `agent_discovery_statuses` từ `AgentRuntime`. Nếu embedded server không chạy (lỗi bind), Desktop tự kích hoạt 1 lần refresh nền; nếu embedded server đang chạy, nhận kết quả refresh khởi động qua `ServerUiEvent::ModelsCatalogUpdated` để không probe trùng 2 lần.
  - `render_unified_agent_model_popover`: tab bar chọn agent chỉ hiển thị các agent đang bật (nếu phiên đang mở thuộc agent đã bị tắt trước đó thì vẫn hiển thị nhãn agent hiện tại để người dùng thấy rõ và chuyển sang agent đang bật). Dòng `Default` trong model picker hiển thị rõ tên model mặc định hiệu lực (từ Settings hoặc CLI).
  - **Chặn triệt để agent bị tắt trên Desktop:**
    - Khi đang mở phiên (kể cả phiên rảnh) có agent đang bị tắt và người dùng chưa chọn handoff sang agent đang bật: hiển thị banner cảnh báo rõ ràng ngay phía trên composer (*"Agent này đang bị tắt trong Settings — bật lại hoặc chuyển sang agent khác để tiếp tục chat"*) và chặn submit + chặn dequeue/dispatch tin nhắn xếp hàng vào agent đã tắt.
    - Khi gọi `dispatch_session_prompt` từ Desktop: chỉ truyền `req.model` nếu người dùng thực sự chọn model riêng cho phiên/lượt đó, còn model mặc định của Settings truyền qua `settings_default_model` để nhất quán với Server (không ghi đè `model_by_agent`).
    - Khi Antigravity đang bị tắt: chặn tạo **Branch**, **Sub-session**, chạy **Workflow**, và chạy **Automation** trên Desktop với thông báo rõ ràng.
  - Các handler mới (`handle_set_default_agent`, `handle_toggle_agent_enabled`, `handle_set_agent_default_model`, `handle_refresh_models_for_agent`) cập nhật `SettingsStore`, `self.state`, và gọi `server_handle` để đồng bộ ngay xuống Mobile PWA.

---

### 5.4. `web/` (Mobile PWA)

- **`types.ts` & `api.ts`:**
  - Thêm `CodingAgentSettings`, `AgentDiscoveryStatus`, `ModelDiscoverySource`, cập nhật `StateResponse` và `WsServerMessage`.
  - Thêm `updateCodingAgentSettings(...)` gọi `POST /api/settings/coding-agents`.
  - Nâng cấp `refreshModels(agentType?: SelectableAgentType)` nhận optional `agentType` và đọc được cả `statuses` từ response.
- **`lib/agents.ts`:**
  - Nâng cấp `defaultModelIdForAgent(catalog, agentType, fallbackDefaultModelId, codingAgentSettings)` theo đúng thứ tự ưu tiên: `codingAgentSettings.defaultModels[agentType]` → `catalog isDefault` → `fallbackDefaultModelId`.
  - Thêm helper thuần `isAgentEnabled`, `effectiveDefaultAgent`, `enabledAgentOptions` (có unit test trong `web/tests/agents.test.ts`).
- **`App.tsx`:**
  - Quản lý state `codingAgentSettings` và `agentDiscoveryStatuses`, hydrate từ `GET /api/state` và WS `hello`, cập nhật realtime theo `codingAgentSettingsUpdated` và `modelsCatalogUpdated`.
- **`SettingsSheet.tsx`:**
  - Bổ sung mục **Coding Agents** với nút Refresh All + danh sách 6 agent:
    - Tên, icon, badge `Mặc định` / nút `Đặt mặc định`, công tắc bật/tắt (khóa khi là mặc định hoặc có phiên đang chạy, kèm lý do).
    - Trạng thái binary (`Đã cài` / `Chưa tìm thấy CLI`), số model, dòng lỗi discovery (nếu có) và nút Refresh riêng từng agent.
    - `<select>` chọn **Model mặc định** (`Tự động (mặc định của agent)` + danh sách model đã load; nếu model đã lưu chưa nằm trong catalog thì vẫn thêm `<option>` giữ giá trị đã lưu).
- **`NewSessionSheet.tsx`, `SessionDetail.tsx`, `WorkflowsView.tsx` & `AutomationSchedulesTab.tsx`:**
  - Khi mở `NewSessionSheet` cho phiên mới (không phải sub-session), khởi tạo `agentType` bằng `effectiveDefaultAgent(codingAgentSettings)`.
  - Chỉ cho chọn các agent đang bật; hiển thị model mặc định hiệu lực trong `<select>` model; khi gửi không chọn override thì truyền model mặc định của user (và server cũng bảo đảm áp dụng nếu rỗng).
  - Trong `SessionDetail.tsx`: nếu agent mục tiêu hiện tại của phiên đang bị tắt, hiện banner cảnh báo và khóa nút gửi cho đến khi người dùng bật lại agent trong Settings hoặc chuyển sang agent đang bật ngay tại picker.
  - Khi Antigravity đang bị tắt: ẩn/khóa nút tạo Branch, Sub-session, chạy Workflow và chạy Automation kèm thông báo ngắn rằng cần bật lại Antigravity trong Settings. Nhãn `Mặc định (<defaultModelId>)` trên các sheet Workflow/Automation tự động khớp với model mặc định Antigravity đang lưu trong Settings.

---

## 6. Các quyết định thiết kế đã chốt & Phần để lại cho người triển khai

### Quyết định thiết kế (tự chốt hợp lý — nhờ người dùng kiểm tra khi đọc)
- **Workflow & Automation thừa kế model mặc định Antigravity:** Khi step Workflow hoặc Automation job để trống model ("Mặc định"), tự động áp dụng `coding_agent_settings.default_model_for(&Antigravity)` — nhất quán 100% với nhãn `Mặc định (<defaultModelId>)` đã hiển thị trên UI Mobile PWA và cho phép quản lý mặc định Antigravity tại 1 nơi duy nhất.
- **Bảo toàn `model_by_agent` khi handoff quay lại agent cũ trong cùng phiên:** Nếu một phiên đa agent đã từng dùng Codex với model X, sau đó chuyển sang Antigravity rồi quay lại Codex mà không chọn model tay, giữ nguyên model X đã nhớ trong phiên thay vì ghi đè bằng Settings default; Settings default chỉ áp dụng khi handoff lần đầu sang agent đó (hoặc phiên cùng agent chưa có `session.model`). Desktop và Server cùng đi qua `DispatchSessionPromptRequest.settings_default_model` để không bị lệch hành vi.
- **Chống phiên rác khi Antigravity dùng fallback ACP `session/new`:** Với Antigravity, `agy models` (sau khi sửa parser `\t`) luôn là nguồn chính (nhanh, không ghi phiên mới lên đĩa). Chỉ khi `agy models` lỗi hoặc trả rỗng mới chạy fallback `agy acp` `session/new`, và `AgentRuntime` lập tức ghi tombstone `deleted_session` vào `state.db` cho `probed_session_id` để `conversation_summaries.db` không bao giờ làm hiện phiên trống trên Inbox.
- **Tránh probe trùng khi khởi động:** Khi embedded server chạy bình thường, chỉ server thực hiện 1 lần background startup refresh rồi đẩy kết quả sang cả WS và Desktop UI; Desktop chỉ tự chạy startup refresh khi embedded server không khởi động được.
- **Chuỗi fallback `probe_workspace`:** `workspace phiên đang chọn (Desktop) → project đầu tiên → default_workspace_dir → home_dir`, đảm bảo Cline và Devin luôn có `cwd` hợp lệ để probe.
- **Giữ model đã lưu khi tạm vắng khỏi catalog:** Nếu người dùng chọn model X rồi lần refresh sau danh sách tạm trống hoặc đổi tên, không tự xóa `default_models[agent]` — hiển thị `(saved)` trong Settings để người dùng chủ động đổi hoặc chuyển về `Auto`.

### Phần để lại cho người triển khai (Builder)
- Bố cục chi tiết pixel/spacing và styling trong `remote_access_view.rs` và `web/src/styles.css` (tuân thủ `ThemeTokens` và hệ thống CSS hiện có).
- Cách rút gọn hiển thị đường dẫn binary dài trên UI (ví dụ thay `$HOME` bằng `~`).
- Phân tách chi tiết các commit / bước TDD trong kế hoạch triển khai (`writing-plans`).
- Viết đầy đủ unit test và integration test cho cả 4 lớp (`crates/core`, `crates/server`, `crates/app`, `web/tests/`).
