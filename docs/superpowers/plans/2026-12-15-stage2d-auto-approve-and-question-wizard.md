# Kế hoạch triển khai Nhịp 2D — Auto-Approve (Toàn cục / Dự án / Phiên) & `ask_question` Question Wizard

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Hoàn thiện **Auto-Approve** 3 cấp (`global` / `project` / `session`, logic cộng dồn OR, lưu bền vào `~/.agent-desk/state.db` và giữ `~/.agent-manager/hub.db` 100% read-only) cùng **Question Wizard** trả lời `ask_question` nhiều bước trên cả **Desktop GPUI** lẫn **Mobile PWA** (đồng bộ realtime 2 chiều qua `crates/server`, bao gồm tự chọn đáp án `(Recommended)` và quét duyệt quyền đang chờ `sweep_auto_approve_pending`).

**Architecture:**
- `crates/core` (**0 dependency mới**): thêm `questions.rs` (parser 1/2 lớp JSON, `split_recommended_option`, formatter reason/summary cho Antigravity Hook), `auto_approve.rs` (`AutoApproveConfig`, `AutoApproveManager` giao dịch khóa đơn với `SettingsStore`, `evaluate_auto_approve`, `select_recommended_ask_answers`), cập nhật `hooks.rs` (`user_question`), `settings_store.rs`, `acp/wire.rs` (`PendingPermissionInfo.questions`), và `acp/manager.rs` (`with_auto_approve`, `session_projects`, tự duyệt trong `handle_server_request` & `sweep_auto_approve_pending` luôn nhả khóa `state` trước khi ghi stdin).
- `crates/server` (**0 dependency mới**): nâng cấp `hook_bridge.rs` (`HookDecision` mang `reason`/`answers`, `project_name` cho sweep), `live.rs` (`WsServerMessage::Hello.auto_approve`, `AutoApproveChanged`, giữ `hook-perm-*` ở `TurnCompleted`), `routes.rs` + `runtime.rs` (`POST /api/settings/auto-approve`, mở rộng `POST /api/permissions/{id}/decide`, `POST /hook/PreToolUse` tự trả `allow`/`deny+answers`, và đồng bộ `ServerUiEvent::{AutoApproveChanged, HookPermissionRequested, HookPermissionResolved}` phát trong cùng khóa write `state.live`).
- `crates/app` (**0 dependency mới**): bật `allow_empty_submit` cho `ComposerView`, tải `AutoApproveManager` dùng chung trong `main.rs`, tách logic thuần `QuestionWizardDraft` trong `state.rs` (giữ `hook-perm-*` khi `ProcessExited` & `TurnCompleted`), dựng **Question Wizard Card** (dùng `wizard_input: Entity<ComposerView>` + `cx.observe`) và 3 nút bật/tắt **Tự duyệt** (Toàn cục / Dự án / Phiên) trong `view.rs`.
- `web/` (**0 dependency mới**, build lại `web/dist/`): thêm `lib/questions.ts`, `components/QuestionWizardCard.tsx`, cập nhật `types.ts`, `api.ts`, `App.tsx`, `SessionDetail.tsx`, `SettingsSheet.tsx`, và `styles.css`.

**Tech Stack:** Rust 2024, GPUI `0.2.2`, `rusqlite 0.32`, `tokio 1`, `axum 0.8`, React 19, TypeScript 5, Vite 6 (**0 dependency mới trên toàn workspace**).

**Spec tham chiếu:** [2026-12-15-stage2d-auto-approve-and-question-wizard-design.md](../specs/2026-12-15-stage2d-auto-approve-and-question-wizard-design.md)

**Lưu ý lệnh Cargo trên macOS:** Nếu `xcode-select` đang trỏ vào `CommandLineTools`, luôn thêm `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` trước các lệnh `cargo` biên dịch `gpui` (KHÔNG hardcode vào `.cargo/config.toml`).

---

## Tổng quan 5 Task

1. **Task 1 (`crates/core`):** `questions.rs`, `auto_approve.rs`, `settings_store.rs`, `hooks.rs`, `lib.rs` (0 dependency mới).
2. **Task 2 (`crates/core`):** Gắn `questions` + `AutoApproveManager` vào `acp/{wire.rs, manager.rs}` (giữ khóa đúng thứ tự `AutoApproveManager -> init_mu -> state -> subscribers`) và cập nhật 10 struct literal `PendingPermissionInfo` để toàn workspace xanh.
3. **Task 3 (`crates/server`):** Nâng cấp `hook_bridge.rs`, `live.rs`, `routes.rs`, `runtime.rs`, `lib.rs` (`POST /api/settings/auto-approve`, mở rộng `/decide` & `POST /hook/PreToolUse`, phát `ServerUiEvent` trong khóa `live`, sweep cả ACP & HookBridge) + integration tests loopback + cập nhật callsite tối thiểu ở `crates/app/src/main.rs`.
4. **Task 4 (`crates/app`):** `composer.rs` (`allow_empty_submit`), `main.rs`, `state.rs` (pure `QuestionWizardDraft` & `ProcessExited` hook safety), `view.rs` (`wizard_input` + Question Wizard Card + 3 nút Tự duyệt Toàn cục / Dự án / Phiên).
5. **Task 5 (`web/` + 4 cổng `AGENTS.md`):** Dựng `QuestionWizardCard.tsx` + UI Auto-Approve trên Mobile PWA, tái tạo `web/dist/`, và chạy đủ 4 cổng kiểm tra `AGENTS.md`.

