# Thiết kế Nhịp 2D — Auto-Approve (Toàn cục / Dự án / Phiên) & `ask_question` Question Wizard

- **Ngày:** 2026-12-15
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu (chỉ đọc):** `../agent-manager/internal/node/auto_approve.go`, `../agent-manager/internal/node/antigravity/{bridge.go,transcript.go}`, `../agent-manager/internal/hub/server.go`, `../agent-manager/web/src/components/QuestionWizardCard.tsx`, `../agent-manager/web/src/lib/questions.ts`
- **Phạm vi:** Nhịp **2D** — hoàn thiện **Auto-Approve** theo 3 tầng phạm vi (`global` / `project` / `session`) và **Question Wizard** trả lời `ask_question` nhiều bước đồng bộ trên cả **Desktop GPUI** lẫn **Mobile PWA**, lưu bền vào `~/.agent-desk/state.db` (giữ `~/.agent-manager/hub.db` **100% read-only**).

---

## 1. Mục tiêu & Lý do (Intent & Why)

Sau Chặng 1–3, `agent-desk` đã có giao diện macOS GPUI, Mobile-First PWA nhúng tĩnh, Web Push VAPID, và Hook HTTP Bridge `/hook/PreToolUse`. Hai nhu cầu thực tế lớn nhất còn thiếu ở lớp tương tác agent là:
1. **Tự duyệt lệnh thông minh (Auto-Approve):** giảm thao tác bấm duyệt tay lặp đi lặp lại ở cấp toàn cục, từng project, hoặc từng phiên riêng biệt — áp dụng thống nhất cho cả quyền ACP (`session/request_permission`) lẫn Antigravity Hook (`POST /hook/PreToolUse`), đồng thời **tự chọn phương án `(Recommended)`** cho `ask_question` nếu mọi câu hỏi đều có đề xuất sẵn (ngược lại rơi về Question Wizard thủ công).
2. **Question Wizard cho `ask_question`:** thay vì chỉ hiển thị 2 nút `Cho phép` / `Từ chối` khi agent gọi `ask_question`, cả **Desktop GPUI** lẫn **Mobile PWA** đều dựng thẻ trắc nghiệm từng bước (chọn 1 / chọn nhiều, huy hiệu `Đề xuất`, ô nhập câu trả lời tự do hỗ trợ gõ tiếng Việt IME macOS, nút `Quay lại` / `Tiếp theo` / `Gửi câu trả lời` / `Bỏ qua`) và trả đáp án định dạng chuẩn về Antigravity IDE / model.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **`crates/core` (0 dependency mới — thuần `std` + `rusqlite` + `serde`/`serde_json`):**
  - **`questions.rs`:**
    - Kiểu dữ liệu `AskQuestionItem` (`question: String`, `options: Vec<String>`, `is_multi_select: bool`) và `AskQuestionAnswer` (`question: String`, `selected_options: Vec<String>`, `custom_text: String`, `skipped: bool`).
    - Parser `parse_ask_question_items(val: &Value)` & `parse_ask_question_items_from_json(args_json: &str)`: đọc `questions` (hoặc `args.questions`) chấp nhận mảng JSON, chuỗi JSON, hoặc chuỗi JSON lồng hai lớp (double-encoded); chấp nhận cả `is_multi_select` lẫn `isMultiSelect` và phần tử `options` dạng chuỗi hoặc object `{ text: "..." }`.
    - `split_recommended_option(opt: &str) -> (bool, String)`: tách tiền tố `(Recommended)` / `(Khuyên dùng)` / `(Đề xuất)` (không phân biệt hoa thường) cho giao diện gắn nhãn (nếu sau khi tách mà nhãn bị rỗng thì trả lại chuỗi gốc không rỗng), đồng thời giữ nguyên chuỗi gốc làm giá trị gửi đi.
    - `format_ask_question_answers_summary(answers: &[AskQuestionAnswer]) -> String` và `format_ask_question_hook_reason(allow: bool, reason: Option<&str>, answers: Option<&[AskQuestionAnswer]>) -> String`: sinh đúng chuỗi lý do truyền về Antigravity IDE (`User answered via Agent Desk (do not ask again):\n- <question>: <value>` hoặc `User skipped the question via Agent Desk.`).
  - **`hooks.rs`:**
    - Cập nhật `should_intercept_pre_tool_use` chấp nhận cả `ask_question` lẫn `user_question` (ngoài `run_command` với `BypassSandbox`) để khớp `routes.rs` và bản Go.
  - **`auto_approve.rs`:**
    - `AutoApproveScope` (`Global | Project | Session`) và `AutoApproveConfig` (gắn `#[serde(default)]` trên cả 3 trường `global: bool`, `projects: BTreeMap<String, bool>`, `sessions: BTreeMap<String, bool>`).
    - Logic cộng dồn **OR** giống `agent-manager`: `normalize_project_key(name)` bằng `name.trim().to_lowercase()`; khi tắt ở `Project` hoặc `Session` thì **xóa key** khỏi map (`projects`/`sessions` chỉ lưu mục bật `true`); `is_scope_active(session_id, project_name)`.
    - `select_recommended_ask_answers(questions: &[AskQuestionItem]) -> Option<Vec<AskQuestionAnswer>>`: chỉ tự duyệt `ask_question` / `user_question` khi danh sách câu hỏi không rỗng và **tất cả** các câu hỏi đều có ít nhất 1 option chứa `(recommended)`, `(khuyên dùng)`, hoặc `(đề xuất)` (không phân biệt hoa thường); thiếu dù chỉ 1 câu thì trả `None` (mở Question Wizard thủ công).
    - `evaluate_auto_approve(cfg: &AutoApproveConfig, session_id: &str, project_name: Option<&str>, tool_name: &str, questions: &[AskQuestionItem]) -> AutoApproveVerdict` (`Manual | ApproveTool | ApproveAskQuestions(Vec<AskQuestionAnswer>)`).
    - `AutoApproveManager`: bọc `Mutex<AutoApproveConfig>` với khóa giao dịch đơn `set_scope_persisted(scope, target, enabled, store: Option<&SettingsStore>)` — chỉ cập nhật bộ nhớ sau khi `SettingsStore` ghi thành công; cập nhật hàm `snapshot(&self) -> AutoApproveConfig` & `is_scope_active(...)`.
  - **`settings_store.rs`:**
    - Bổ sung `get_auto_approve_config(&self) -> Result<AutoApproveConfig, CoreError>` và `set_auto_approve_config(&self, cfg: &AutoApproveConfig) -> Result<(), CoreError>` lưu tại `bucket = "auto_approve_config"`, `id = "default"` trong `~/.agent-desk/state.db`.
  - **`acp/wire.rs` & `acp/manager.rs`:**
    - Bổ sung `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub questions: Vec<AskQuestionItem>` vào `PendingPermissionInfo` và `ParsedPermissionRequest` (cập nhật đồng bộ toàn bộ 10 struct literal `PendingPermissionInfo` hiện có).
    - Mở `parse_permission_request` điền thêm `questions` từ `raw_input` khi tool là `ask_question` / `user_question` (hoặc `raw_input` có `questions`) và chuẩn hóa `summary` về câu hỏi đầu tiên khi `!questions.is_empty()` và (`summary` rỗng, trùng `tool_name`, hoặc là tên tool hỏi đáp).
    - Thêm `AcpManager::with_auto_approve(cfg, auto_approve: Option<Arc<AutoApproveManager>>) -> (Self, mpsc::Receiver<AcpEvent>)` (giữ nguyên `AcpManager::new(cfg)` gọi `with_auto_approve(cfg, None)`).
    - Theo dõi `ManagerState::session_projects: HashMap<String, String>` từ `workspace_path` basename ở `create_session_and_register` (khi `session/new` xong) và `send_prompt_with_model` (khi `workspace_path` không rỗng trước khi chạy `session/load`/`session/prompt`); thêm `tool_name` và `questions` vào struct nội bộ `PendingPermission` để dùng lại khi sweep.
    - Trong `handle_server_request`: gọi `auto_approve.snapshot()` **trước** khi khóa `inner.state` (giữ thứ tự `AutoApproveManager -> init_mu -> state -> subscribers`), chỉ tự duyệt khi phiên có active uncancelled turn, verdict khác `Manual`, và **`!parsed.allow_option_id.trim().is_empty()`**, **nhả khóa `state` trước khi gọi `proc.respond_result(...)`** *(lưu ý: ACP `session/request_permission` chỉ truyền `optionId`, không mang structured `answers`/`reason`)*.
    - Thêm `AcpManager::sweep_auto_approve_pending(&self, cfg: &AutoApproveConfig, session_projects: &HashMap<String, String>) -> usize`: tìm mọi `PendingPermission` đang chờ đủ điều kiện tự duyệt (lấy tên project từ `session_projects.get(sid).or_else(|| state.session_projects.get(sid))` và bắt buộc `!allow_option_id.trim().is_empty()`), gỡ khỏi `state.pending_permissions`, **nhả khóa `state`** rồi mới gọi `proc.respond_result(...)` + `emit_event(AcpEvent::PermissionResolved { .. })`.
