# Thiết kế Nhịp 2C-1 — Composer nâng cao cho Antigravity (Message Queue + Model Picker + Skill Picker)

- **Ngày:** 2026-12-14
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu:** `../agent-manager/internal/node/antigravity/{acp.go,skills.go}`, `../agent-manager/web/src/components/chat/ComposerQueueStrip.tsx`, `../agent-manager/web/src/components/{AgentModelPicker.tsx,SkillPicker.tsx}`
- **Phạm vi:** Nhịp **2C-1** trong Chặng 2 (`2A Antigravity ACP + Composer` ✓ → `2B Git Diff` ✓ → **`2C-1 Queue + Model Picker + Skill Picker`** → `2C-2 Đa Agent` → `2D Hooks + Question Wizard + Auto-Approve`).

---

## 1. Mục tiêu & Lý do (Intent & Why)

Ở Nhịp 2A, khi Antigravity đang chạy một turn, ô Composer bị khóa cứng khiến người dùng phải ngồi chờ xong mới gõ được lệnh tiếp theo; đồng thời chưa thể đổi model của phiên hoặc gọi nhanh các skill/lệnh `/...` đã cài. Nhịp **2C-1** hoàn thiện trải nghiệm soạn thảo hằng ngày cho Antigravity ngay trên nền ACP hiện có (**0 dependency ngoài mới**, giữ `~/.agent-manager/hub.db` **100% read-only**):
- **Message Queue (Hàng chờ tin nhắn):** cho phép gõ và xếp hàng tin nhắn kế tiếp ngay trong lúc Antigravity đang trả lời, tự động gửi nối tiếp khi turn hiện tại hoàn tất thành công, và tự động tạm dừng (giữ nguyên hàng chờ) nếu người dùng bấm **Dừng** hoặc turn gặp lỗi.
- **Model Picker:** tự động khám phá danh sách model từ response `session/new` và `session/load` của `agy acp` (`availableModels` + `currentModelId`), hiển thị bộ chọn model ngay trên thanh Composer và gửi `session/set_model` trước `session/prompt` khi người dùng chọn model khác.
- **Skill Picker:** quét danh sách skill đã cài (global, plugins, builtin, workspace `.agents/skills` / `.claude/skills` / `.opencode/skills`, cùng 10 lệnh slash chuẩn của Antigravity), chọn nhanh để chèn `/<skill> ` vào ô Composer.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **`crates/core` — Mở rộng ACP Model + Bộ quét Skill (`std`-only, 0 dependency ngoài mới):**
  - `crates/core/src/acp/wire.rs`:
    - Thêm `AgentModelInfo { id: String, name: String, is_default: bool }` và `ParsedAcpModels { models: Vec<AgentModelInfo>, current_model_id: Option<String> }`.
    - Thêm `parse_acp_models(result: &Value) -> ParsedAcpModels` (trích `models.availableModels` + `models.currentModelId`, khử trùng theo `modelId`, fallback `name = id` nếu rỗng, gắn `is_default = current_model_id == Some(id)`).
    - Thêm `build_session_set_model_params(session_id: &str, model_id: &str) -> Value` (`{"sessionId": ..., "modelId": ...}`).
  - `crates/core/src/acp/manager.rs`:
    - Mở rộng `AcpEvent` thêm `ModelsDiscovered { session_id: Option<String>, models: Vec<AgentModelInfo>, current_model_id: Option<String> }`.
    - Theo dõi `session_models: HashMap<String, String>` (model hiện hành của từng phiên trên tiến trình `agy acp` hiện tại; tự động xóa sạch khi tiến trình con khởi động lại).
    - Giữ nguyên `start_session(workspace_path, prompt)` và `send_prompt(session_id, workspace_path, prompt)` (gọi ủy quyền với `model = None` để không phá các test hiện có), đồng thời bổ sung `start_session_with_model(workspace_path, prompt, model: Option<String>)` và `send_prompt_with_model(session_id, workspace_path, prompt, model: Option<String>)`:
      - Sau `session/new` hoặc `session/load`, parse `models` từ response, cập nhật `session_models[session_id]` nếu có `current_model_id`, và phát `AcpEvent::ModelsDiscovered` nếu có model hoặc `current_model_id`.
      - Trước khi gọi `session/prompt`, nếu `model` được chỉ định (`trimmed != ""`) và khác với `session_models[session_id]`, gọi `session/set_model` (hỗ trợ hủy qua `cancel_flag`, timeout `ACP_HANDSHAKE_TIMEOUT`) và cập nhật `session_models[session_id]` khi thành công.
  - `crates/core/src/skills.rs`:
    - Thêm `SkillInfo { name: String, description: String, source: String, path: String, workspace_path: String }`.
    - `parse_skill_frontmatter(content: &str, fallback_name: &str) -> SkillInfo`: parse YAML frontmatter `--- ... ---` (`name:`, `description:` dạng 1 dòng hoặc block scalar `|`, `|-`, `|+`, `>`, `>-`, `>+`, cắt mô tả tối đa 95 ký tự + `"..."` an toàn UTF-8).
    - `discover_installed_skills(home_dir: Option<&Path>, workspace_paths: &[PathBuf]) -> Vec<SkillInfo>`: quét đúng thứ tự ưu tiên của `skills.go` (global `~/.gemini/config/skills`, `~/.agents/skills`, `~/.claude/skills`, `~/.codex/skills`, `~/.config/opencode/skills` → plugins `~/.gemini/config/plugins/*/skills` → builtin `~/.gemini/antigravity/builtin/skills` → workspace `.agents/skills`, `.claude/skills`, `.opencode/skills` → 10 slash command mặc định), khử trùng theo `(workspace_path, name)` không phân biệt hoa/thường, sắp xếp theo `(name, workspace_path)`.
    - `skills_for_workspace(all_skills: &[SkillInfo], workspace_path: &str) -> Vec<&SkillInfo>`: trả về toàn bộ skill global (`workspace_path.is_empty()`) + skill thuộc đúng `workspace_path` của phiên/nháp đang mở (ưu tiên skill workspace nếu trùng tên với global).