---

### Task 1: `crates/core` — `questions.rs`, `auto_approve.rs`, `settings_store.rs` & `hooks.rs`

**Files:**
- Create: `crates/core/src/questions.rs`
- Create: `crates/core/src/auto_approve.rs`
- Modify: `crates/core/src/settings_store.rs`
- Modify: `crates/core/src/hooks.rs`
- Modify: `crates/core/src/lib.rs`

**Yêu cầu kỹ thuật bắt buộc:**
- **0 dependency mới** trong `crates/core/Cargo.toml`.
- **`crates/core/src/questions.rs`:**
  - Struct `AskQuestionItem` (`#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]`, `#[serde(rename_all = "camelCase")]`):
    - `pub question: String`
    - `#[serde(default)] pub options: Vec<String>`
    - `#[serde(default, alias = "is_multi_select")] pub is_multi_select: bool`
  - Struct `AskQuestionAnswer` (`#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]`, `#[serde(rename_all = "camelCase")]`):
    - `pub question: String`
    - `#[serde(default)] pub selected_options: Vec<String>`
    - `#[serde(default)] pub custom_text: String`
    - `#[serde(default)] pub skipped: bool`
  - `pub fn is_ask_tool(tool_name: &str) -> bool`: khớp `ask_question` hoặc `user_question` (trim, không phân biệt hoa thường — kể cả `"Ask Question"` nếu bỏ khoảng trắng? Chú ý giữ chính xác `"ask_question" | "user_question"` hoặc normalize? Theo spec §4.1: `tool_name == "ask_question" || tool_name == "user_question"` không phân biệt hoa thường!).
  - `pub fn parse_ask_question_items(args: &serde_json::Value) -> Vec<AskQuestionItem>` & `pub fn parse_ask_question_items_from_json(args_json: &str) -> Vec<AskQuestionItem>`:
    - Hỗ trợ object `{ "questions": ... }` hoặc mảng JSON trực tiếp, chuỗi JSON lồng 1 lớp hoặc 2 lớp (unwrap tối đa 2 lần `Value::String`).
    - Mỗi phần tử bỏ qua nếu `question.trim().is_empty()`; đọc `options` (bỏ qua phần tử rỗng, chấp nhận `String` hoặc object `{ "text": "..." }` / `{ "label": "..." }`); đọc `isMultiSelect` hoặc `is_multi_select`.
  - `pub fn is_recommended_option(option: &str) -> bool` & `pub fn split_recommended_option(option: &str) -> (bool, String)`:
    - Kiểm tra chứa `(recommended)`, `(khuyên dùng)`, `(đề xuất)` (case-insensitive UTF-8 safe).
    - `split_recommended_option`: nếu **bắt đầu** bằng một trong 3 tiền tố trên (case-insensitive) thì tách tiền tố và trim khoảng trắng đầu — nếu phần nhãn còn lại rỗng thì trả về chuỗi trim ban đầu (tránh nhãn rỗng `""`, khớp `../agent-manager/web/src/lib/questions.ts:92`).
  - `pub fn format_ask_question_answers_summary(answers: &[AskQuestionAnswer]) -> String` (khớp Go: `"<q>: <val> | ..."` cho nhiều câu, `"<val>"` cho 1 câu).
  - `pub fn format_ask_question_hook_reason(allow: bool, reason: Option<&str>, answers: Option<&[AskQuestionAnswer]>) -> String`:
    - Khi `!allow`: `"User skipped the question via Agent Desk."`
    - Khi `allow`: định dạng `"User answered via Agent Desk (do not ask again):\n- <question>: <value>"` cho từng answer (`selectedOptions` + `(customText)` hoặc `customText` hoặc `(skipped)`), fallback `reason` hoặc `"User answered via Agent Desk (do not ask again)."`.