- **`crates/server` (0 dependency mới):**
  - **`hook_bridge.rs`:**
    - Nâng cấp `HookDecision { pub allow: bool, pub reason: Option<String>, pub answers: Option<Vec<AskQuestionAnswer>> }` (gỡ `Copy`, giữ `Debug, Clone, PartialEq, Eq`).
    - Lưu `project_name: Option<String>` trên `HookPendingEntry` và `register_permission` nhận thêm `questions: Vec<AskQuestionItem>` (cập nhật 4 callsite) lưu trong `PendingPermissionInfo`.
    - Thêm `decide_with_answers(&self, perm_id: &str, decision: HookDecision) -> Option<PendingPermissionInfo>` (giữ `decide(&self, perm_id: &str, allow: bool)` làm wrapper).
    - Thêm `sweep_auto_approve_pending(&self, cfg: &AutoApproveConfig, session_projects: &HashMap<String, String>) -> Vec<PendingPermissionInfo>`: quét các mục `hook-perm-*` đang chờ (dùng `session_projects.get(sid)` hoặc fallback `entry.project_name`); nếu `ApproveTool` gửi `allow: true, reason: "Auto-approved by Agent Desk"`; nếu `ApproveAskQuestions(answers)` gửi `allow: true, reason: "Auto-approved (recommended)", answers: Some(answers)`.
  - **`live.rs`:**
    - `WsServerMessage::Hello` bổ sung `auto_approve: AutoApproveConfig` (`"autoApprove"` — cập nhật 4 callsite).
    - Thêm biến thể `WsServerMessage::AutoApproveChanged { auto_approve: AutoApproveConfig }`.
    - Cập nhật `hello_message(&self, app_info, keep_awake, remote_intercept, auto_approve)`.
    - Trong `TurnCompleted` giữ lại `hook-perm-*` (`perm.session_id != session_id || id.starts_with(HOOK_PERM_ID_PREFIX)`) giống `ProcessExited`.
  - **`routes.rs` & `runtime.rs`:**
    - Mở rộng `ServerUiEvent` với 3 biến thể:
      - `AutoApproveChanged(AutoApproveConfig)`
      - `HookPermissionRequested(PendingPermissionInfo)`
      - `HookPermissionResolved { perm_id: String, session_id: String }`
      nhờ đó **Desktop GPUI** cũng hiển thị & trả lời trực tiếp `ask_question` / `run_command` từ Antigravity IDE Hook!
      *(Bất biến thứ tự sự kiện: mọi phát `ServerUiEvent::HookPermissionRequested` và `ServerUiEvent::HookPermissionResolved` PHẢI nằm bên trong **cùng khóa write `state.live`** với `live.pending_permissions` và `ws_tx.send(...)` — gồm cả trong `PendingHookGuard::drop` khi ngắt TCP/timeout/shutdown, trong `decide_permission`, `decide_hook_permission`, và `sweep_auto_approve_pending` — để không bao giờ đảo thứ tự gây kẹt thẻ zombie trên Desktop GPUI!)*
    - `GET /api/state`: bổ sung `autoApprove: AutoApproveConfig`.
    - `POST /api/permissions/{id}/decide`: mở rộng body nhận `{ allow: bool, reason?: String, answers?: Vec<AskQuestionAnswer> }`; định tuyến `HookBridge::decide_with_answers` trước `AcpManager::decide_permission`, xóa khỏi `live.pending_permissions`, broadcast `AcpEvent::PermissionResolved` qua WS + `ServerUiEvent::HookPermissionResolved` trong cùng khóa `live`.
    - `POST /hook/PreToolUse`:
      - Trích `questions` bằng `parse_ask_question_items(&tool_call.args)` khi `is_ask` (`tool_name == "ask_question" || tool_name == "user_question"`) và trích `project_name` từ basename của phần tử không rỗng đầu tiên trong `workspace_paths` (fallback `cwd`, rồi `live.synthetic_sessions`).
      - Kiểm tra `auto_approve` (`evaluate_auto_approve`): ngay cả khi `remote_intercept == false`, nếu không thuộc case `is_acp && !is_ask` và đủ điều kiện tự duyệt → trả lời **tức thì** (`allow` cho non-ask, hoặc `deny` kèm `format_ask_question_hook_reason(true, Some("Auto-approved (recommended)"), Some(&answers))` cho `ask_question`) mà không hiện Permission Card hay bắn Push!
      - Khi giao cho người dùng quyết định: chèn `PendingPermissionInfo` (kèm `questions`) vào `live.pending_permissions`, broadcast `PermissionRequested` qua WS + phát `ServerUiEvent::HookPermissionRequested` trong cùng khóa `live` + bắn Web Push (`warn`). Với `is_ask`, phản hồi HTTP về Antigravity IDE luôn là `{"decision": "deny", "reason": format_ask_question_hook_reason(...)}` để IDE truyền câu trả lời về model mà không bật lại hộp thoại hỏi.
      - Khi `PendingHookGuard` (`Drop` mang `ui_event_tx`) hủy quyền do timeout / ngắt kết nối / tắt server → dọn `HookBridge` + xóa `live` + broadcast `PermissionResolved` + phát `ServerUiEvent::HookPermissionResolved` trong cùng khóa `live`.
    - `POST /api/settings/auto-approve` (PIN-protected):
      - Nhận `{ scope: "global" | "project" | "session", target?: String, enabled: bool }`.
      - Chạy `auto_approve.set_scope_persisted(...)` trong `spawn_blocking` (`400` nếu thiếu `target` cho `project`/`session`).
      - Nếu `enabled == true`: thu thập bản đồ `session_id -> project_name` (`load_workspace_snapshot` lỗi thì fallback sang `live.synthetic_sessions`, không làm fail API), sau đó quét duyệt các quyền đang chờ qua `acp.sweep_auto_approve_pending` và `hook_bridge.sweep_auto_approve_pending` (dọn `live`, broadcast `PermissionResolved`, phát `ServerUiEvent::HookPermissionResolved`).
      - Broadcast `WsServerMessage::AutoApproveChanged` qua WS + phát `ServerUiEvent::AutoApproveChanged` tới Desktop GPUI; trả `200 { "autoApprove": cfg }`.
    - `AppServerState` & `EmbeddedServerHandle` (`runtime.rs`):
      - Bổ sung `auto_approve: Arc<AutoApproveManager>` vào `AppServerState` (cập nhật cả test construct ở `http_ws_api.rs`), và truyền vào `start_embedded_server` / `start_embedded_server_on_ephemeral_port` (cập nhật toàn bộ 9 callsite).
      - Lưu thêm `hook_bridge: Arc<HookBridge>`, `live: Arc<RwLock<ServerLiveState>>`, và `ui_event_tx` trên `EmbeddedServerHandle`; expose `decide_hook_permission(...) -> Result<(), String>`, `broadcast_auto_approve(cfg)`, và `sweep_auto_approve_pending(cfg, session_projects)`.
  - **`crates/app` (0 dependency mới):**
    - `main.rs`: mở `SettingsStore` **trước** khi tạo `AcpManager` để tải `auto_approve_cfg = get_auto_approve_config()` (mặc định default), tạo `auto_approve = Arc::new(AutoApproveManager::new(auto_approve_cfg))`, truyền vào `AcpManager::with_auto_approve`, `start_embedded_server`, và `AgentDeskView::new`.
    - `state.rs`:
      - Thêm `auto_approve: AutoApproveConfig`, `question_drafts: HashMap<String, QuestionWizardDraft>`.
      - Tách helper thuần (unit-test 100% không cần GPU): `toggle_question_option`, `set_question_custom_text`, `step_question`, `is_question_step_answered`, `build_question_submission` (trả `(Vec<AskQuestionAnswer>, String summary)`).
      - Trong `ProcessExited` (`state.rs`): chỉ bật cảnh báo/reset khi `!self.streaming_turns.is_empty()` hoặc còn permission không phải `hook-perm-*`, và dùng `.retain(|id, _| id.starts_with(HOOK_PERM_ID_PREFIX))` để giữ `hook-perm-*` (cũng giữ `hook-perm-*` khi `TurnCompleted` xảy ra!).
      - Dọn `question_drafts` khi permission bị xóa (`PermissionResolved`, `HookPermissionResolved`, `TurnCompleted`, hoặc từ chối/gửi).
    - `view.rs`:
      - Xử lý `ServerUiEvent::{AutoApproveChanged, HookPermissionRequested, HookPermissionResolved}` trong `handle_server_ui_event`. Khi nhận `HookPermissionRequested(info)`: cập nhật `pending_permissions`, gọi `sync_inbox_list(false)`, đồng bộ `wizard_input` nếu cần, và nếu `info.session_id` chưa tồn tại trong `snapshot.sessions`/`synthetic_sessions` thì gọi `self.reload(cx)` để phiên IDE hiện lên ngay ở Cột 2!
      - Thêm nút bật/tắt **Tự duyệt (Auto-Approve)** ở 3 cấp:
        1. **Toàn cục:** trong chân sidebar Cột 1 (bên cạnh nút `Giữ thức`).
        2. **Theo Project:** pill trên thanh lọc / tiêu đề khi đang chọn project (`selected_project`).
        3. **Theo Phiên:** pill trên header Cột 3 (`render_chat_header`), thể hiện trạng thái đang bật trực tiếp hay đang kế thừa từ Toàn cục/Project (`"Tự duyệt · Toàn cục"` / `"Tự duyệt · Dự án"` / `"Tự duyệt: Bật"` / `"Tự duyệt: Tắt"`).
      - Mọi thao tác bật/tắt Auto-Approve trên Desktop chạy `auto_approve.set_scope_persisted(...)` trên `cx.background_executor()` rồi gọi `broadcast_auto_approve` + `sweep_auto_approve_pending` + `acp.sweep_auto_approve_pending` (chỉ khi bật `true`).
      - Nâng cấp `render_permission_card`: khi `!perm.questions.is_empty()` hiển thị **Question Wizard Card** (chỉ số bước `Câu i / N`, badge `Chọn nhiều`, thẻ đáp án với pill `Đề xuất`, nút `Quay lại` / `Tiếp theo` / `Gửi câu trả lời` / `Bỏ qua`, và ô nhập tự do dùng `Entity<ComposerView>` riêng `wizard_input`):
        - Chỉ mount `self.wizard_input.clone()` cho duy nhất thẻ khớp `active_wizard_perm_id` (tránh trùng `FocusHandle` nếu cùng lúc có > 1 `ask_question` đang chờ; thẻ còn lại có nút chọn để nhập).
        - Dùng `cx.observe(&wizard_input, ...)` để `AgentDeskView` tự đồng bộ `QuestionWizardDraft::custom_texts` và re-render nút `Tiếp theo`/`Gửi câu trả lời` ngay khi người dùng gõ phím đầu tiên (kể cả IME Telex/VNI).
        - Bổ sung tùy chọn `allow_empty_submit: bool` trên `ComposerView` (mặc định `false`, chỉ bật `true` cho `wizard_input`) để nhấn `Enter` trong ô nhập vẫn chuyển bước/gửi được khi người dùng chỉ chọn option trắc nghiệm mà để ô text trống; mọi nút `Tiếp theo`/`Quay lại`/`Gửi` đều flush `wizard_input.read(cx).content()` trước khi chạy.
      - Cập nhật `handle_permission_decision` và thêm `handle_submit_question_answers`: nếu `perm_id.starts_with(HOOK_PERM_ID_PREFIX)` thì gọi `server_handle.decide_hook_permission(...)`, ngược lại gọi `acp.decide_permission(...)`.
  - **`web/` (0 dependency mới, rebuild `web/dist/`):**
    - `types.ts` & `api.ts`: thêm `AskQuestionItem`, `AskQuestionAnswer`, `AutoApproveScope`, `AutoApproveConfig`, trường `questions?: AskQuestionItem[]` trên `PendingPermissionInfo`, `autoApprove: AutoApproveConfig` trên `StateResponse`/`Hello`, `autoApproveChanged` trên WS, `setAutoApprove(...)`, và mở rộng `decidePermission(permId, allow, opts?)`.
    - Tạo `web/src/components/QuestionWizardCard.tsx` + `web/src/lib/questions.ts`: render Wizard Mobile-First (`44px` touch target, single/multi-select, tách pill `Đề xuất`, ô input tự do, validation bước hiện tại, Back/Next/Submit/Skip; lưu draft theo `perm.id` tránh mất khi WS tick).
    - Cập nhật `SessionDetail.tsx` (hiển thị `QuestionWizardCard` khi `perm.questions && perm.questions.length > 0`, thêm chip `Tự duyệt` ở header phiên có trạng thái kế thừa rõ ràng), `SettingsSheet.tsx` (nhận `autoApprove`, danh sách tên project hợp nhất từ `projects` + `sessions`, và callback `onAutoApproveUpdated`, tra cứu bằng `name.trim().toLowerCase()` khớp `normalize_project_key`), `App.tsx`, và `styles.css`.
    - Chạy `tsc --noEmit` & `vite build` tái tạo `web/dist/`.