- **`crates/app` — Hàng chờ tin nhắn, Model Picker & Skill Picker trong `WorkspaceState` + `AgentDeskView`:**
  - **Message Queue (`WorkspaceState` + `AgentDeskView`):**
    - Thay `ComposerEligibility::DisabledBusyLocalTurn` bằng `ComposerEligibility::QueueWhileBusy` (ô Composer vẫn nhập được khi phiên đang chạy turn cục bộ!).
    - Thêm `QueuedPrompt { id: u64, prompt: String, model: Option<String> }` và `queued_prompts: HashMap<String, VecDeque<QueuedPrompt>>`.
    - Thao tác thuần trong `WorkspaceState`: `enqueue_prompt`, `pop_next_queued_prompt`, `take_queued_prompt_by_id`, `remove_queued_prompt`, `clear_queued_prompts`, `queued_prompts_for_active`.
    - Tự động xả hàng chờ: khi `AcpEvent::TurnCompleted { session_id, cancelled, error }` đến với `!cancelled && error.is_none()`, nếu hàng chờ của `session_id` không rỗng thì pop phần tử đầu và tự gửi ngay (`acp.send_prompt`); nếu `cancelled || error.is_some()` thì **tạm dừng** (giữ nguyên hàng chờ).
    - Giao diện **Queue Strip** nằm gọn ngay trên thanh Composer (giới hạn `max_h(px(140.0)).overflow_y_scroll()`): hiện tiêu đề `Hàng chờ (N) · Tự gửi khi xong` (hoặc `· Đang tạm dừng`), nút `Xóa hết` khi `N > 1`, từng mục có số thứ tự, nội dung cắt gọn, badge model (nếu có), nút **`Gửi ngay`** (chỉ hiện khi đang tạm dừng), **`Sửa`** (đưa ngược text + model về Composer), và **`Xóa`**.
    - Thanh nút hành động của Composer: khi `QueueWhileBusy` hiển thị song song nút **`Xếp hàng`** (Enter cũng xếp hàng) và nút **`Dừng`** (hủy turn đang chạy).
  - **Model Picker (`WorkspaceState` + `AgentDeskView`):**
    - `WorkspaceState` lưu `available_models: Vec<AgentModelInfo>`, `default_model_id: Option<String>`, `selected_model_by_session: HashMap<String, String>`, `draft_selected_model: Option<String>`, và cờ đóng/mở `model_picker_open: bool`.
    - Khi nhận `AcpEvent::ModelsDiscovered`: cập nhật `available_models` (nếu không rỗng), `default_model_id`, và nếu phiên chưa có lựa chọn tay thì ghi `current_model_id`.
    - Khi chưa có danh sách từ ACP, vẫn hiển thị model đã lưu của phiên (`session.model`, đã được `workspace.rs` hợp nhất sẵn từ `model_by_agent`) hoặc `"Mặc định (ACP)"`; khi đã khám phá được `available_models`, bấm chip Model ngay trên thanh công cụ Composer để mở danh sách chọn model.
  - **Skill Picker (`WorkspaceState` + `AgentDeskView` + `ComposerView`):**
    - Quét skill nền (`cx.background_executor()`) lúc khởi động và khi `Cmd+R` (`reload()`), lưu vào `installed_skills: Vec<SkillInfo>`.
    - Bấm nút **`/ Skill`** trên thanh công cụ Composer (cạnh chip Model) để mở/đóng bảng chọn skill (lọc theo workspace hiện tại, có cuộn `max_h(px(220.0)).overflow_y_scroll()`, đóng khi chọn xong hoặc bấm lại).
    - Chọn 1 skill sẽ gọi `ComposerView::insert_skill_command(&skill.name, cx)` chèn `/<name> ` vào đầu hoặc vị trí con trỏ (không trùng nếu đầu prompt đã có `/<name> `) và focus lại ô Composer!