- **`crates/core/src/auto_approve.rs`:**
  - `AutoApproveScope` (`Global`, `Project`, `Session` — `Serialize, Deserialize`, `camelCase`).
  - `AutoApproveConfig` (`#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)] #[serde(rename_all = "camelCase")]`):
    - `#[serde(default)] pub global: bool`
    - `#[serde(default)] pub projects: BTreeMap<String, bool>`
    - `#[serde(default)] pub sessions: BTreeMap<String, bool>`
  - `pub fn normalize_project_key(name: &str) -> String` (`name.trim().to_lowercase()`).
  - Methods trên `AutoApproveConfig`:
    - `pub fn is_scope_active(&self, session_id: &str, project_name: Option<&str>) -> bool`
    - `pub fn active_source(&self, session_id: &str, project_name: Option<&str>) -> Option<AutoApproveScope>` (`Session` → `Project` → `Global`)
    - `pub fn apply_scope_change(&mut self, scope: AutoApproveScope, target: Option<&str>, enabled: bool) -> Result<(), String>` (khi `!enabled` ở `Project`/`Session` thì `.remove(&key)`, khi `enabled` thì `.insert(key, true)`, báo lỗi rõ ràng nếu thiếu `target` cho `Project`/`Session`).
  - `pub fn select_recommended_ask_answers(questions: &[AskQuestionItem]) -> Option<Vec<AskQuestionAnswer>>`: rỗng → `None`; nếu **mọi** câu hỏi đều có ít nhất 1 option match `is_recommended_option` → chọn option match đầu tiên cho mỗi câu; thiếu dù 1 câu → `None`.
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub enum AutoApproveVerdict { Manual, ApproveTool, ApproveAskQuestions(Vec<AskQuestionAnswer>) }`
  - `pub fn evaluate_auto_approve(cfg: &AutoApproveConfig, session_id: &str, project_name: Option<&str>, tool_name: &str, questions: &[AskQuestionItem]) -> AutoApproveVerdict`.
  - `#[derive(Debug)] pub struct AutoApproveManager`:
    - `new(initial: AutoApproveConfig) -> Self`
    - `snapshot(&self) -> AutoApproveConfig`
    - `is_scope_active(&self, session_id: &str, project_name: Option<&str>) -> bool`
    - `set_scope_persisted(&self, scope: AutoApproveScope, target: Option<&str>, enabled: bool, store: Option<&SettingsStore>) -> Result<AutoApproveConfig, String>`: giữ 1 `Mutex` duy nhất xuyên suốt toàn bộ giao dịch; clone config tạm, áp dụng `apply_scope_change`, ghi `store.set_auto_approve_config(&next)` nếu `store.is_some()`, chỉ cập nhật `*guard = next` sau khi persist thành công!
- **`crates/core/src/settings_store.rs` & `hooks.rs` & `lib.rs`:**
  - `SettingsStore::get_auto_approve_config(&self)` (`bucket = "auto_approve_config"`, `id = "default"`, lọc giữ chỉ entries `== true` khi load, mặc định `AutoApproveConfig::default()`) & `set_auto_approve_config(&self, cfg: &AutoApproveConfig)`.
  - `hooks::should_intercept_pre_tool_use`: nhận cả `"ask_question"` lẫn `"user_question"`.
  - `lib.rs`: thêm `pub mod auto_approve;` và `pub mod questions;`.

**TDD Steps:**
- [ ] **RED:** Viết unit tests trong `questions.rs` (parse JSON array/string/double-encoded, `is_multi_select` & `isMultiSelect`, `split_recommended_option` giữ chuỗi gốc khi rỗng, format reason/summary), `auto_approve.rs` (OR cộng dồn, remove-on-false, `select_recommended_ask_answers` all-or-nothing, `evaluate_auto_approve`, `set_scope_persisted` rollback khi SQLite lỗi), `settings_store.rs` (`auto_approve_config` persist/reload), và `hooks.rs` (`user_question`). Chạy `cargo test -p agent-desk-core` xác nhận fail.
- [ ] **GREEN:** Triển khai các module trên sạch sẽ, không `unwrap()`/`expect()`.
- [ ] **REFACTOR & VERIFY:**
  - `cargo fmt --all -- --check`
  - `cargo clippy -p agent-desk-core --all-targets -- -D warnings`
  - `cargo test -p agent-desk-core`
  - Commit: `feat(core): add ask_question parser, AutoApproveManager, and settings persistence`.

---

### Task 2: `crates/core` — Gắn Auto-Approve & `questions` vào `acp/{wire.rs, manager.rs}`

**Files:**
- Modify: `crates/core/src/acp/wire.rs`
- Modify: `crates/core/src/acp/manager.rs`
- Modify (callsite `questions: Vec::new()`): `crates/server/src/hook_bridge.rs`, `crates/server/src/live.rs`, `crates/app/src/state.rs`

**Yêu cầu kỹ thuật bắt buộc:**
- **`crates/core/src/acp/wire.rs`:**
  - `ParsedPermissionRequest` thêm `pub questions: Vec<AskQuestionItem>`.
  - `PendingPermissionInfo` thêm `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub questions: Vec<AskQuestionItem>`.
  - Trong `parse_permission_request`:
    - Parse `questions`: nếu `is_ask_tool(&tool_name)` hoặc `raw_input` chứa key `"questions"` → `parse_ask_question_items(raw_val)`.
    - Cập nhật fallback `summary`: khi `!questions.is_empty()` và (`summary.is_empty() || summary.eq_ignore_ascii_case(&tool_name) || is_ask_tool(&tool_name) || summary.eq_ignore_ascii_case("Ask Question")`), đặt `summary = questions[0].question.clone()`.