### Non-Goals
- Chưa làm phạm vi Auto-Approve theo **Workflow Runs / Scheduled Automations** và **Read-only turn lock** (thuộc Chặng 4).
- Chưa làm danh sách chặn lệnh phá hoại (destructive command blocklist) — giữ đúng hành vi tham chiếu của `agent-manager`.
- Chưa hỗ trợ `AskQuestion` tùy biến cho OpenCode/Codex/Cline (thuộc Nhịp 2C-2 đa agent).
- Chưa ghi dữ liệu vào `~/.agent-manager/hub.db`.

### Anti-Goals
- **0 dependency mới** trong `Cargo.toml`, `crates/core/Cargo.toml`, `crates/server/Cargo.toml`, `crates/app/Cargo.toml`, và `web/package.json`.
- **Tuyệt đối không giữ khóa `AcpManager::state` khi gọi `proc.respond_result(...)`:** mọi đường auto-approve và `sweep_auto_approve_pending` phải thu thập danh sách, nhả khóa `state`, rồi mới ghi stdin và phát `emit_event` (`init_mu -> state -> subscribers`).
- **Không làm hỏng các test hiện có:** giữ nguyên `AcpManager::new(cfg)`, giữ nguyên `decide(&id, allow)`, và đảm bảo mọi struct literal `PendingPermissionInfo` / `WsServerMessage::Hello` / `start_embedded_server*` ở test được cập nhật đồng bộ.
- **Không để `wizard_input` đụng chạm prompt đang soạn ở `self.composer`.**