### Non-Goals (Nhịp 2C-1)
- Chưa đính kèm ảnh/tệp (`PromptAttachment` / paste ảnh / file chooser) — để riêng sau khi 2C-1 ổn định để giữ diff gọn.
- Chưa mở ghi `~/.agent-manager/hub.db` (hàng chờ & lựa chọn model trong 2C-1 sống trong bộ nhớ của phiên ứng dụng, tương tự `streaming_turns` ở 2A).
- Chưa có các adapter đa agent (Codex, OpenCode, Cline, Grok Build, Devin) — sang Nhịp 2C-2.
- Chưa có `ApplySkillModelOverlays` từ extension settings (chưa có màn Extensions ở Chặng 5) hay quét Codex plugin cache nâng cao.

### Anti-Goals
- **Không thêm dependency ngoài mới** (`Cargo.toml` và `Cargo.lock` giữ nguyên 100%).
- **Không block GPUI UI thread:** quét `discover_installed_skills` trên đĩa và mọi gọi `session/set_model` / `session/prompt` chạy hoàn toàn ở background thread.
- **Không tự gửi hàng chờ sau lỗi hoặc hủy:** khi người dùng bấm `Dừng` hoặc turn lỗi, tuyệt đối không tự pop/gửi mục kế tiếp để tránh agent chạy tiếp trên trạng thái hỏng.
- **Không để popup Model/Skill hay Queue Strip đẩy Composer ra khỏi cửa sổ:** mọi panel mở phía trên Composer đều phải có `max_h` + `overflow_y_scroll()` và tự đóng khi đổi phiên hoặc chuyển chế độ.

---

## 3. Ràng buộc kỹ thuật & Dependencies