- **`crates/core/src/acp/manager.rs`:**
  - `ManagerInner` thêm `auto_approve: Option<Arc<AutoApproveManager>>`.
  - `AcpManager::new(cfg)` giữ nguyên chữ ký (ủy quyền `with_auto_approve(cfg, None)`).
  - Thêm `pub fn with_auto_approve(cfg: AcpConfig, auto_approve: Option<Arc<AutoApproveManager>>) -> (Self, mpsc::Receiver<AcpEvent>)`.
  - `ManagerState`:
    - Thêm `session_projects: HashMap<String, String>`.
    - Điền `session_projects.insert(session_id.clone(), project_name_from_workspace(&workspace_path))` trong `create_session_and_register` (khi `!workspace_path.trim().is_empty()`) và trong `send_prompt_with_model` (khi `!trimmed_ws.is_empty()` — ngay cùng block khóa `state` chèn `active_turns` trước khi chạy `session/load`!).
  - Struct nội bộ `PendingPermission` thêm `tool_name: String` và `questions: Vec<AskQuestionItem>`.
  - `handle_server_request`:
    - **Trước khi khóa `inner.state`**, lấy `let auto_approve_cfg = inner.auto_approve.as_ref().map(|mgr| mgr.snapshot());` (bất biến thứ tự khóa: `AutoApproveManager -> init_mu -> state -> subscribers`!).
    - Bên trong khóa `state`, sau khi xác nhận active uncancelled turn và `!parsed.allow_option_id.trim().is_empty()`: kiểm tra `evaluate_auto_approve` dùng `state.session_projects.get(&parsed.session_id).map(String::as_str)`.
    - Nếu verdict khác `AutoApproveVerdict::Manual` và `!parsed.allow_option_id.trim().is_empty()`: **không** chèn vào `state.pending_permissions`, **không** phát `PermissionRequested`; ghi nhớ `(allow_option_id)` ra biến `auto_approve_option_id: Option<String>`, **nhả khóa `state`**, rồi mới gọi `proc.respond_result(id, build_permission_selected_result(&option_id))`! *(Lưu ý rõ: ACP `session/request_permission` chỉ truyền `optionId`, không mang structured `answers`/`reason` như Hook.)*
  - `pub fn sweep_auto_approve_pending(&self, cfg: &AutoApproveConfig, session_projects: &HashMap<String, String>) -> usize`:
    - Khóa `state`: nếu `state.closed || shutting_down` trả `0`. Thu thập các entry trong `state.pending_permissions` thỏa `!perm.allow_option_id.trim().is_empty()` và `evaluate_auto_approve(cfg, &perm.session_id, project_name, &perm.tool_name, &perm.questions) != AutoApproveVerdict::Manual` (tra project bằng `session_projects.get(&perm.session_id).or_else(|| state.session_projects.get(&perm.session_id))`). Gỡ chúng khỏi `state.pending_permissions`.
    - **Nhả khóa `state`**.
    - Với từng mục đã rút: nếu `!perm.proc.is_closed()`, gọi `proc.respond_result(perm.req_id, build_permission_selected_result(perm.allow_option_id.trim()))`, rồi gọi `self.inner.emit_event(AcpEvent::PermissionResolved { perm_id, session_id })`. Trả về số lượng đã duyệt.
- Cập nhật đồng bộ toàn bộ 10 chỗ tạo `PendingPermissionInfo { ... }` hiện có (`crates/core`, `crates/server`, `crates/app`) với `questions: Vec::new()` (hoặc `parsed.questions`).