---

## 3. Ràng buộc kỹ thuật & Bảo toàn bất biến

- **Tách State thuần khỏi GPUI:** toàn bộ logic Question Wizard (`QuestionWizardDraft`, chọn option, nhảy bước, build đáp án) và Auto-Approve (`AutoApproveConfig`, `evaluate_auto_approve`, `effective_auto_approve_status`) phải viết thành struct/hàm Rust thuần unit-test được không cần GPU.
- **Khóa giao dịch đơn cho Auto-Approve:** dùng `AutoApproveManager` (`Mutex<AutoApproveConfig>`) cho cả Desktop lẫn `POST /api/settings/auto-approve` (chỉ cập nhật bộ nhớ sau khi `SettingsStore::set_auto_approve_config` thành công), tránh race giữa Mobile và Desktop.
- **An toàn UTF-8 & Không panic:** không `unwrap()`/`expect()` trong code sản phẩm; toàn bộ các chỉ số bước (`step_index`), cắt chuỗi preview câu hỏi phải dùng `saturating_*` và `chars()`.
- **4 cổng `AGENTS.md`:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` đều 0 error, 0 warning, kèm `tsc --noEmit` & `vite build` trong `web/`.

---

## 4. Thiết kế chi tiết theo tầng

### 4.1. `crates/core` — `questions.rs`, `auto_approve.rs`, `settings_store.rs`, `acp/*`

1. **`crates/core/src/questions.rs`:**
   - Structs (`Serialize, Deserialize, PartialEq, Eq, Clone`):
     - `AskQuestionItem { pub question: String, #[serde(default)] pub options: Vec<String>, #[serde(default)] pub is_multi_select: bool }` (derive/rename `camelCase`, thêm `#[serde(alias = "is_multi_select")]` để deserialization từ Antigravity args dùng được trực tiếp).
     - `AskQuestionAnswer { pub question: String, #[serde(default)] pub selected_options: Vec<String>, #[serde(default)] pub custom_text: String, #[serde(default)] pub skipped: bool }` (`camelCase`).
   - Parsers & Formatters:
     - `parse_ask_question_items(args: &serde_json::Value) -> Vec<AskQuestionItem>` và `parse_ask_question_items_from_json(args_json: &str) -> Vec<AskQuestionItem>`: hỗ trợ `{ "questions": ... }`, mảng JSON trực tiếp, chuỗi JSON lồng 1 hoặc 2 lớp; mỗi phần tử chấp nhận `{ question, options, isMultiSelect | is_multi_select }` với `options` là `String` hoặc `{ text: String }`.
     - `split_recommended_option(option: &str) -> (bool, String)` và `is_recommended_option(option: &str) -> bool`: nhận diện `(recommended)`, `(khuyên dùng)`, `(đề xuất)` (không phân biệt hoa thường); `split_recommended_option` tách tiền tố ở đầu (nếu đứng đầu) để UI gắn pill `Đề xuất` gọn gàng.
     - `format_ask_question_answers_summary(answers: &[AskQuestionAnswer]) -> String`
     - `format_ask_question_hook_reason(allow: bool, reason: Option<&str>, answers: Option<&[AskQuestionAnswer]>) -> String`

2. **`crates/core/src/auto_approve.rs`:**
   - `AutoApproveScope` (`Global | Project | Session`, `Serialize, Deserialize`, `camelCase`).
   - `AutoApproveConfig` (`global: bool`, `projects: BTreeMap<String, bool>`, `sessions: BTreeMap<String, bool>`):
     - `normalize_project_key(name: &str) -> String` (`trim().to_lowercase()`).
     - `is_scope_active(&self, session_id: &str, project_name: Option<&str>) -> bool`.
     - `active_source(&self, session_id: &str, project_name: Option<&str>) -> Option<AutoApproveScope>` (`Session` / `Project` / `Global` giúp UI hiển thị rõ "đang bật trực tiếp" hay "đang kế thừa").
     - `apply_scope_change(&mut self, scope: AutoApproveScope, target: Option<&str>, enabled: bool) -> Result<(), String>`: tắt `Project`/`Session` sẽ `.remove(...)` khỏi map; bật sẽ `.insert(..., true)`.
   - `select_recommended_ask_answers(questions: &[AskQuestionItem]) -> Option<Vec<AskQuestionAnswer>>`
   - `AutoApproveVerdict`: `Manual | ApproveTool | ApproveAskQuestions(Vec<AskQuestionAnswer>)`.
   - `evaluate_auto_approve(...) -> AutoApproveVerdict`:
     1. Nếu `!cfg.is_scope_active(session_id, project_name)` → `Manual`.
     2. Nếu `tool_name == "ask_question" || tool_name == "user_question"` (không phân biệt hoa thường): gọi `select_recommended_ask_answers(questions)` → `Some(ans)` trả `ApproveAskQuestions(ans)`, `None` trả `Manual`.
     3. Ngược lại → `ApproveTool`.
   - `AutoApproveManager { inner: Mutex<AutoApproveConfig> }`:
     - `new(initial: AutoApproveConfig)`, `snapshot()`, `set_scope_persisted(scope, target, enabled, store: Option<&SettingsStore>)`.

3. **`crates/core/src/acp/{wire.rs, manager.rs}`:**
   - `PendingPermissionInfo` thêm `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub questions: Vec<AskQuestionItem>`.
   - `ParsedPermissionRequest` thêm `pub questions: Vec<AskQuestionItem>`; `parse_permission_request` điền `questions` khi tool là `ask_question`/`user_question` (hoặc `raw_input` có trường `questions`) và ưu tiên `questions[0].question` làm `summary` khi `!questions.is_empty()` và (`summary` rỗng, trùng `tool_name`, hoặc là tên tool hỏi đáp như `"Ask Question"`/`ask_question`/`user_question`).
   - `AcpManager::with_auto_approve(cfg, auto_approve: Option<Arc<AutoApproveManager>>)` và `AcpManager::new(cfg)` giữ tương thích ngược.
   - Trong `handle_server_request`: gọi `auto_approve.snapshot()` **trước** khi khóa `inner.state` (giữ thứ tự `AutoApproveManager -> init_mu -> state -> subscribers`), dùng `state.session_projects` (đã cập nhật tại `create_session_and_register` & `send_prompt_with_model` khi `workspace_path` không rỗng); nếu `evaluate_auto_approve` trả `ApproveTool` hoặc `ApproveAskQuestions` **và `!parsed.allow_option_id.trim().is_empty()`**, đánh dấu tự duyệt, **nhả khóa `state`**, rồi mới gọi `proc.respond_result(id, build_permission_selected_result(allow_option_id))`.
   - `sweep_auto_approve_pending(&self, cfg: &AutoApproveConfig, session_projects: &HashMap<String, String>) -> usize`: khóa `state`, lọc & rút các `PendingPermission` khớp `evaluate_auto_approve != Manual` và `!allow_option_id.trim().is_empty()` (tra tên project bằng `session_projects.get(sid).or_else(|| state.session_projects.get(sid))`), **nhả khóa `state`**, rồi lần lượt gọi `proc.respond_result(...)` và `inner.emit_event(AcpEvent::PermissionResolved { perm_id, session_id })`.

### 4.2. `crates/server` — `hook_bridge.rs`, `live.rs`, `routes.rs`, `runtime.rs`

- **`hook_bridge.rs`:**
  - `HookDecision { pub allow: bool, pub reason: Option<String>, pub answers: Option<Vec<AskQuestionAnswer>> }`.
  - `HookPendingEntry` giữ thêm `questions: Vec<AskQuestionItem>` trong `info: PendingPermissionInfo`.
  - `sweep_auto_approve_pending(&self, cfg: &AutoApproveConfig, session_projects: &HashMap<String, String>) -> Vec<PendingPermissionInfo>`: rút các entry khớp `evaluate_auto_approve`, gửi `HookDecision` tương ứng vào `oneshot::Sender`, trả `Vec<PendingPermissionInfo>` để `routes`/`runtime` xóa khỏi `live.pending_permissions` và phát WS + UI event.
- **`routes.rs` & `runtime.rs`:**
  - Khi `POST /hook/PreToolUse` nhận `ask_question` / `user_question`: parse `questions`, gọi `evaluate_auto_approve` với snapshot `AutoApproveConfig` + tên project từ `payload.workspace_paths.first()` (hoặc `payload.cwd`). Nếu đủ điều kiện tự duyệt (và không rơi vào `is_acp && !is_ask`) → trả ngay phản hồi JSON `{"decision":"allow",...}` (non-ask) hoặc `{"decision":"deny","reason": format_ask_question_hook_reason(true, Some("Auto-approved (recommended)"), Some(&answers))}` (`ask_question`) mà không đưa vào hàng chờ duyệt.
  - Khi `POST /api/permissions/{id}/decide` nhận quyết định từ người dùng (kèm `answers` và `reason`): `decide_hook_permission` gửi trọn `HookDecision`; với `is_ask`, phản hồi HTTP về `agent-desk hook PreToolUse` dùng `format_ask_question_hook_reason(decision.allow, decision.reason.as_deref(), decision.answers.as_deref())`.
  - `POST /api/settings/auto-approve` & `GET /api/state` đồng bộ trạng thái qua `WsServerMessage::AutoApproveChanged` + `ServerUiEvent::AutoApproveChanged`.
  - `sweep_pending_permissions_for_auto_approve(state: &AppServerState, cfg: &AutoApproveConfig)` chạy cả `acp.sweep_auto_approve_pending` và `hook_bridge.sweep_auto_approve_pending`, cập nhật `live.pending_permissions`, broadcast `PermissionResolved`, và phát `ServerUiEvent::HookPermissionResolved` nếu cần.

### 4.3. `crates/app` — Desktop GPUI Auto-Approve & Question Wizard

- **`state.rs`:**
  - Thêm `QuestionWizardDraft { pub step_index: usize, pub selected_options: HashMap<usize, Vec<String>>, pub custom_texts: HashMap<usize, String> }`.
  - Các hàm thuần (đầy đủ unit test): `toggle_question_option`, `set_question_custom_text`, `step_question`, `is_question_step_answered`, `build_question_submission`, `effective_auto_approve_source(session_id, project_name)`.
  - `apply_acp_event` cho `ProcessExited` giữ nguyên `hook-perm-*` (giống `live.rs` và `web/`).
  - Thêm helper `apply_hook_permission_requested(&mut self, info: PendingPermissionInfo)` & `apply_hook_permission_resolved(&mut self, perm_id: &str)` dùng khi nhận `ServerUiEvent`.
- **`view.rs`:**
  - Thêm `wizard_input: Entity<ComposerView>` (bật `allow_empty_submit = true`, placeholder `"Nhập câu trả lời khác (tùy chọn)..."`, đăng ký `cx.observe(&wizard_input, ...)` đồng bộ tức thì vào `QuestionWizardDraft::custom_texts`, `on_submit` xử lý `Enter` để chuyển bước hoặc gửi đáp án) và `active_wizard_perm_id: Option<String>` để chỉ mount `wizard_input` trên 1 card duy nhất và giữ đồng bộ khi đổi bước/thẻ hỏi.
  - **Question Wizard Card (`render_question_wizard_card`):** hiển thị header `Hỏi đáp · <n>/<total>` + badge `Chọn nhiều` nếu `is_multi_select`, nội dung câu hỏi, danh sách nút option (mỗi nút có checkbox/radio indicator + nhãn đã tách tiền tố + pill `Đề xuất` màu xanh nếu có), `div().child(self.wizard_input.clone())` (có nút Enter submit và hỗ trợ đầy đủ tiếng Việt IME macOS), thanh nút `Quay lại` | `Tiếp theo` / `Gửi câu trả lời` | `Bỏ qua`. Tăng `.max_h(px(360.0))` cho vùng `pending-perms-scroll` khi có Question Wizard đang mở.
  - **Auto-Approve toggles ở 3 cấp:**
    - Đáy sidebar Cột 1 (`render_sidebar_server_status` hàng 2 cạnh `Giữ thức`): pill **`Tự duyệt: Bật/Tắt`** (cấp Global).
    - Thanh tiêu đề Cột 2 (`render_inbox` khi `state.selected_project` đang là `Some(proj)`): pill **`Tự duyệt dự án`** cho `proj`.
    - Thanh tiêu đề Cột 3 (`render_chat_header` khi có `active_session`): pill **`Tự duyệt`** hiển thị rõ trực tiếp hay đang kế thừa từ Toàn cục/Dự án (`Tự duyệt · Toàn cục` / `Tự duyệt · Dự án` / `Tự duyệt: Bật` / `Tự duyệt: Tắt`).

### 4.4. `web/` — Mobile PWA Question Wizard & Auto-Approve

- Tạo `web/src/lib/questions.ts` & `web/src/components/QuestionWizardCard.tsx` (chuẩn Mobile-First 44px touch target, single/multi-select, pill `Đề xuất`, ô input tự do, `Quay lại` / `Tiếp theo` / `Gửi câu trả lời` / `Bỏ qua`, giữ draft khi WS tick).
- Cập nhật `SessionDetail.tsx`:
  - Khi `perm.questions && perm.questions.length > 0`, render `<QuestionWizardCard />` thay vì `<PermissionCard />` (tách clear `decidingPermIds` khi xong/lỗi, gửi `decidePermission(perm.id, allow, { reason, answers })`).
  - Thêm pill **Tự duyệt** cho phiên ở thanh tiêu đề phiên (hiện rõ khi kế thừa từ Global hoặc Project).
- Cập nhật `SettingsSheet.tsx`: thêm thẻ **Tự duyệt (Auto-Approve)** cấp Toàn cục và danh sách nhanh cho từng Project trong workspace.
- Rebuild `web/dist/` sạch bằng `npm run typecheck && npm run build`.

---

## 5. Phần để ngỏ cho người triển khai (Left to the Builder)

- Cách đặt màu sắc và bố cục chi tiết cho các pill **Tự duyệt** và **Question Wizard Card** trong `crates/app/src/view.rs` & `web/src/styles.css` miễn đồng bộ với palette `#09090b` / `#18181b` / `#27272a` / `#f59e0b` hiện có của app.
- Cách truyền `session_projects` từ `AgentDeskView` khi Desktop GPUI gọi `sweep_auto_approve_pending` (thu thập `session.id -> session.project_name` từ `self.state.snapshot.sessions` và `self.state.synthetic_sessions`).
- Cách kiểm thử trong `crates/server/tests/http_ws_api.rs` cho cả kịch bản `ask_question` trả đáp án thủ công qua wizard lẫn tự duyệt `(Recommended)` qua `POST /hook/PreToolUse` + `POST /api/settings/auto-approve`.