- **0 dependency ngoài mới:** giữ nguyên `Cargo.toml` và `Cargo.lock`.
- **Chiều phụ thuộc `AGENTS.md`:** `crates/core` không phụ thuộc `gpui`; `crates/server` giữ nguyên; `~/.agent-manager/hub.db` chỉ đọc 100%.
- **An toàn & Không panic:** không `unwrap()`/`expect()` trong code sản phẩm; cắt chuỗi UTF-8 an toàn theo `char` boundary; số học an toàn (`saturating_add`).
- **4 cổng `AGENTS.md`:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` đều 0 error, 0 warning.

---

## 4. Thiết kế chi tiết

### 4.1. `crates/core` — ACP Model Support & Skills Discovery

1. **`crates/core/src/acp/wire.rs`:**
   - `pub struct AgentModelInfo { pub id: String, pub name: String, pub is_default: bool }`
   - `pub struct ParsedAcpModels { pub models: Vec<AgentModelInfo>, pub current_model_id: Option<String> }`
   - `pub fn parse_acp_models(result: &Value) -> ParsedAcpModels`:
     - Đọc `result.get("models")`, lấy `currentModelId` (trim, rỗng → `None`), lặp `availableModels` lấy `modelId` (khử trùng giữ thứ tự đầu tiên), `name` (fallback về `modelId` nếu rỗng), gắn `is_default = current_model_id.as_deref() == Some(id.as_str())`.
   - `pub fn build_session_set_model_params(session_id: &str, model_id: &str) -> Value`.
2. **`crates/core/src/acp/manager.rs`:**
   - Thêm `AcpEvent::ModelsDiscovered { session_id: Option<String>, models: Vec<AgentModelInfo>, current_model_id: Option<String> }`.
   - Thêm `session_models: HashMap<String, String>` trong `ManagerState` (xóa sạch khi `proc` mới được khởi tạo hoặc `on_exit` cho `proc_seq` hiện tại).
   - Giữ `start_session` / `send_prompt` làm wrapper gọi `start_session_with_model(..., None)` / `send_prompt_with_model(..., None)` để tương thích ngược 100% với bộ test hiện tại; bổ sung `start_session_with_model(&self, workspace_path: String, prompt: String, model: Option<String>)` và `send_prompt_with_model(&self, session_id: String, workspace_path: String, prompt: String, model: Option<String>)`:
     - Trong `run_start_session_worker`: sau `session/new`, gọi `parse_acp_models(&new_res)`; nếu có `current_model_id`, lưu vào `state.session_models`; nếu `!models.is_empty() || current_model_id.is_some()`, phát `AcpEvent::ModelsDiscovered`. Sau đó gọi `ensure_session_model(...)` trước `session/prompt`.
     - Trong `run_send_prompt_worker`: nếu vừa gọi `session/load`, gọi `parse_acp_models(&load_res)`, cập nhật `state.session_models`, phát `AcpEvent::ModelsDiscovered`. Sau đó gọi `ensure_session_model(...)` trước `session/prompt`.
     - `ensure_session_model`: kiểm tra `target = model.trim()`; nếu rỗng hoặc bằng `state.session_models.get(session_id)` thì bỏ qua; ngược lại gọi `proc.call_with_cancel("session/set_model", build_session_set_model_params(session_id, target), cancel_flag, ACP_HANDSHAKE_TIMEOUT)` và cập nhật `state.session_models` khi thành công (nếu lỗi `set_model` thì kết thúc turn với `TurnCompleted { cancelled, error }` rõ ràng).
3. **`crates/core/src/skills.rs` (và `pub mod skills;` trong `crates/core/src/lib.rs`):**
   - `pub struct SkillInfo { pub name: String, pub description: String, pub source: String, pub path: String, pub workspace_path: String }`
   - `pub fn parse_skill_frontmatter(content: &str, fallback_name: &str) -> SkillInfo` (hỗ trợ cả `\r\n` và `\n`, single-line và YAML block scalars `|`/`>`/`|-`/`>-`/`|+`/`>+`, cắt 95 chars + `"..."`).
   - `pub fn discover_installed_skills(home_dir: Option<&Path>, workspace_paths: &[PathBuf]) -> Vec<SkillInfo>`:
     - Quét global (5 thư mục), plugins (`~/.gemini/config/plugins/*/skills`), builtin (`~/.gemini/antigravity/builtin/skills`), từng `workspace_path` trực tiếp (3 thư mục `.agents/skills`, `.claude/skills`, `.opencode/skills` — không cần quét thư mục con cấp 1 vì `snapshot.projects` và `snapshot.sessions` đã cung cấp sẵn đúng các project root), và bổ sung 10 builtin slash commands.
     - Khử trùng theo `(clean_workspace_lower, name_lower)`, sắp xếp theo `(name, workspace_path)`.
   - `pub fn skills_for_workspace<'a>(all_skills: &'a [SkillInfo], workspace_path: &str) -> Vec<&'a SkillInfo>`:
     - Giữ các skill có `workspace_path.is_empty()` hoặc khớp `workspace_path` chuẩn hóa; nếu một tên xuất hiện ở cả workspace và global thì ưu tiên bản của workspace.

### 4.2. `crates/app` — Composer State, Queue, Model Picker & Skill Picker

1. **`crates/app/src/composer.rs`:**
   - Thêm trên `ComposerState`: `pub fn insert_skill_command(&mut self, skill_name: &str)` — định dạng `"/<trimmed_name> "`; nếu `content` đang trống hoặc chưa bắt đầu bằng token slash đó thì chèn ở đầu (hoặc tại con trỏ nếu ở giữa câu, tự thêm khoảng trắng gọn) và đưa con trỏ ra sau token vừa chèn, xóa `marked_range`.
   - Thêm trên `ComposerView`: `pub fn content(&self) -> &str` (để thao tác `Sửa` hàng chờ đọc được nội dung đang gõ dở mà không làm mất chữ) và `pub fn insert_skill_command(&mut self, skill_name: &str, cx: &mut Context<Self>)` (việc gọi `window.focus(composer.focus_handle)` thực hiện từ `AgentDeskView` nơi có sẵn `&mut Window`).
2. **`crates/app/src/state.rs`:**
   - Đổi `ComposerEligibility::DisabledBusyLocalTurn` → `ComposerEligibility::QueueWhileBusy`; đổi thứ tự kiểm tra trong `composer_eligibility()` để kiểm tra `session.workspace_path.trim().is_empty()` (`DisabledNoWorkspacePath`) **trước** `is_local_turn_active(&session.id)` (`QueueWhileBusy`). Thêm helper `ComposerEligibility::is_editable(&self) -> bool` (`matches!(self, Self::Enabled | Self::QueueWhileBusy)`).
   - Thêm `QueuedPrompt { pub id: u64, pub prompt: String, pub model: Option<String> }` và `AcpUiEffect::dispatch_next_queued: Option<(String, QueuedPrompt)>` (để `apply_acp_event` trên `TurnCompleted { cancelled: false, error: None }` trả về mục kế tiếp cho `AgentDeskView` gửi ngay lập tức — cực kỳ sạch, dễ unit test).
   - Thêm vào `WorkspaceState`:
     - `pub queued_prompts: HashMap<String, VecDeque<QueuedPrompt>>` + `next_queue_id: u64`
     - `pub available_models: Vec<AgentModelInfo>`
     - `pub default_model_id: Option<String>`
     - `pub selected_model_by_session: HashMap<String, String>`
     - `pub draft_selected_model: Option<String>`
     - `pub installed_skills: Vec<SkillInfo>`
     - `pub model_picker_open: bool`, `pub skill_picker_open: bool`
   - Helper thuần trên `WorkspaceState`:
     - `effective_model_for_active(&self) -> Option<String>` (draft → `draft_selected_model` else `default_model_id`; active session → `selected_model_by_session` → non-empty `session.model` → `default_model_id`).
     - `set_model_for_active(&mut self, model_id: Option<String>)` (tự đóng `model_picker_open`).
     - `model_display_label(&self, model_id: Option<&str>) -> String` (tra `name` trong `available_models`, fallback `model_id` hoặc `"Mặc định (ACP)"`).
     - `active_skills(&self) -> Vec<&SkillInfo>` (dùng `skills_for_workspace` theo `workspace_path` của draft hoặc phiên đang mở).
     - `toggle_model_picker(&mut self)` / `toggle_skill_picker(&mut self)` / `close_composer_pickers(&mut self)` (hai picker loại trừ nhau — mở cái này tự đóng cái kia; đổi phiên / mở draft / hủy draft tự đóng cả hai).
     - `enqueue_prompt(&mut self, session_id: &str, prompt: String, model: Option<String>) -> QueuedPrompt`, `requeue_prompt_front(&mut self, session_id: &str, item: QueuedPrompt)`, `remove_queued_prompt`, `take_queued_prompt_by_id`, `clear_queued_prompts`, `queued_prompts_for_active`.
   - Trong `apply_acp_event`:
     - `AcpEvent::SessionCreated`: nếu `self.draft_selected_model.take()` có giá trị `m`, chuyển vào `self.selected_model_by_session.insert(session_id.clone(), m)` để giữ nguyên model người dùng đã chọn lúc tạo phiên nháp (không bị `ModelsDiscovered` ghi đè).
     - `AcpEvent::ModelsDiscovered { session_id, models, current_model_id }`: cập nhật `available_models` (khi `!models.is_empty()`), `default_model_id` (từ `current_model_id` hoặc item có `is_default`), và nếu `session_id` có giá trị & chưa có trong `selected_model_by_session` thì lưu `current_model_id`.
     - `AcpEvent::TurnCompleted { session_id, cancelled, error }`: nếu `!cancelled && error.is_none()`, pop phần tử đầu từ `queued_prompts.get_mut(&session_id)` vào `effect.dispatch_next_queued = Some((session_id, q))`.
3. **`crates/app/src/view.rs`:**
   - Khởi chạy quét `discover_installed_skills` trên `cx.background_executor()` trong `AgentDeskView::new` và khi `reload()` (`Cmd+R`), gom danh sách `workspace_paths` duy nhất từ `snapshot.projects` + `snapshot.sessions`.
   - Trên đáy Cột 3 (từ trên xuống):
     1. `PermissionCard(s)` (giữ nguyên)
     2. `ComposerQueueStrip` (hiện khi `!queued_prompts_for_active().is_empty()`, có `max_h(px(140.0)).overflow_y_scroll()`, nút `Gửi ngay` khi không có local turn, `Sửa`, `Xóa`, `Xóa hết`)
     3. `ModelPickerPopover` **hoặc** `SkillPickerPopover` (tối đa 1 cái mở tại 1 thời điểm, `max_h(px(220.0)).overflow_y_scroll()`, đóng khi chọn xong)
     4. `ExternalRunningNotice` (giữ nguyên)
     5. `ComposerBar`:
        - Thanh công cụ nhỏ phía trên ô nhập: chip **`Model: <tên>`** (bật/tắt Model Picker) + nút **`/ Skill`** (bật/tắt Skill Picker), ẩn/khóa khi Composer không editable (`!eligibility.is_editable()`).
        - Hàng nhập + nút hành động: `ComposerView` + khi `QueueWhileBusy` hiện cả **`Xếp hàng`** (xanh dương `#2563eb`) và **`Dừng`** (đỏ `#dc2626`); khi `Enabled` hiện **`Gửi`**; khi bị khóa hiện nút `Gửi` mờ + hint.
   - Xử lý gửi & tự xả hàng chờ (cập nhật `sync_composer_state`, `composer_disabled_hint`, `handle_submit_from_button`, `submit_prompt` dùng `eligibility.is_editable()` / `QueueWhileBusy` thay vì `== Enabled`):
     - `submit_prompt`:
       - Nếu `new_session_draft`: gửi `acp.start_session_with_model(workspace_path, prompt, self.state.effective_model_for_active())`.
       - Nếu `QueueWhileBusy`: gọi `self.state.enqueue_prompt(&sess.id, prompt, self.state.effective_model_for_active())` (không gửi ngay, chỉ cập nhật Queue Strip!).
       - Nếu `Enabled`: gọi `acp.send_prompt_with_model(sess.id, sess.workspace_path, prompt, self.state.effective_model_for_active())`.
     - Trong `handle_acp_event`: nếu `let Some((sid, q)) = effect.dispatch_next_queued`, tra `workspace_path` của `sid` và gọi `acp.send_prompt_with_model(sid, workspace_path, q.prompt.clone(), q.model.clone())`; khi trả `Ok(())` thì chèn ngay `StreamingTurn` lạc quan vào `self.state.streaming_turns` (giữ `is_local_turn_active == true` liên tục, không nhấp nháy 1 frame `"Đang tạm dừng"` / `"Gửi ngay"` trước khi `TurnStarted` về; khi `TurnStarted` đến sẽ ghi đè idempotent); nếu trả `Err(e)` thì trả lại `q` vào đầu hàng chờ (`requeue_prompt_front`) và ghi `session_errors` để không bao giờ mất tin nhắn của người dùng.
     - Khi bấm **`Sửa`** trên 1 mục hàng chờ: gọi `take_queued_prompt_by_id`, đọc nội dung hiện có qua `composer.read(cx).content()`, nếu rỗng thì `restore_text(q.prompt, cx)`, nếu đang có chữ chưa gửi thì nối `format!("{existing}\n{}", q.prompt)` rồi `restore_text`, đồng thời cập nhật `selected_model_by_session` theo `q.model` nếu có và focus lại Composer.

---

## 5. Phần để ngỏ cho người triển khai (Left to the Builder)

- Styling chi tiết của `ComposerQueueStrip`, chip `Model`, nút `/ Skill`, và bảng dropdown `ModelPicker` / `SkillPicker` (nhất quán bảng màu tối `0x111113` / `0x18181b` / `0x27272a` / `#3b82f6` hiện tại của `agent-desk`).
- Định dạng rút gọn tên model dài trên chip (ví dụ giữ nguyên `name` từ ACP với `.truncate()` + `.max_w(px(220.0))`).
- Cài đặt chi tiết đồng bộ `ComposerView::set_disabled` với `eligibility.is_editable()` và placeholder riêng cho `QueueWhileBusy`.