**TDD Steps:**
- [ ] **RED:** Viết unit tests trong `wire.rs` (`parse_permission_request` parse `questions` cho `ask_question`, giữ backward compat `skip_serializing_if` cho `PendingPermissionInfo` không có câu hỏi) và `manager.rs` (auto-approve ngay khi `handle_server_request` nhận lệnh trong workspace project đang bật Auto-Approve; `ask_question` thiếu `(Recommended)` giữ lại thành pending; `ask_question` đủ `(Recommended)` được `sweep_auto_approve_pending` tự duyệt sạch). Chạy `cargo test --workspace` xác nhận fail.
- [ ] **GREEN:** Triển khai `wire.rs`, `manager.rs` và cập nhật `PendingPermissionInfo` callsites.
- [ ] **REFACTOR & VERIFY:**
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check`
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings`
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace`
  - Commit: `feat(core): wire AutoApprove into AcpManager and attach ask_question items to ACP permissions`.

---

### Task 3: `crates/server` — `hook_bridge.rs`, `live.rs`, `routes.rs`, `runtime.rs` & Integration Tests

**Files:**
- Modify: `crates/server/src/hook_bridge.rs`
- Modify: `crates/server/src/live.rs`
- Modify: `crates/server/src/routes.rs`
- Modify: `crates/server/src/runtime.rs`
- Modify: `crates/server/src/lib.rs`
- Modify: `crates/server/tests/http_ws_api.rs`
- Modify (callsite tối thiểu để workspace xanh): `crates/app/src/main.rs`

**Yêu cầu kỹ thuật bắt buộc:**
- **0 dependency mới.**
- **`crates/server/src/hook_bridge.rs`:**
  - `HookDecision { pub allow: bool, pub reason: Option<String>, pub answers: Option<Vec<AskQuestionAnswer>> }` (gỡ `Copy`, cập nhật 2 assertion trong unit test).
  - `HookPendingEntry` lưu `info: PendingPermissionInfo`, `project_name: Option<String>`, `tx: oneshot::Sender<HookDecision>`.
  - `register_permission(..., project_name: Option<String>, questions: Vec<AskQuestionItem>, created_at_ms: i64)` (cập nhật 4 callsite).
  - `decide_with_answers(&self, perm_id: &str, decision: HookDecision) -> Option<PendingPermissionInfo>` (và `decide` gọi `decide_with_answers` với `reason: None, answers: None`).
  - `sweep_auto_approve_pending(&self, cfg: &AutoApproveConfig, session_projects: &HashMap<String, String>) -> Vec<PendingPermissionInfo>`: lọc mọi pending matching `evaluate_auto_approve` (`ApproveTool` hoặc `ApproveAskQuestions(answers)`), gửi `HookDecision` tương ứng qua `oneshot`, trả `Vec<PendingPermissionInfo>`.
- **`crates/server/src/live.rs`:**
  - `WsServerMessage::Hello` thêm `auto_approve: AutoApproveConfig` (`"autoApprove"` — cập nhật 4 callsite).
  - Thêm `WsServerMessage::AutoApproveChanged { auto_approve: AutoApproveConfig }`.
  - Trong `TurnCompleted` giữ nguyên `hook-perm-*`: `self.pending_permissions.retain(|id, perm| id.starts_with(HOOK_PERM_ID_PREFIX) || perm.session_id != session_id);`.
- **`crates/server/src/routes.rs` & `runtime.rs` & `lib.rs`:**
  - `ServerUiEvent` thêm:
    - `AutoApproveChanged(AutoApproveConfig)`
    - `HookPermissionRequested(PendingPermissionInfo)`
    - `HookPermissionResolved { perm_id: String, session_id: String }`
  - **Bất biến đồng bộ Desktop GPUI (Critical):** mọi lệnh phát `ServerUiEvent::HookPermissionRequested` và `ServerUiEvent::HookPermissionResolved` PHẢI nằm bên trong **cùng khóa write `state.live`** với `live.pending_permissions` và `ws_tx.send(...)` (gồm trong `PendingHookGuard::drop` có `ui_event_tx`, `decide_permission`, `decide_hook_permission`, và `sweep_auto_approve_pending`)!
  - `AppServerState` thêm `pub auto_approve: Arc<AutoApproveManager>`.
  - Protected routes:
    - `GET /api/state`: thêm `autoApprove: state.auto_approve.snapshot()`.
    - `POST /api/permissions/{id}/decide`: nhận `{ allow: bool, #[serde(default)] reason: Option<String>, #[serde(default)] answers: Option<Vec<AskQuestionAnswer>> }`; gọi `hook_bridge.decide_with_answers(&perm_id, HookDecision { allow, reason, answers })` trước; nếu `Some(info)` thì khóa `live` write → xóa `perm_id`, gửi `WsServerMessage::AcpEvent(PermissionResolved)`, và gửi `ServerUiEvent::HookPermissionResolved`.
    - `POST /api/settings/auto-approve`: nhận `{ scope: AutoApproveScope, #[serde(default)] target: Option<String>, enabled: bool }`; chạy `auto_approve.set_scope_persisted(scope, target, enabled, settings_store.as_deref())` trong `spawn_blocking` (`400` nếu thiếu target); nếu `enabled`: thu thập `session_projects` (`load_workspace_snapshot` lỗi thì bỏ qua fallback `live.synthetic_sessions`), gọi `sweep_pending_permissions_for_auto_approve(&state, &next_cfg)`; broadcast `WsServerMessage::AutoApproveChanged { auto_approve: next_cfg.clone() }` và `emit_ui_event(ServerUiEvent::AutoApproveChanged(next_cfg.clone()))`; trả `200 { "autoApprove": next_cfg }`.
  - `POST /hook/PreToolUse`:
    - Parse `questions = if is_ask { parse_ask_question_items(&tool_call.args) } else { Vec::new() }`.
    - Lấy `project_name`: basename của phần tử không rỗng đầu tiên trong `payload.workspace_paths`, fallback basename `payload.cwd`, fallback `live.synthetic_sessions.get(session_id).map(|s| s.project_name)`.
    - Lấy `auto_cfg = state.auto_approve.snapshot()` **trước khi** kiểm tra `remote_intercept`:
      - Nếu `is_acp && !is_ask` → `200 {"decision":"ask"}`.
      - Đánh giá `evaluate_auto_approve(&auto_cfg, session_id, project_name.as_deref(), tool_name, &questions)`:
        - `ApproveTool` → `200 {"decision":"allow","reason":"Auto-approved by Agent Desk"}`.
        - `ApproveAskQuestions(answers)` → `200 {"decision":"deny","reason": format_ask_question_hook_reason(true, Some("Auto-approved (recommended)"), Some(&answers))}`.
        - `Manual`: nếu `!is_acp && !hook_bridge.is_remote_intercept()` → `200 {"decision":"ask"}`.
    - Khi giao người dùng: tạo `PendingPermissionInfo` kèm `questions`, khóa `live` write để chèn `pending_permissions` + gửi WS `PermissionRequested` + gửi `ServerUiEvent::HookPermissionRequested`; tạo `PendingHookGuard` giữ `ui_event_tx`; khi nhận `HookDecision`:
      - Nếu `is_ask` → luôn trả HTTP `200` `{"decision": "deny", "reason": format_ask_question_hook_reason(decision.allow, decision.reason.as_deref(), decision.answers.as_deref())}`!
      - Nếu `!is_ask` → `allow: true` trả `{"decision":"allow","reason": decision.reason.unwrap_or("Approved via Agent Desk")}`; `allow: false` trả `{"decision":"deny","reason": decision.reason.unwrap_or("Denied via Agent Desk")}`.
  - `EmbeddedServerHandle` (`runtime.rs`): nhận thêm `auto_approve: Arc<AutoApproveManager>` (cập nhật 9 callsite), giữ `hook_bridge: Arc<HookBridge>`, `live: Arc<RwLock<ServerLiveState>>`, và `ui_event_tx`; expose `decide_hook_permission`, `broadcast_auto_approve`, và `sweep_auto_approve_pending`; cập nhật callsite `crates/app/src/main.rs` tối thiểu để toàn workspace xanh.

**TDD Steps:**
- [ ] **RED:** Thêm integration tests trong `crates/server/tests/http_ws_api.rs`:
  1. `hook_ask_question_submits_answers_and_skips_with_formatted_reason`: gửi `POST /hook/PreToolUse` với `ask_question` 2 câu, xác nhận WS `PermissionRequested` chứa đủ `questions` & `ServerUiEvent::HookPermissionRequested` được phát, gọi `POST /api/permissions/{id}/decide` kèm `answers` → hook nhận `{"decision":"deny","reason":"User answered via Agent Desk (do not ask again):\n- ..."}` và nhận `HookPermissionResolved`; sau đó kiểm tra skip (`allow: false`) trả `User skipped the question via Agent Desk.`.
  2. `auto_approve_api_persists_handles_recommended_ask_and_sweeps_pending`:
     - Bật Global Auto-Approve qua `POST /api/settings/auto-approve` (`200`), nhận WS `autoApproveChanged` + `ServerUiEvent::AutoApproveChanged`, kiểm tra `GET /api/state` trả `autoApprove.global == true`.
     - Gửi `POST /hook/PreToolUse` với `ask_question` có `(Recommended)` (kể cả khi `remoteIntercept == false`) → trả lời ngay lập tức chọn phương án khuyến nghị!
     - Gửi `POST /hook/PreToolUse` với `ask_question` KHÔNG có `(Recommended)` khi Project Auto-Approve tắt → mở chờ thủ công; sau đó bật `POST /api/settings/auto-approve` (`scope: "project"`, `run_command` đang chờ) → `sweep_auto_approve_pending` tự duyệt lệnh đang chờ và phát `PermissionResolved` + `HookPermissionResolved`!
  - Chạy `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-server` xác nhận fail.
- [ ] **GREEN:** Triển khai toàn bộ thay đổi ở `crates/server` và cập nhật callsite `crates/app/src/main.rs`.
- [ ] **REFACTOR & VERIFY:**
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check`
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings`
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace`
  - Commit: `feat(server): add Auto-Approve API, ask_question Hook responses, and desktop hook UI events`.

---

### Task 4: `crates/app` — GPUI Question Wizard Card, `wizard_input`, & 3-Tier Auto-Approve Toggles

**Files:**
- Modify: `crates/app/src/composer.rs`
- Modify: `crates/app/src/main.rs`
- Modify: `crates/app/src/state.rs`
- Modify: `crates/app/src/view.rs`

**Yêu cầu kỹ thuật bắt buộc:**
- **0 dependency mới.**
- **`crates/app/src/composer.rs`:**
  - Thêm `allow_empty_submit: bool` (mặc định `false` trong `ComposerView::new`) và `pub fn set_allow_empty_submit(&mut self, allow: bool)`.
  - Trong `on_key_down` ở nhánh `"enter" if no_cmd_ctrl_alt && not_composing`: nếu `self.allow_empty_submit`, lấy `take_trimmed_prompt(cx).unwrap_or_default()` và luôn gọi `on_submit(prompt, window, cx)`.
- **`crates/app/src/main.rs`:**
  - Di chuyển `SettingsStore::open(default_state_db_path(&home_dir))` lên **trước** `AcpManager` để đọc `auto_approve_cfg = settings_store.get_auto_approve_config().unwrap_or_default()`.
  - Khởi tạo `auto_approve = Arc::new(AutoApproveManager::new(auto_approve_cfg))`, truyền vào `AcpManager::with_auto_approve(AcpConfig::default_antigravity(Some(&home_dir)), Some(Arc::clone(&auto_approve)))`, `start_embedded_server(...)`, và `AgentDeskView::new(...)`.
- **`crates/app/src/state.rs`:**
  - Thêm `pub auto_approve: AutoApproveConfig` và `pub question_drafts: HashMap<String, QuestionWizardDraft>` trên `WorkspaceState` (`QuestionWizardDraft { pub step_index: usize, pub selected_options: HashMap<usize, Vec<String>>, pub custom_texts: HashMap<usize, String> }`).
  - Các hàm thuần (đầy đủ unit test trong `state.rs`):
    - `toggle_question_option(&mut self, perm_id: &str, step_index: usize, option: &str, is_multi_select: bool)` (single-select: click lại để bỏ chọn; multi-select: toggle trong vec)
    - `set_question_custom_text(&mut self, perm_id: &str, step_index: usize, text: String)`
    - `step_question(&mut self, perm_id: &str, delta: isize, total_steps: usize)` (saturating arithmetic!)
    - `is_question_step_answered(&self, perm_id: &str, step_index: usize) -> bool`
    - `build_question_submission(&self, perm_id: &str, questions: &[AskQuestionItem]) -> (Vec<AskQuestionAnswer>, String)`
    - `apply_hook_permission_requested(&mut self, info: PendingPermissionInfo) -> bool` (trả `true` nếu `session_id` chưa xuất hiện trong `snapshot.sessions` hoặc `synthetic_sessions`)
    - `apply_hook_permission_resolved(&mut self, perm_id: &str)` (xóa `pending_permissions` và `question_drafts`)
    - `effective_auto_approve_source(&self, session_id: &str, project_name: Option<&str>) -> Option<AutoApproveScope>`
  - Trong `apply_acp_event`:
    - `TurnCompleted`: `self.pending_permissions.retain(|id, perm| id.starts_with(HOOK_PERM_ID_PREFIX) || perm.session_id != session_id);` và dọn `question_drafts` theo các key đã xóa.
    - `ProcessExited`: kiểm tra `!self.streaming_turns.is_empty() || self.pending_permissions.keys().any(|id| !id.starts_with(HOOK_PERM_ID_PREFIX))`; nếu có thì giữ lại `hook-perm-*` (`.retain(|id, _| id.starts_with(HOOK_PERM_ID_PREFIX))`) và dọn `question_drafts` tương ứng.
    - `PermissionResolved`: dọn luôn `question_drafts.remove(&perm_id)`.
- **`crates/app/src/view.rs`:**
  - Giữ `auto_approve: Arc<AutoApproveManager>`, `auto_approve_pending: bool`, `wizard_input: Entity<ComposerView>`, `active_wizard_perm_id: Option<String>`, `_wizard_observe_subscription: Subscription`.
  - Khi tạo `wizard_input`: đặt `set_allow_empty_submit(true)`, placeholder `"Nhập câu trả lời khác (tùy chọn)..."`. Đăng ký `cx.observe(&wizard_input, |this, input, cx| { this.sync_wizard_text_from_input(&input, cx); })` để gõ chữ/IME tự cập nhật `QuestionWizardDraft` và re-render nút `Tiếp theo`/`Gửi câu trả lời` tức thì!
  - Helper `sync_wizard_input_to_active_step(&mut self, cx: &mut Context<Self>)`: chọn `active_wizard_perm_id` hợp lệ từ `pending_permissions_for_active()`, khôi phục `custom_texts[step_index]` vào `wizard_input` (chỉ mount `wizard_input` trên duy nhất thẻ khớp `active_wizard_perm_id` để tránh trùng `FocusHandle` khi có nhiều thẻ hỏi!). Luôn flush `wizard_input.read(cx).content()` vào `draft.custom_texts` trước mọi thao tác `step_question` / `submit` / chuyển thẻ hỏi!
  - Xử lý `ServerUiEvent` trong `handle_server_ui_event`:
    - `AutoApproveChanged(cfg)`: cập nhật `self.state.auto_approve = cfg; cx.notify();`.
    - `HookPermissionRequested(info)`: gọi `let unknown = self.state.apply_hook_permission_requested(info);`, `self.sync_inbox_list(false);`, `self.sync_wizard_input_to_active_step(cx);`, nếu `unknown` thì gọi `self.reload(cx);` else `cx.notify();`.
    - `HookPermissionResolved { perm_id, .. }`: gọi `self.state.apply_hook_permission_resolved(&perm_id);`, `self.sync_inbox_list(false);`, `self.sync_wizard_input_to_active_step(cx);`, `cx.notify();`.
  - Giao diện **Auto-Approve 3 cấp** trên Desktop GPUI (`toggle_auto_approve(scope, target, next, cx)` chạy `set_scope_persisted` trên `background_executor()`, sau đó cập nhật `state.auto_approve`, gọi `broadcast_auto_approve`, nếu `next == true` thì thu thập `session_projects` và gọi `server_handle.sweep_auto_approve_pending` + `acp.sweep_auto_approve_pending`):
    1. **Toàn cục:** pill **`Tự duyệt: Bật/Tắt`** ở hàng 2 chân sidebar Cột 1 (cạnh `Giữ thức`).
    2. **Dự án:** pill **`Tự duyệt dự án`** ở header Cột 2 khi `state.selected_project` đang là `Some(...)` (hoặc thanh phụ Cột 2).
    3. **Phiên:** pill **`Tự duyệt`** trên `render_chat_header` Cột 3, hiện nhãn rõ ràng (`"Tự duyệt · Toàn cục"` / `"Tự duyệt · Dự án"` / `"Tự duyệt: Bật"` / `"Tự duyệt: Tắt"`).
  - Giao diện **Question Wizard Card (`render_question_wizard_card`)**: khi `!perm.questions.is_empty()` thay cho 2 nút `Cho phép`/`Từ chối` cũ; tăng `.max_h(px(360.0))` cho `pending-perms-scroll` khi có wizard.
  - Định tuyến `handle_permission_decision` & `handle_submit_question_answers`: nếu `perm_id.starts_with(HOOK_PERM_ID_PREFIX)` gọi `server_handle.decide_hook_permission(...)`, ngược lại gọi `acp.decide_permission(...)`.

**TDD Steps:**
- [ ] **RED:** Thêm unit tests trong `composer.rs` (`allow_empty_submit` với `Enter`), `state.rs` (toggle single/multi-select, custom text, step clamp, `is_question_step_answered`, `build_question_submission`, `effective_auto_approve_source`, `ProcessExited` giữ `hook-perm-*`), và `view.rs` (`auto_approve_pill_label` / helper trình bày thuần). Chạy `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app` xác nhận fail.
- [ ] **GREEN:** Triển khai `composer.rs`, `main.rs`, `state.rs`, và `view.rs`.
- [ ] **REFACTOR & VERIFY:**
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check`
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings`
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace`
  - Commit: `feat(app): add 3-tier Auto-Approve toggles and GPUI Question Wizard card`.

---

### Task 5: `web/` — Mobile Question Wizard, Auto-Approve Controls, Rebuild `web/dist/` & 4 Cổng `AGENTS.md`

**Files:**
- Create: `web/src/lib/questions.ts`
- Create: `web/src/components/QuestionWizardCard.tsx`
- Modify: `web/src/types.ts`, `web/src/api.ts`, `web/src/App.tsx`, `web/src/components/SessionDetail.tsx`, `web/src/components/SettingsSheet.tsx`, `web/src/styles.css`
- Regenerate: `web/dist/*`

**Yêu cầu kỹ thuật bắt buộc:**
- **0 dependency mới** trong `web/package.json`.
- `web/src/lib/questions.ts`:
  - `extractQuestionsFromPermission(perm)` (đọc `perm.questions` sẵn từ backend hoặc parse fallback `perm.argsJson`), `splitRecommendedOption(opt)` (tách tiền tố `(Recommended)` / `(Khuyên dùng)` / `(Đề xuất)` không rỗng), `formatAnswerSummary(answers)`.
- `web/src/components/QuestionWizardCard.tsx`:
  - Kế thừa UX của `../agent-manager/web/src/components/QuestionWizardCard.tsx` nhưng tối ưu Mobile-First (`44px` touch target, dark theme `#0e1015`), lưu `stepIndex` + `answers` theo `perm.id` để không mất khi WS tick:
    - Pill `Câu i / N`, pill `Chọn nhiều` khi `isMultiSelect`.
    - Radio/Checkbox option button + pill `Đề xuất`.
    - Ô `<input>` câu trả lời tự do (`placeholder="Nhập câu trả lời khác (tùy chọn)..."`).
    - Validation bước hiện tại + `Quay lại` / `Tiếp theo` / `Gửi câu trả lời` / `Bỏ qua`.
- `web/src/types.ts` & `web/src/api.ts`:
  - `AskQuestionItem`, `AskQuestionAnswer`, `AutoApproveScope`, `AutoApproveConfig` (`{ global: boolean; projects: Record<string, boolean>; sessions: Record<string, boolean> }`).
  - `PendingPermissionInfo` thêm `questions?: AskQuestionItem[]`.
  - `StateResponse` và `WsServerMessage::Hello` thêm `autoApprove: AutoApproveConfig`; thêm `WsServerMessage` `{ type: "autoApproveChanged"; autoApprove: AutoApproveConfig }`.
  - `decidePermission(permId, allow, opts?: { reason?: string; answers?: AskQuestionAnswer[] })` và `setAutoApprove(scope, enabled, target?)`.
- `web/src/App.tsx`, `SessionDetail.tsx`, `SettingsSheet.tsx`, `styles.css`:
  - `App.tsx`: lưu state `autoApprove` (sync từ `GET /api/state`, `hello`, `autoApproveChanged`), truyền xuống `SessionDetail` và `SettingsSheet`.
  - `SessionDetail.tsx`: render `<QuestionWizardCard />` khi có câu hỏi (`extractQuestionsFromPermission(perm).length > 0`), hiển thị chip toggle `Tự duyệt` ở header phiên (hiển thị trạng thái kế thừa từ Toàn cục / Dự án hoặc bật trực tiếp ở Phiên).
  - `SettingsSheet.tsx`: thêm mục **Tự duyệt (Auto-Approve)** cấp Toàn cục + danh sách toggle từng Project (hợp nhất từ `projects` & `sessions`, chuẩn hóa key bằng `.trim().toLowerCase()` khớp Rust `normalize_project_key`).

**Verification & Final Quality Gates (`AGENTS.md`):**
- [ ] `npm --prefix web run typecheck` (`tsc --noEmit`): exit 0
- [ ] `npm --prefix web run build` (`vite build`): tái tạo `web/dist/` sạch
- [ ] `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check`: PASS
- [ ] `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings`: PASS (0 error, 0 warning)
- [ ] `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace`: PASS (toàn bộ tests xanh kể cả `rust-embed` nhúng `web/dist/` mới)
- [ ] `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk`: PASS
- [ ] Kiểm tra 0 dependency mới trên `Cargo.toml`, `crates/{core,server,app}/Cargo.toml`, `web/package.json`, và `../agent-manager` hoàn toàn không bị chỉnh sửa.
- [ ] Commit: `feat(web): add mobile Question Wizard card and Auto-Approve controls`.
