# Thiết kế Chặng 4A-2b — Runtime Subagents

- **Ngày:** 2026-12-15
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu (chỉ đọc):**
  - `../agent-manager/internal/protocol/types.go`
  - `../agent-manager/internal/node/agent.go`
  - `../agent-manager/internal/node/antigravity/{summaries.go,transcript.go,bridge.go,lsclient.go}`
  - `../agent-manager/internal/hub/server.go`
  - `../agent-manager/web/src/{api.ts,components/chat/SubagentList.tsx,screens/SubagentScreen.tsx,components/SessionCard.tsx,components/StatusBadge.tsx}`
- **Phạm vi:** Nhịp **4A-2b** — Theo dõi **Runtime Subagents** do Antigravity sinh ra chạy nền dưới phiên gốc, xem transcript tiến độ (read-only), gom quyền duyệt Hook/ACP về phiên cha kèm nhận diện nguồn subagent, và **dừng thực sự** từng subagent qua Antigravity Language Server (`CancelCascadeInvocation` / `CancelCascadeSteps`) — đồng bộ giữa **Desktop GPUI** và **Mobile PWA**.

---

## 1. Mục tiêu & Lý do (Intent & Why)

Sau Chặng 4A-2a (`Session Groups`, `Sub-conversations 1 cấp`, `Branching`), `agent-desk` đã quản lý được các luồng hội thoại do người dùng chủ động tách ra. Tuy nhiên, khi Antigravity tự gọi công cụ `invoke_subagent` hoặc `swarm` ở tầng runtime:
1. Hiện [antigravity.rs](../../../crates/core/src/antigravity.rs#L153-L157) đang **bỏ qua hoàn toàn** các dòng có `parent_conversation_id != ""` hoặc `nesting_depth > 0` trong `conversation_summaries.db`, khiến người dùng không biết phiên đang đứng chờ subagent nào chạy ngầm, trạng thái ra sao hay đang làm gì.
2. Khi subagent bị kẹt ở bước `PreToolUse` (`run_command` / `ask_question` qua hook) hoặc `session/request_permission` (qua ACP), yêu cầu duyệt mang `conversation_id` của subagent không khớp bất kỳ phiên top-level nào nên bị ẩn khỏi Inbox/Chat của phiên cha, không kế thừa Auto-Approve của phiên cha, và deep-link Web Push trỏ vào ID subagent sẽ tự văng về `#/` trên điện thoại.
3. Khi cần hủy riêng một subagent bị kẹt hoặc đi sai hướng mà không dừng cả phiên cha, người dùng cần nút **Dừng Subagent** gửi `CancelCascadeInvocation` (fallback `CancelCascadeSteps`) trực tiếp tới tiến trình Antigravity Language Server nội bộ trên macOS, kèm hủy mọi pending permission của subagent đó.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **0 dependency ngoài mới:** Không thêm hoặc nâng cấp bất kỳ crate hay npm package nào trong `Cargo.toml`, `Cargo.lock`, `crates/{core,server,app}/Cargo.toml` và `web/package.json`.
- **Bảo toàn tuyệt đối dữ liệu ngoài:** `~/.agent-manager/hub.db`, `~/.gemini/antigravity/conversation_summaries.db` và `~/.gemini/antigravity/brain/` luôn chỉ đọc (read-only).
- **Khám phá, gộp gốc & phân giải tên Subagent (`crates/core`):**
  - Tách truy vấn SQL top-level (`WHERE COALESCE(TRIM(parent_conversation_id), '') = '' AND COALESCE(nesting_depth, 0) <= 0`) để `LIMIT 300` top-level không bao giờ bị các dòng subagent làm thiếu phiên gốc; đồng thời truy vấn tối đa `1000` subagent gần nhất từ `conversation_summaries.db`.
  - Gộp phẳng mọi tầng lồng (tối đa 10 hop qua `resolve_root_parent_id` có chống chu trình) về phiên gốc top-level tương ứng.
  - Trích gợi ý tên & vai trò từ transcript phiên cha (`invoke_subagent` `Role`/`TypeName` và `swarm` `action=="add"` `name`, gắn FIFO theo `conversationId`/UUID ở các bước tiếp theo) → ưu tiên: **Hint từ transcript cha** → **`summary.title`** (nếu khác rỗng và khác chính ID) → fallback **`"Subagent #<8 ký tự đầu>"`**.
  - Parse transcript subagent (giữ `<SYSTEM_MESSAGE>` đầu tiên làm `role = "system"` mô tả nhiệm vụ được giao, tối đa `800` ký tự Unicode, bỏ các system message về sau) + phục hồi nội dung cắt ngắn từ `transcript_full.jsonl`.
  - Chỉ đọc transcript subagent khi tải workspace snapshot cho các subagent **đang hoạt động** (`running` / `waiting_permission`) để giữ tốc độ reload; sắp xếp ưu tiên (`waiting_permission` → `running` → `error` → `idle`, `updated_at_ms DESC`, `id ASC`) và giữ toàn bộ subagent đang hoạt động + tối đa **`10` subagent idle** gần nhất trên mỗi phiên.
- **Dừng Subagent thực sự qua Antigravity Language Server (`crates/core`):**
  - Module mới `crates/core/src/antigravity_ls.rs` (0 dependency mới, giao tiếp `127.0.0.1` qua `/usr/bin/curl` đọc cấu hình & CSRF token từ stdin `--config -`).
  - Hỗ trợ biến môi trường ghi đè `ANTIGRAVITY_LS_ADDRESS` & `ANTIGRAVITY_CSRF_TOKEN` (bắt buộc kiểm tra địa chỉ loopback) và auto-discovery macOS (`ps ax -o command=`, đuôi `256 KiB` của `~/Library/Logs/Antigravity/language_server.log` và `~/Library/Logs/Antigravity IDE/language_server.log`, và `lsof -nP -iTCP -sTCP:LISTEN -c language_`) với cache TTL `8s` (positive) / `10s` (negative).
  - Gọi RPC `CancelCascadeInvocation` → fallback `GetCascadeTrajectory` + phân trang `GetCascadeTrajectorySteps` + `CancelCascadeSteps` cho các step đang `RUNNING`/`WAITING`/`PENDING` (hoặc step cuối).
  - Phối hợp dừng đồng bộ (`stop_subagent_coordinated`): từ chối mọi `HookBridge` pending permission + thu hồi ACP pending permission / gửi `session/cancel` nếu ACP có turn/permission cho `subagent_id` + gọi `cancel_cascade_direct` (nếu `parent.agent_type == Antigravity` và ID không mang tiền tố `agy-`) + ghi nhận cửa sổ `stop_guard` **`8_000` ms** để tránh nhấp nháy trạng thái trước khi DB kịp cập nhật.
- **Định tuyến quyền Hook/ACP & Bảo vệ thao tác trên phiên cha:**
  - Phân giải `conversation_id` là subagent về phiên gốc `(parent_session_id, subagent_name)` trong cả `HookBridge` (`PreToolUse`, `Stop`, `PostToolUse`, `SessionStart`), `AcpManager` (`session/request_permission`, `sweep_auto_approve_pending`, `cancel_session`), và `build_permission_push_payload`.
  - Kế thừa cấu hình `AutoApprove` (Scope Session / Project / Global) của phiên gốc cho mọi quyền xuất phát từ subagent; tuyệt đối tránh auto-cancel ACP `session/request_permission` của subagent khi phiên cha đang có active turn; chỉ áp dụng pass-through `PreToolUse` (`is_acp_direct`) cho `run_command` khi chính `raw_sid` nằm trực tiếp trong `live.streaming_turns` (không pass-through nhầm chỉ vì phiên cha đang chạy ACP).
  - Phiên cha nâng trạng thái lên `WaitingPermission` (nếu có pending permission của subagent) hoặc `Running` + `waiting_subagents = true` (nếu có subagent đang chạy), chặn `Delete Session` và `Move Project` (`409 session_active`) khi còn bất kỳ subagent nào đang chạy hoặc chờ duyệt, và hạ cấp sạch về `base_status` (`Idle`) ngay sau khi subagent cuối cùng được dừng.
- **Giao diện đồng bộ Desktop GPUI ↔ Mobile PWA:**
  - **Desktop GPUI:** Badge `"Chờ subagent"` và dòng subagent đang chạy ở Inbox Cột 2; `SubagentsCard` trong khung Chat phiên cha; tag `"Subagent: <tên>"` + nút **`Xem subagent`** trên `PermissionCard` / `QuestionWizardCard`; chế độ xem read-only `ChatViewMode::Subagent` ngay trong Cột 3 (nút quay về phiên cha, nút **`■ Dừng Subagent`**, hiển thị nhiệm vụ `role == "system"`, ẩn nút `Rẽ nhánh`, hiển thị các quyền chờ duyệt của subagent ở đáy, footer read-only); polling có điều kiện mỗi `3s` **chỉ khi** có subagent đang chạy/chờ duyệt hoặc đang mở `ChatViewMode::Subagent`.
  - **Mobile PWA (`web/` + rebuild `web/dist/`):** Nhúng `subagents[]` & `waitingSubagents` vào `GET /api/state`, 2 REST routes mới (`GET /api/sessions/{id}/subagents/{subagent_id}/messages`, `POST /api/sessions/{id}/subagents/{subagent_id}/stop`), `SubagentsCard` trong `SessionDetail.tsx`, route `#/session/:id/subagent/:subId` và `SubagentDetail.tsx` (read-only + nút Dừng + xem quyền chờ duyệt + tải thêm tin cũ), tag subagent + `"Xem subagent"` trên `PermissionCard`/`QuestionWizardCard`, cập nhật `SessionInbox.tsx` đếm & lọc quyền của subagent về phiên cha, polling có điều kiện mỗi `3.5s` khi có subagent active hoặc đang xem subagent.

### Non-Goals *(để lại cho các chặng sau)*
- **Language Server Permission Polling & Resolution (`InspectWaitingInteractionDirect`, `HandleCascadeUserInteraction`, `ResolveOutstandingSteps`):** Tách riêng sang phần Language Server client của Chặng 2 (như đã chốt ở Cách 1).
- **Runtime Subagents cho các Agent khác** (`OpenCode`, `Codex`, `Cline`, `Grok Build / Cursor`, `Devin`) → **Chặng 2F**.
- **Desktop Split Panes** (`SubagentSplitPane`), cửa sổ standalone popout, Voice alerts, và mở rộng `gitdiff` theo file chạm tới của subagent.
- Gửi prompt tiếp tục hoặc rẽ nhánh trực tiếp từ màn hình transcript của một runtime subagent (transcript subagent chỉ đọc + dừng).

### Anti-Goals
- **Không kéo crate HTTP/TLS/regex vào `crates/core`** (`reqwest`, `hyper`, `tokio`, `regex`, `gpui` đều bị cấm ở `core`; `gpui` bị cấm ở `server`).
- **Không truyền CSRF token qua đối số dòng lệnh (`argv`)** để tránh lộ qua `ps`; luôn pipe header `--config -` qua stdin cho `/usr/bin/curl`.
- **Không chấp nhận địa chỉ non-loopback trong `ANTIGRAVITY_LS_ADDRESS`** (chặn SSRF — chỉ cho phép `127.0.0.1:<port>`, `localhost:<port>`, `[::1]:<port>`).
- **Không trả lỗi HTTP thất bại khi Antigravity Language Server không chạy lúc bấm `Dừng Subagent`:** Phải hoàn tất optimistic stop (hủy Hook/ACP pending permissions + bật `stop_guard` 8s + phát `Resync`) và trả `200 OK { ok: true, subagentId, lsCancelled: false, warning? }` trừ khi không tìm thấy phiên cha hoặc `subagent_id` không thuộc phiên cha (`404`).
- **Không mở lỗ hổng IDOR:** Mọi endpoint subagent (`GET .../messages`, `POST .../stop`) đều xác nhận `subagent_id` là tên thư mục an toàn (`is_safe_brain_dir_component`) và thuộc đúng `parent_id` (qua `parent.subagents` hoặc `resolve_subagent_lineage`), nếu không trả `404`.
- **Không giữ khóa `state.live` hay `AcpManager::state` trong lúc đọc SQLite hoặc gọi `/usr/bin/curl`.**
- **Không polling liên tục lúc nhàn rỗi** khi không có subagent đang hoạt động và người dùng không mở màn hình subagent.
- **Không dùng `window.confirm()`/`window.prompt()` ở PWA**, giữ nguyên toàn bộ cơ chế chống nuốt chữ IME tiếng Việt, không `.unwrap()`/`.expect()` trong code sản phẩm, dùng phép toán `saturating_*` và cắt chuỗi UTF-8 an toàn theo biên `char`.

---

## 3. Ràng buộc kỹ thuật (Constraints)

- **Biên phụ thuộc (`AGENTS.md`):**
  - `crates/core`: chỉ dùng `std`, `rusqlite`, `serde`, `serde_json`. Toàn bộ logic parse regex của `lsclient.go` và UUID transcript được viết bằng hàm phân tích chuỗi thuần `std`.
  - `crates/server`: chỉ phụ thuộc `agent-desk-core` và các crate server hiện có (cấm `gpui`).
- **Tương thích ngược chữ ký & wire contract:**
  - Giữ nguyên chữ ký công khai của `load_conversation_summaries`, `load_workspace_snapshot`, `load_workspace_snapshot_with_store`, `parse_transcript`, `load_session_messages`, `load_session_messages_with_store`.
  - Mọi trường mới trên `Session`, `SubagentInfo`, `PendingPermissionInfo` dùng `#[serde(default, skip_serializing_if = ...)]` để JSON cũ/mới deserialize an toàn hai chiều.
  - Chuẩn JSON HTTP mới theo đúng quy ước `camelCase` hiện có của toàn bộ REST API và Web UI (`subagents`, `waitingSubagents`, `parentSessionId`, `subagentName`, `hasPendingPermission`, `parentSession`, `subagent`, `hasMore`, `nextBeforeStep`, `lsCancelled`).
- **Thứ tự khóa chặt chẽ:**
  - Trong `AcpManager`: nếu cần tra cứu `subagent_resolver`, thực hiện **ngoài khóa** `inner.state` trước khi lấy `auto_approve.snapshot()` và trước khi `lock_unpoisoned(&inner.state)` (`subagent_resolver` → `auto_approve` → `init_mu` → `inner.state` → `subscribers`).
  - Trong `crates/server`: không giữ `RwLock<ServerLiveState>` khi đọc `conversation_summaries.db` hoặc chạy `cancel_cascade_direct` (`/usr/bin/curl`).

---

## 4. Các phương án đã cân nhắc (Approaches)

| Hướng | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 *(Đã chọn)*** | **Đủ luồng Runtime Subagents + Dừng thực sự qua Antigravity Language Server (`CancelCascadeInvocation` / `CancelCascadeSteps` bằng `/usr/bin/curl` stdin config), còn quyền duyệt đi qua Hooks + ACP hiện có.** | 0 dependency ngoài mới, giữ nguyên biên kiến trúc `AGENTS.md`, nút **Dừng Subagent** dừng được cả subagent chạy trực tiếp trong Antigravity Desktop IDE, không xáo trộn đường duyệt quyền Hooks/ACP đang ổn định. *(Chưa bắt các hộp thoại File Permission nội bộ không đi qua Hook/ACP — tách riêng sang Language Server client Chặng 2).* |
| **Cách 2** | **Toàn bộ Cách 1 + Dò & duyệt trực tiếp mọi tương tác chờ quyền trên Language Server (`InspectWaitingInteractionDirect` + `HandleCascadeUserInteraction`).** | Bắt được cả quyền ngoài Hook/ACP nhưng kéo toàn bộ schema trajectory protobuf/JSON nội bộ của Antigravity (~1.000 dòng) và tầng khử trùng lặp Hook vs LS ngay vào Chặng 4A, phình phạm vi ~1.7x và tăng rủi ro cho luồng duyệt quyền hiện tại. |
| **Cách 3** | **Chỉ xem & dừng mềm (không gọi Language Server).** | Đơn giản hơn chút ở `core`, nhưng với subagent do Antigravity Desktop IDE điều khiển ngoài ACP, trạng thái sẽ bật lại `running` sau khi hết `stop_guard`, không đáp ứng kỳ vọng của nút Dừng. |

**Lý do chọn Cách 1:** Khép kín mạch lạc toàn bộ cụm **Chặng 4A** với kiến trúc gọn, không nợ dependency, tách rạch ròi phần quyền LS sang Chặng 2 trong khi vẫn bảo đảm khả năng dừng subagent thật ngay trên macOS.

---

## 5. Thiết kế chi tiết theo tầng

### 5.1. `crates/core` — Models, Discovery, Transcript, Overlay, Language Server & ACP

#### 5.1.1. Mở rộng `crates/core/src/models.rs` & `crates/core/src/acp/wire.rs`
- Trong `crates/core/src/models.rs`:
  - Thêm struct công khai:
    ```rust
    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", default)]
    pub struct SubagentInfo {
        #[serde(deserialize_with = "deserialize_null_default")]
        pub id: String,
        #[serde(deserialize_with = "deserialize_null_default")]
        pub parent_id: String,
        #[serde(deserialize_with = "deserialize_null_default")]
        pub name: String,
        #[serde(default, skip_serializing_if = "String::is_empty", deserialize_with = "deserialize_null_default")]
        pub role: String,
        pub status: SessionStatus,
        #[serde(default, skip_serializing_if = "String::is_empty", deserialize_with = "deserialize_null_default")]
        pub summary: String,
        #[serde(default, skip_serializing_if = "String::is_empty", deserialize_with = "deserialize_null_default")]
        pub activity: String,
        #[serde(default, skip_serializing_if = "is_zero_usize", deserialize_with = "deserialize_null_default")]
        pub nesting_depth: usize,
        #[serde(default, skip_serializing_if = "is_false", deserialize_with = "deserialize_null_default")]
        pub has_pending_permission: bool,
        #[serde(
            rename = "updatedAt",
            alias = "updatedAtMs",
            alias = "updated_at_ms",
            deserialize_with = "deserialize_timestamp_ms"
        )]
        pub updated_at_ms: i64,
    }
    ```
  - Thêm vào `Session`:
    ```rust
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "deserialize_null_default")]
    pub subagents: Vec<SubagentInfo>,
    #[serde(default, skip_serializing_if = "is_false", deserialize_with = "deserialize_null_default")]
    pub waiting_subagents: bool,
    ```
    *(Kèm helper `pub fn has_active_subagent(&self) -> bool` trả `true` nếu có subagent nào `status == Running || status == WaitingPermission || has_pending_permission`, và `pub fn is_status_or_subagent_active(&self) -> bool` kiểm tra `status` của phiên hoặc `has_active_subagent()`).*
- Trong `crates/core/src/acp/wire.rs`:
  - Mở rộng `PendingPermissionInfo`:
    ```rust
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_name: Option<String>,
    ```
  - Bổ sung 2 method trên `PendingPermissionInfo`:
    - `pub fn effective_session_id(&self) -> &str`: trả `parent_session_id` (nếu non-empty sau trim) ngược lại trả `self.session_id`.
    - `pub fn belongs_to_session(&self, session_id: &str) -> bool`: trả `true` nếu `self.session_id == session_id` hoặc `self.parent_session_id.as_deref() == Some(session_id)`.
    - **Lưu ý tương thích `session_id`:** Với quyền sinh ra từ subagent, `PendingPermissionInfo::session_id` **giữ nguyên ID của subagent** (khớp Go reference) còn `parent_session_id` trỏ về ID phiên gốc top-level, giúp nút quyết định luôn điều phối về đúng subagent và nút `Xem subagent` mở đúng transcript của subagent đó!

#### 5.1.2. Discovery, Lineage, Hints & Transcript Subagent trong `crates/core/src/antigravity.rs`
- **Hằng số mới:** `pub const DEFAULT_SUBAGENT_SUMMARY_LIMIT: usize = 1000;`, `const MAX_SUBAGENT_LINEAGE_DEPTH: usize = 10;`, `const MAX_SYSTEM_TASK_CHARS: usize = 800;`.
- **Giữ nguyên tương thích `ConversationSummary` & thêm 2 cờ phân biệt nguồn `Running`:**
  - Giữ nguyên `derive_summary_status` và `ConversationSummary::status` cho các unit test hiện có.
  - Bổ sung vào `ConversationSummary`:
    - `pub raw_status_running: bool`: chỉ `true` khi `!killed && status.trim() == "CASCADE_RUN_STATUS_RUNNING"`.
    - `pub waiting_subagents_hint: bool`: `true` khi `!killed && status.trim() == "CASCADE_RUN_STATUS_IDLE" && not_fully_idle` và nằm trong cửa sổ `STALE_NOT_FULLY_IDLE_WINDOW_MS` (Antigravity đặt `not_fully_idle = true` lúc phiên cha tạm dừng chờ subagent nền).
- **Sửa truy vấn top-level trong `load_conversation_summaries`:**
  - Dùng `MODERN_TOP_LEVEL_SUMMARIES_SQL` / `LEGACY_TOP_LEVEL_SUMMARIES_SQL` lọc `WHERE COALESCE(TRIM(parent_conversation_id), '') = '' AND COALESCE(nesting_depth, 0) <= 0 ORDER BY last_modified_time DESC LIMIT ?1` để không bao giờ bị subagent chiếm mất suất của 300 phiên chính.
- **Đọc gộp top-level + subagents:**
  - Thêm struct `RawSubagentSummary`: `conversation_id`, `parent_conversation_id`, `nesting_depth: usize`, `title`, `status`, `updated_at_ms`, `derived_status: SessionStatus`, `not_fully_idle: bool`.
  - Thêm struct `AntigravitySummariesBundle { pub top_level: Vec<ConversationSummary>, pub subagents: Vec<RawSubagentSummary> }`.
  - `pub fn load_conversation_summaries_and_subagents(db_path: &Path, top_level_limit: usize, subagent_limit: usize, now_ms: i64) -> Result<AntigravitySummariesBundle, CoreError>`: mở DB read-only 1 lần duy nhất, chạy truy vấn top-level và truy vấn subagent (`WHERE COALESCE(TRIM(parent_conversation_id), '') != '' OR COALESCE(nesting_depth, 0) > 0 ORDER BY last_modified_time DESC LIMIT ?2`), hỗ trợ cả legacy schema thiếu `project_id`.
  - `pub fn resolve_root_parent_id(start_id: &str, parent_links: &HashMap<String, String>, top_level_ids: &HashSet<String>) -> Option<String>`: đi ngược `parent_conversation_id` tối đa `10` bước (có `visited` chống vòng lặp) tới khi gặp nút cha không còn parent (hoặc thuộc `top_level_ids`).
  - `pub struct SubagentLineage { pub root_parent_id: String, pub parent_id: String, pub nesting_depth: usize, pub summary_title: String }`:
  - `pub fn resolve_subagent_lineage(db_path: &Path, conversation_id: &str) -> Result<Option<SubagentLineage>, CoreError>`: truy vấn trực tiếp tối đa 10 lần `SELECT parent_conversation_id, nesting_depth, title FROM conversation_summaries WHERE conversation_id = ?1` để ánh xạ nhanh một `conversation_id` bất kỳ (kể cả khi `PreToolUse` / `AcpManager` cần kiểm tra tức thời mà không đọc lại 1.300 dòng).
- **Trích Hints tên/vai trò Subagent từ transcript cha (`extract_parent_subagent_hints`):**
  - `#[derive(Debug, Clone, PartialEq, Eq)] pub struct SubagentHint { pub name: String, pub role: String }`
  - `pub fn extract_parent_subagent_hints(transcript_path: &Path, parent_session_id: &str) -> HashMap<String, SubagentHint>`:
    - Đọc tuần tự `stream_transcript_steps` của phiên cha **trước** khi lọc `GENERIC` / `SYSTEM`:
      - Gặp tool call `invoke_subagent`: `name = clean(args["Role"])` fallback `clean(args["TypeName"])`, `role = clean(args["TypeName"])` → đẩy vào `pending_hints`.
      - Gặp tool call `swarm` với `args["action"]` (case-insensitive) == `"add"`: `name = clean(args["name"])`, `role = "swarm"` → đẩy vào `pending_hints`.
      - Ở các step `GENERIC` hoặc `SYSTEM` hoặc `content.contains("conversationId")` khi `!pending_hints.is_empty()`: tách UUID hợp lệ dạng `8-4-4-4-12` hex (ưu tiên sau key `conversationId`/`conversation_id`, fallback mọi UUID trong content) bằng hàm quét byte thuần `std` (không kéo crate `regex`), bỏ qua `parent_session_id` & UUID đã gắn, pop FIFO từ `pending_hints` và lưu key lowercase `uid`.
  - `pub fn resolve_subagent_display_name(subagent_id: &str, summary_title: &str, hints: Option<&HashMap<String, SubagentHint>>) -> (String, String)`:
    - Ưu tiên 1: `hints[subagent_id.to_lowercase()]` (`name`, `role`).
    - Ưu tiên 2: `summary_title.trim()` nếu khác rỗng và khác `subagent_id`.
    - Fallback: `(format!("Subagent #{}", sub_prefix_8), String::new())` (cắt an toàn theo `char`).
- **Parse Transcript Subagent (`parse_subagent_transcript_details`):**
  - `pub struct SubagentTranscriptDetails { pub messages: Vec<ChatMessage>, pub summary: String, pub activity: String }`
  - Mở rộng bộ máy nội bộ `parse_transcript` nhận `is_subagent: bool` (giữ nguyên `parse_transcript(path, sid)` gọi `is_subagent = false`):
    - Khi `is_subagent == true`, bước `<SYSTEM_MESSAGE>` **đầu tiên** (dù `source == "SYSTEM"` với `type == "SYSTEM_MESSAGE"` hay user step chưa có `<USER_REQUEST>` nhưng chứa `<SYSTEM_MESSAGE>`) không bị drop mà qua `extract_system_message_task(raw)` → gỡ tag XML/header hệ thống (nhưng ưu tiên giữ phần sau `content=` hoặc toàn văn bên trong thẻ `<SYSTEM_MESSAGE>` nếu không tách được header), cắt gọn an toàn ở `800` ký tự Unicode, gắn `role = "system"`. Mọi `SYSTEM_MESSAGE` thứ 2 trở đi bị bỏ qua như bình thường. Tin nhắn `role = "system"` này nằm bình thường trong danh sách `messages` và được phân trang đồng nhất bởi `paginate_messages_tail` (`DEFAULT_MESSAGES_LIMIT = 30`, `MAX_MESSAGES_LIMIT = 200` ở server; `DEFAULT_VISIBLE_MESSAGES = 30` ở Desktop), khớp `agent-manager`.
    - Trích `activity` hiện tại của lượt chạy gần nhất theo chuẩn hiển thị gọn (`update_focus`, `update_steps`, hoặc tool call cuối như `run_command` → `"Đang chạy: ..."`, `read_file` → `"read_file: <basename>"`, `invoke_subagent` → `"Đang gọi subagent..."`) và `summary` là nội dung không tổng hợp gần nhất.
  - Công khai `pub fn parse_subagent_transcript(transcript_path: &Path, subagent_id: &str) -> Result<Vec<ChatMessage>, CoreError>` và `pub fn parse_subagent_transcript_details(transcript_path: &Path, subagent_id: &str) -> Result<SubagentTranscriptDetails, CoreError>`.

#### 5.1.3. Tổng hợp Workspace, Overlay trực tiếp & Tải tin nhắn Subagent (`crates/core/src/workspace.rs`)
- Hằng số: `pub const MAX_IDLE_SUBAGENTS_PER_SESSION: usize = 10;`
- **Bảo toàn `base_status` không phá vỡ `Session` (`PartialEq` / `serde`):**
  - Thêm struct công khai:
    ```rust
    #[derive(Debug, Clone, Default)]
    pub struct WorkspaceSnapshotWithMeta {
        pub snapshot: WorkspaceSnapshot,
        pub base_statuses: HashMap<String, SessionStatus>,
        pub waiting_subagents_hints: HashSet<String>,
    }
    ```
  - Thêm `pub fn load_workspace_snapshot_with_meta(paths: &WorkspacePaths, store: Option<&SettingsStore>, now_ms: i64) -> Result<WorkspaceSnapshotWithMeta, CoreError>` (và giữ `load_workspace_snapshot_with_store` ủy quyền sang nó rồi trả về `meta.snapshot`).
  - Đối với từng phiên hợp nhất: trước khi chạy rollup subagent, `base_statuses[id]` được tính từ `raw_status_running` (`Running`), `Error` (`Error`), ngược lại `Idle`; nếu `waiting_subagents_hint == true` và `base_status == Idle`, đưa `id` vào `waiting_subagents_hints`.
- **Hàm trợ giúp đường dẫn transcript an toàn:**
  - `pub fn subagent_transcript_path(paths: &WorkspacePaths, subagent_id: &str) -> Option<PathBuf>`: xác thực `is_safe_brain_dir_component(subagent_id.trim())` và trả `<antigravity_brain_dir>/<sub_id>/.system_generated/logs/transcript.jsonl`.
- **Trong `load_workspace_snapshot_with_meta`:**
  - Gọi `load_conversation_summaries_and_subagents(&paths.antigravity_summaries_db, DEFAULT_SUMMARY_LIMIT, DEFAULT_SUBAGENT_SUMMARY_LIMIT, now_ms)`.
  - Xây dựng map ánh xạ `parent_conversation_id` từ mọi `RawSubagentSummary` và giải quyết `root_parent_id` cho từng subagent (chỉ gắn vào phiên gốc top-level không bị deleted/hidden).
  - Với mỗi phiên gốc có ít nhất 1 subagent: đọc `extract_parent_subagent_hints` 1 lần từ `<brain>/<root_id>/.system_generated/logs/transcript.jsonl` nếu file tồn tại.
  - Chuyển đổi từng `RawSubagentSummary` thành `SubagentInfo`:
    - Tên & vai trò qua `resolve_subagent_display_name`.
    - Nếu `status == Running` (hoặc `WaitingPermission`): đọc thêm `parse_subagent_transcript_details` để điền `activity` & `summary`; nếu `Idle`/`Error`: dùng luôn `title` / rỗng (tránh đọc toàn bộ transcript các subagent cũ lúc load snapshot).
    - Nếu subagent ở trạng thái `CASCADE_RUN_STATUS_IDLE` nhưng `not_fully_idle == true` và có child lồng đang chạy hoặc trong cửa sổ `STALE_NOT_FULLY_IDLE_WINDOW_MS`: coi `status = Running`.
  - Sắp xếp & giới hạn subagent của mỗi phiên bằng helper công khai `sort_and_cap_subagents(&mut Vec<SubagentInfo>)` (ưu tiên `WaitingPermission` → `Running` → `Error` → `Idle`, `updated_at_ms DESC`, `id ASC`; giữ toàn bộ non-idle + tối đa `10` idle gần nhất).
  - Cập nhật trường phiên cha bằng helper công khai `reconcile_parent_subagent_rollup(sess: &mut Session, base_status: SessionStatus, has_waiting_hint: bool, had_recently_stopped_subagent: bool)`:
    - Nếu có subagent `has_pending_permission` hoặc `status == WaitingPermission`: `sess.waiting_subagents = true`, `sess.status = SessionStatus::WaitingPermission`.
    - Else nếu có subagent `status == Running`: `sess.waiting_subagents = true`, `sess.status = if base_status == SessionStatus::WaitingPermission { SessionStatus::WaitingPermission } else { SessionStatus::Running }`; nếu `sess.activity.trim().is_empty()`, kế thừa `"{sub.name}: {sub.activity}"` từ subagent đang chạy đầu tiên có `activity`.
    - Else nếu `has_waiting_hint && !had_recently_stopped_subagent && base_status == SessionStatus::Idle`: `sess.waiting_subagents = true`, `sess.status = SessionStatus::Running`.
    - Else: `sess.waiting_subagents = false`, `sess.status = base_status` (hạ cấp sạch về `Idle` khi subagent cuối cùng đã dừng, đồng thời vẫn giữ `Running` nếu bản thân phiên cha là `CASCADE_RUN_STATUS_RUNNING`).
- **Overlay trạng thái trực tiếp cho `server` và `app` (`apply_live_subagent_overlay`):**
  - `pub fn apply_live_subagent_overlay(session: &mut Session, base_status: SessionStatus, has_waiting_hint: bool, pending_permissions: &[&PendingPermissionInfo], stopped_subagents: &HashMap<String, i64>, now_ms: i64)`:
    1. Áp `stopped_subagents` (còn hạn trong `SUBAGENT_STOP_GUARD_MS = 8_000` ms): ép subagent khớp ID về `SessionStatus::Idle`, `has_pending_permission = false`, `summary = "Đã dừng bởi người dùng"`, `activity.clear()`, và ghi nhận `had_recently_stopped_subagent = true`.
    2. Với mọi `perm` có `perm.parent_session_id.as_deref() == Some(&session.id)` (và không đang nằm trong danh sách mới stop khi quyền vừa đóng): cập nhật `sub.has_pending_permission = true`, `sub.status = SessionStatus::WaitingPermission` (hoặc chèn `SubagentInfo` tổng hợp vào `session.subagents` nếu `conversation_summaries.db` chưa kịp flush).
    3. Gọi `sort_and_cap_subagents` và `reconcile_parent_subagent_rollup(session, base_status, has_waiting_hint, had_recently_stopped_subagent)`.
    4. Khi `pending_permissions` chứa quyền từ subagent (có `subagent_name`): làm mới tóm tắt chờ của phiên cha ở UI/runtime khi phiên cha chưa có text chờ riêng.
- **Tải transcript 1 subagent có kiểm tra sở hữu (`load_subagent_messages_for_parent`):**
  - `pub fn load_subagent_messages_for_parent(paths: &WorkspacePaths, parent_session: &Session, subagent_id: &str, now_ms: i64) -> Result<Option<(SubagentInfo, Vec<ChatMessage>)>, CoreError>`:
    - Xác thực `sub_id = subagent_id.trim()` hợp lệ theo `is_safe_brain_dir_component`.
    - Tìm `SubagentInfo` khớp trong `parent_session.subagents`; nếu chưa có (ví dụ idle bị cắt khỏi top 10 hoặc DB vừa tạo): tra cứu `resolve_subagent_lineage(&paths.antigravity_summaries_db, sub_id)` xem `lineage.root_parent_id == parent_session.id` hay không; nếu không thuộc `parent_session.id` → trả `Ok(None)` (`404`).
    - Nếu thuộc `parent_session.id`: đọc `parse_subagent_transcript_details(&tx_path, sub_id)` (nếu file `transcript.jsonl` chưa tồn tại thì trả messages rỗng `Vec::new()` kèm `SubagentInfo`, không báo lỗi 404); cập nhật `activity`/`summary` mới nhất vào `SubagentInfo` và trả `Ok(Some((sub_info, details.messages)))`.
- **Phân giải nhanh `(root_parent_id, subagent_name)` cho Hooks & ACP:**
  - `pub fn resolve_subagent_parent_with_name(paths: &WorkspacePaths, conversation_id: &str) -> Result<Option<(String, String)>, CoreError>`:
    - Gọi `resolve_subagent_lineage(&paths.antigravity_summaries_db, conversation_id)`.
    - Nếu có lineage: đọc hints từ `<brain>/<root_parent_id>/.system_generated/logs/transcript.jsonl` (nếu tồn tại), gọi `resolve_subagent_display_name(conversation_id, &lineage.summary_title, Some(&hints))`, trả `Ok(Some((lineage.root_parent_id, display_name)))`.

#### 5.1.4. Module `crates/core/src/antigravity_ls.rs` — Khám phá & Dừng Subagent qua Antigravity Language Server
- Export `pub mod antigravity_ls;` từ `crates/core/src/lib.rs`.
- **Hằng số:**
  - `pub const SUBAGENT_STOP_GUARD_MS: i64 = 8_000;`
  - `pub const LS_POSITIVE_CACHE_TTL_MS: i64 = 8_000;`
  - `pub const LS_NEGATIVE_CACHE_TTL_MS: i64 = 10_000;`
  - `pub const LS_MAX_LOG_TAIL_BYTES: usize = 256 * 1024;`
  - `pub const LS_RPC_TIMEOUT_SECS: u64 = 2;`
  - `pub const LS_DISCOVERY_TIMEOUT_MS: u64 = 1_500;`
  - `pub const LS_MAX_TRAJECTORY_PAGES: usize = 50;`
- **Kiểu dữ liệu công khai:**
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct LsClientConfig {
      pub address: String,
      pub csrf_token: String,
      pub use_https: bool,
  }

  #[derive(Debug, Clone, PartialEq, Eq)]
  pub enum LsCancelOutcome {
      CancelledViaInvocation { address: String },
      CancelledViaSteps { address: String, step_count: usize },
  }
  ```
- **Hàm thuần phân tích & bảo mật (unit test 100% không cần tiến trình thật):**
  - `pub fn validate_loopback_address(raw: &str) -> Result<String, CoreError>`: chỉ chấp nhận `<host>:<port>` với `port` hợp lệ `1..=65535` và `host` thuộc `127.0.0.1`, `localhost`, hoặc `[::1]` (chặn mọi `\0`, CR/LF, khoảng trắng, ký tự `@`/`/`/`?`/`#`, và mọi IP không phải loopback — chống SSRF).
  - `pub fn validate_csrf_token(raw: &str) -> Result<String, CoreError>`: non-empty, không chứa CR/LF/`\0`/quote/dấu kiểm soát (tránh injection khi xuất file config curl qua stdin).
  - `pub fn parse_ls_process_and_log_output(ps_output: &str, log_output: &str) -> Vec<LsClientConfig>`:
    - Quét `log_output` lấy danh sách `(port, use_https)` từ dòng chứa `"listening on "` và `" port at <port> for HTTP"` / `"HTTPs"` (case-insensitive).
    - Quét từng dòng `ps_output` có `"language_server"`, trích `--csrf_token <token>` và tùy chọn `--https_server_port <port>`.
    - Sinh ứng viên theo đúng thứ tự: cổng từ flag `--https_server_port` trước, sau đó các cổng từ `log_output` theo thứ tự mới nhất → cũ nhất (`rev()`), loại trùng theo `127.0.0.1:<port>`.
  - `pub fn parse_lsof_listening_ports(lsof_output: &str) -> Vec<String>`: trích cổng `(127.0.0.1|localhost|*):<port> (LISTEN)` và trả danh sách `127.0.0.1:<port>` đã dedupe giữ nguyên thứ tự.
  - `pub fn order_ls_candidates(ps_output: &str, log_output: &str, lsof_output: &str) -> Vec<LsClientConfig>`:
    1. Cổng trong `parse_ls_process_and_log_output` có mặt trong `live_addrs` của `lsof` (hoặc toàn bộ nếu `lsof` rỗng) — loại bỏ cổng LSP TCP thuần.
    2. Các cổng còn lại trong `parse_ls_process_and_log_output`.
    3. Các cổng `lsof` sống còn lại ghép với CSRF token tìm thấy trong `ps_output` (`use_https = true`).
- **Discovery Cache & Process Execution:**
  - `pub fn discover_language_servers() -> Vec<LsClientConfig>` & `pub fn invalidate_ls_discovery_cache()`:
    - Nếu `ANTIGRAVITY_LS_ADDRESS` & `ANTIGRAVITY_CSRF_TOKEN` cùng được set: validate qua `validate_loopback_address` + `validate_csrf_token`, trả ngay `vec![LsClientConfig { address, csrf_token, use_https: false }]`.
    - Kiểm tra cache bảo vệ bằng `Mutex` toàn cục (`8s` positive / `10s` negative).
    - Khi cache hết hạn: chạy `ps ax -o command=` (dưới helper chờ timeout `LS_DISCOVERY_TIMEOUT_MS` bằng `try_wait` loop gọn và `kill()` nếu quá hạn), đọc đuôi tối đa `256 KiB` của `~/Library/Logs/Antigravity/language_server.log` và `~/Library/Logs/Antigravity IDE/language_server.log`, chạy `lsof -nP -iTCP -sTCP:LISTEN -c language_`, tổng hợp bằng `order_ls_candidates` và cập nhật cache.
- **Transport `/usr/bin/curl` an toàn (không thêm crate TLS/HTTP vào `core`):**
  - Danh sách allowlist tĩnh 4 method RPC được phép: `"CancelCascadeInvocation"`, `"GetCascadeTrajectory"`, `"GetCascadeTrajectorySteps"`, `"CancelCascadeSteps"`.
  - Tạo config stdin cho `/usr/bin/curl` bằng flag `--config -`:
    ```text
    header = "Content-Type: application/json"
    header = "x-codeium-csrf-token: <validated_csrf>"
    ```
    truyền body JSON qua `--data-binary @-` hoặc file tạm / tách stream rõ ràng? **Quyết định kỹ thuật *(Đề xuất của thiết kế)*:** dùng `--config -` để truyền **cả hai header lẫn `data` JSON** (đã escape chuẩn curl config hoặc ghi file tạm có `0600`? Không — truyền `url`, `header`, `data` thẳng qua stdin `--config -` với chuỗi JSON single-line từ `serde_json::to_string` escape `\` và `"`!), và kèm `--silent --show-error --max-time 2 --connect-timeout 1 --write-out "\n%{http_code}"` (+ `-k` khi scheme là `https` trên địa chỉ loopback đã xác thực). Nhờ đó **không để lộ CSRF token lẫn payload lên `ps`, không tạo file tạm rác trên đĩa, và đọc nguyên HTTP status + response body**.
  - Thử scheme ưu tiên (`https` trước nếu `use_https`, ngược lại `http` trước) rồi fallback sang scheme còn lại; nếu không server nào trả phản hồi HTTP, gọi `invalidate_ls_discovery_cache()`.
- **Hàm chính dừng cascade (`cancel_cascade_direct`) & biến thể lỗi `CoreError::Ls`:**
  - Bổ sung variant `CoreError::Ls(String)` vào `crates/core/src/models.rs` (`Display`: `"Language Server error: {msg}"`, giữ nguyên mọi variant hiện có).
  - `pub fn cancel_cascade_direct(conversation_id: &str) -> Result<LsCancelOutcome, CoreError>` (ủy quyền sang `cancel_cascade_with_rpc` có thể tiêm mock RPC trong unit test):
    - Kiểm tra `id = conversation_id.trim()` không rỗng và `!id.starts_with("agy-")`, lỗi trả `CoreError::Ls(...)`.
    - Không tìm thấy LS → trả `CoreError::Ls("no running Antigravity Language Server found".to_string())`.
    - Với từng `LsClientConfig`:
      1. Gọi `CancelCascadeInvocation` với `{"cascadeId": id}` → nếu 2xx trả `Ok(LsCancelOutcome::CancelledViaInvocation { address })`.
      2. Fallback: gọi `GetCascadeTrajectory` (`{"cascadeId": id}`), nếu `trajectory.steps.len() < numTotalSteps`, lặp tối đa `LS_MAX_TRAJECTORY_PAGES` lần gọi `GetCascadeTrajectorySteps` (`{"cascadeId": id, "stepOffset": steps.len()}`).
      3. Thu thập `stepIndices` có `status` là `"CORTEX_STEP_STATUS_RUNNING"`, `"CORTEX_STEP_STATUS_WAITING"`, hoặc `"CORTEX_STEP_STATUS_PENDING"`; nếu rỗng và `steps` không rỗng thì lấy `[steps.len() - 1]`.
      4. Gọi `CancelCascadeSteps` (`{"cascadeId": id, "stepIndices": indices}`) → nếu 2xx trả `Ok(LsCancelOutcome::CancelledViaSteps { address, step_count })`.

#### 5.1.5. Cập nhật `crates/core/src/acp/manager.rs`
- Thêm struct & callback resolver cho `AcpManager` để tránh tạo phụ thuộc vòng `acp <-> workspace`:
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct ResolvedSubagentParent {
      pub parent_session_id: String,
      pub subagent_name: String,
  }

  pub type SubagentParentResolver =
      Arc<dyn Fn(&str) -> Option<ResolvedSubagentParent> + Send + Sync>;
  ```
- Thêm `subagent_resolver: Mutex<Option<SubagentParentResolver>>` vào `ManagerInner` và method `pub fn set_subagent_resolver(&self, resolver: SubagentParentResolver)`.
- Cập nhật `handle_server_request`:
  1. **Trước** khi lấy `auto_approve_cfg` và `lock_unpoisoned(&inner.state)`: lấy clone của `subagent_resolver` (nếu có) và phân giải `resolved_parent = resolver(&parsed.session_id)`.
  2. Khi kiểm tra `has_active_uncancelled_turn`: cho phép `true` nếu `state.active_turns.get(&parsed.session_id)` đang chạy chưa cancel **HOẶC** `resolved_parent.as_ref()` có `parent_session_id` nằm trong `state.active_turns` chưa cancel! (Tránh bug auto-cancel nhầm quyền từ subagent trong phiên ACP).
  3. Khi tính Auto-Approve: dùng `effective_sid = resolved_parent.as_ref().map_or(parsed.session_id.as_str(), |p| p.parent_session_id.as_str())` và `project_name = state.session_projects.get(effective_sid)`.
  4. Khi chèn `PendingPermission` & phát `AcpEvent::PermissionRequested`: gắn `parent_session_id` & `subagent_name` từ `resolved_parent` (lưu `parent_session_id` cả trong struct `PendingPermission` nội bộ).
- Cập nhật `sweep_auto_approve_pending`: đọc `effective_sid = perm.parent_session_id.as_deref().unwrap_or(&perm.session_id)` để tra `session_projects` và gọi `resolve_auto_approve_option_id`.
- Cập nhật `cancel_session`: khi hủy `sid`, lọc thêm các `pending_permissions` có `perm.parent_session_id.as_deref() == Some(sid)` để khi người dùng bấm Dừng **phiên cha**, mọi quyền ACP đang treo của subagent trực thuộc cũng được thu hồi sạch sẽ.

---

### 5.2. `crates/server` — REST Endpoints, Hook Routing, Live Overlay & Coordinated Stop

- **`crates/server/src/hook_bridge.rs`:**
  - Cập nhật `register_permission` nhận thêm `parent_session_id: Option<String>` và `subagent_name: Option<String>`, điền vào `PendingPermissionInfo`.
  - Cập nhật `sweep_auto_approve_pending` sử dụng `entry.info.effective_session_id()` khi tra `session_projects` và gọi `evaluate_auto_approve`.
  - Bổ sung `pub fn deny_all_for_session(&self, session_id: &str, reason: &str) -> Vec<PendingPermissionInfo>`: tìm và gửi `HookDecision { allow: false, reason: Some(reason.to_string()), answers: None }` cho mọi quyền đang chờ có `entry.info.belongs_to_session(session_id)`.
  - Cập nhật `has_pending_for_session`: kiểm tra `entry.info.belongs_to_session(sid)` để phiên cha luôn được coi là đang chờ duyệt khi subagent còn hook permission.

- **`crates/server/src/live.rs`:**
  - Thêm `pub stopped_subagents: HashMap<String, i64>` (`subagent_id -> stopped_at_ms`) vào `ServerLiveState`.
  - Bổ sung `record_subagent_stopped(&mut self, subagent_id: &str, now_ms: i64)` và `active_stopped_subagents(&mut self, now_ms: i64) -> HashMap<String, i64>` (tự dọn các entry quá hạn `SUBAGENT_STOP_GUARD_MS`).
  - Cập nhật `effective_status`: kiểm tra `perm.belongs_to_session(&session.id)` (độ ưu tiên `WaitingPermission` > `Running` > `Error` > `session.status`).

- **`crates/server/src/routes.rs` & `crates/server/src/runtime.rs`:**
  - Đăng ký thêm 2 protected routes trong `build_router`:
    - `GET /api/sessions/{id}/subagents/{subagent_id}/messages` → `get_subagent_messages`
    - `POST /api/sessions/{id}/subagents/{subagent_id}/stop` → `stop_subagent_handler`
  - **Trong `merge_live_sessions_with_overrides_aligned` / `load_merged_snapshot`:**
    - `load_merged_snapshot` gọi `load_workspace_snapshot_with_meta` (thay cho `load_workspace_snapshot_with_store`) để giữ `base_statuses` và `waiting_subagents_hints`.
    - Sau khi trộn `synthetic_sessions` và chuẩn hóa hierarchy, chạy `apply_live_subagent_overlay` trên từng phiên (truyền `base_status` — nếu là synthetic session mới chưa có trong `base_statuses` thì dùng `SessionStatus::Idle` — cùng `waiting_subagents_hints`, snapshot `pending_permissions` và `stopped_subagents` còn hạn từ `live`), rồi áp `session.status = live.effective_status(session)` và giữ nguyên `session.waiting_subagents`.
  - **Wiring `SubagentParentResolver` trong `runtime.rs::start_inner`:**
    - Ngay khi khởi động server nhúng (`start_embedded_server` / `start_embedded_server_on_ephemeral_port`), gọi `acp.set_subagent_resolver(...)` theo `paths.clone()` để cả desktop lẫn integration test của `crates/server` đều tự phân giải được ACP permission từ subagent.
  - **Trong `is_session_active`:**
    - Kiểm tra `session.is_status_or_subagent_active()`, `live.pending_permissions.values().any(|p| p.belongs_to_session(&session.id))`, và `hook_bridge.has_pending_for_session(&session.id)`. (Do đó `DELETE /api/sessions/{id}` và `PUT /api/sessions/{id}/project` đều tự động trả `409 session_active` khi có subagent đang chạy/chờ duyệt, và được gỡ ngay sau khi dừng subagent cuối cùng!).
  - **`GET /api/sessions/{id}/subagents/{subagent_id}/messages`:**
    - Query params giống `get_session_messages`: `limit` (default `DEFAULT_MESSAGES_LIMIT = 30`, clamped `1..=MAX_MESSAGES_LIMIT = 200` — dùng chung helper `parse_limit_param`) và `beforeStep` (`parse_before_step_param`).
    - Giải quyết `parent_session = resolve_session(&state, &id).await?` (`404 session_not_found`).
    - Chạy `spawn_blocking` gọi `load_subagent_messages_for_parent(&paths, &parent_session, &subagent_id, now_epoch_ms())`:
      - Nếu `None` → `404` với code `"subagent_not_found"`.
      - Áp overlay trực tiếp (`apply_live_subagent_overlay` lên bản sao `parent_session` theo `base_status` tương ứng để đồng nhất trạng thái `SubagentInfo` với `/api/state`), phân trang `paginate_messages_tail(messages, limit, before_step)` (bao gồm tin nhắn `role = "system"` đầu tiên trong luồng tin nhắn chuẩn).
    - Trả về `200 OK`:
      ```json
      {
        "parentSession": { "...Session..." },
        "subagent": { "...SubagentInfo..." },
        "messages": [ "...ChatMessage..." ],
        "hasMore": false,
        "nextBeforeStep": null
      }
      ```
  - **Dừng Subagent phối hợp (`stop_subagent_coordinated`) & `POST /api/sessions/{id}/subagents/{subagent_id}/stop` & `EmbeddedServerHandle::stop_subagent`:**
    - Struct kết quả `StopSubagentOutcome`: `{ pub ok: bool, pub subagent_id: String, pub ls_cancelled: bool, pub warning: Option<String> }` (`#[serde(rename_all = "camelCase")]`).
    - Quy trình dùng chung cho cả HTTP handler lẫn Desktop (`runtime.rs::EmbeddedServerHandle::stop_subagent`):
      1. Tải `parent_session` (HTTP dùng `resolve_session`; Desktop truyền `paths` + kiểm tra ownership trên snapshot hoặc `resolve_subagent_lineage`) và xác thực `subagent_id` hợp lệ + thuộc `parent_session.id` (`404 subagent_not_found` nếu không thuộc).
      2. Ghi `live.record_subagent_stopped(&sub_id, now_ms)` dưới khóa `state.live`.
      3. Từ chối mọi `HookBridge` pending permission của `sub_id` (`deny_all_for_session(&sub_id, "Stopped by user")`) + gọi `resolve_hook_permission_in_live` cho từng perm vừa hủy.
      4. Thử hủy ở `acp.cancel_session(&sub_id)` (best-effort, bỏ qua lỗi nếu `sub_id` không nằm trong ACP).
      5. Ngoài khóa `live`: nếu `parent_session.agent_type == AgentType::Antigravity && !sub_id.starts_with("agy-")`: chạy `cancel_cascade_direct(&sub_id)` trong `spawn_blocking`:
         - `Ok(_)` → `ls_cancelled = true, warning = None`
         - `Err(err)` → `ls_cancelled = false, warning = Some(err.to_string())` (vẫn thành công ở tầng UX với `stop_guard`, không fail `POST`).
      6. Cập nhật lại timestamp `record_subagent_stopped(&sub_id, now_epoch_ms())` và gọi `emit_metadata_resync(&state)` để cả Mobile PWA lẫn Desktop GPUI cập nhật ngay.
    - **Dừng phiên cha phối hợp (`stop_session_coordinated`) trong `POST /api/sessions/{id}/stop` & `EmbeddedServerHandle::stop_session`:**
      1. Gọi `acp.cancel_session(&session_id)` (hủy turn ACP của phiên cha và thu hồi quyền ACP của cả phiên cha lẫn subagent con).
      2. Từ chối mọi `HookBridge` pending permission thỏa `perm.belongs_to_session(&session_id)` (`reason = "Stopped by user"`) + cập nhật `live` và phát `WsServerMessage` / `ServerUiEvent`.
      3. Nếu phiên cha tồn tại trong snapshot/live và có các subagent đang chạy hoặc chờ duyệt (`active_sub_ids`): ghi nhận `live.record_subagent_stopped(&sub_id, now_ms)` (`8s` guard) cho từng `sub_id`, gọi best-effort `acp.cancel_session(&sub_id)`, và với từng `sub_id` thuộc phiên `Antigravity` không mang tiền tố `agy-` gọi best-effort `cancel_cascade_direct(&sub_id)` trên `spawn_blocking`, rồi cập nhật lại timestamp `stopped_subagents` và gọi `emit_metadata_resync(&state)`.
      4. **Ranh giới rõ ràng:** `stop_session_coordinated` **không** gọi `cancel_cascade_direct` lên chính `parent_session_id` (việc dừng phiên cha chạy độc lập bên ngoài ACP thuộc phần Language Server client Chặng 2).
    - Bổ sung trên `EmbeddedServerHandle` (`crates/server/src/runtime.rs`):
      - `pub fn stop_subagent(&self, parent_session_id: &str, subagent_id: &str) -> Result<StopSubagentOutcome, String>`
      - `pub fn stop_session(&self, session_id: &str) -> Result<(), String>`
      - `pub fn active_stopped_subagents(&self) -> HashMap<String, i64>` (để Desktop GPUI đồng bộ cả các subagent vừa bị dừng từ Mobile PWA).
  - **Cập nhật `handle_pre_tool_use_hook` & `handle_hook`:**
    - Trong `handle_pre_tool_use_hook`:
      1. Dùng `raw_sid = payload.conversation_id.trim()`.
      2. Trong `spawn_blocking`, gọi `resolve_subagent_parent_with_name(&paths, raw_sid)` → nhận `Option<(parent_session_id, subagent_name)>`.
      3. `effective_sid = parent_session_id.as_deref().unwrap_or(raw_sid)`.
      4. Kiểm tra tombstone deleted session trên cả `raw_sid` lẫn `effective_sid` (chỉ mở reading nhẹ khi `settings_store` có sẵn).
      5. Trong khóa đọc `state.live`:
         - `is_acp_direct = live.streaming_turns.contains_key(raw_sid)`
         - `is_acp_parent = parent_session_id.as_deref().is_some_and(|pid| live.streaming_turns.contains_key(pid))`
         - Nếu thiếu `project_name` từ hook payload, fallback tìm trong `live.synthetic_sessions.get(effective_sid)`.
      6. Chặn `if is_acp_direct && !is_ask { return raw_json_ok(r#"{"decision":"ask"}"#); }` (chỉ pass-through ACP cho chính phiên được ACP điều khiển trực tiếp; **không** pass-through cho subagent chạy dưới tiến trình nền của phiên cha nếu hook chính là kênh chặn!).
      7. Gọi `evaluate_auto_approve(&auto_cfg, effective_sid, project_name.as_deref(), tool_name, &questions)` (thừa kế Auto-Approve của phiên cha!).
      8. Với kiểm tra manual: `if !is_acp_direct && !is_acp_parent && !state.hook_bridge.is_remote_intercept()` mới trả `"ask"` — còn nếu phiên cha đang chạy ACP turn hoặc `remote_intercept` đang bật thì chặn để user duyệt từ xa!
      9. Khi gọi `hook_bridge.register_permission(...)`, truyền kèm `parent_session_id` & `subagent_name`.
      10. Trong `build_permission_push_payload(&info)`:
          - Nếu `info.parent_session_id` có giá trị: `title = "⚡ Cần duyệt lệnh · <subagent_name>"`, `url = format!("/#/session/{}/subagent/{}", parent_id, info.session_id)`, `session_id = parent_id`.
    - Trong `handle_hook`:
      - Sau khi xử lý `Stop`, `PostToolUse`, `PostInvocation`, hoặc `SessionStart` có `conversation_id` hợp lệ (không rỗng), gọi `emit_metadata_resync(&state)` (throttle/nhẹ hoặc phát thẳng khi chỉ `Stop`/`SessionStart`/`PostToolUse` — tương tự nhánh cập nhật state của Go) để danh sách subagents cập nhật ngay cả khi không đợi timer!
    - Trong `resolve_hook_permission_in_live` và nhánh `decide_permission` của ACP: phát `emit_metadata_resync` (hoặc `ServerUiEvent::WorkspaceMetadataChanged` + `WsServerMessage::Resync`) khi quyền vừa xử lý mang `parent_session_id.is_some()`, giúp danh sách subagents trong parent chat bỏ ngay trạng thái `waiting_permission`.

---

### 5.3. `crates/app` — Pure State (`state.rs`), Wiring (`main.rs`) & Giao diện GPUI (`view.rs`)

#### 5.3.1. Pure State trong `crates/app/src/state.rs`
- Mở rộng `ChatViewMode`:
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq, Default)]
  pub enum ChatViewMode {
      #[default]
      Chat,
      Diff,
      Subagent { parent_session_id: String, subagent_id: String },
  }
  ```
- Mở rộng `WorkspaceState`:
  - `pub base_session_statuses: HashMap<String, SessionStatus>` & `pub waiting_subagents_hints: HashSet<String>` (cập nhật qua `replace_snapshot_with_meta(&mut self, meta: WorkspaceSnapshotWithMeta, overrides: Option<&StateOverrides>, now_ms: i64)` để phân biệt `Running` gốc với `Running` suy ra từ subagent).
  - `pub subagent_messages: HashMap<String, Vec<ChatMessage>>` (cache theo `subagent_id`, giới hạn dọn cũ nếu quá nhiều hoặc giữ đơn giản theo session).
  - `pub subagent_loading: Option<String>` (`subagent_id` đang nạp).
  - `pub subagent_error: Option<String>` (lỗi nạp transcript hoặc cảnh báo nhẹ khi dừng subagent).
  - `pub subagent_stopping_ids: HashSet<String>` (chống bấm đúp khi đang gọi `stop_subagent`).
  - `pub stopped_subagents: HashMap<String, i64>` (`subagent_id -> stopped_at_ms`, giữ cửa sổ `8_000` ms cục bộ ngay cả khi `server_handle` không hoạt động, và gộp thêm từ `server_handle.active_stopped_subagents()` lúc reload).
- **Cập nhật các hàm tính toán thuần trên `WorkspaceState`:**
  - `apply_subagent_overlays_to_snapshot(&mut self, now_ms: i64)`: thu thập các `PendingPermissionInfo` đang có trong `self.pending_permissions` và `stopped_subagents` còn hạn `SUBAGENT_STOP_GUARD_MS`, gọi `apply_live_subagent_overlay` (với `base_status` từ `self.base_session_statuses` và `waiting_subagents_hints`) lên từng phiên trong `self.snapshot.sessions` (cũng chạy trong `replace_snapshot_with_meta` và sau `apply_hook_permission_requested` / `apply_hook_permission_resolved` / `apply_acp_event`).
  - `effective_session_status(&self, session: &Session) -> SessionStatus`:
    - `self.pending_permissions.values().any(|perm| perm.belongs_to_session(&session.id))` → `WaitingPermission`
    - Else `self.streaming_turns.contains_key(&session.id)` → `Running`
    - Else `self.session_errors.contains_key(&session.id)` → `Error`
    - Else `session.status` (đã gồm kết quả hạ cấp từ `base_status` sau `apply_live_subagent_overlay`).
  - `effective_waiting_subagents(&self, session: &Session) -> bool`: trả `true` nếu `session.waiting_subagents` hoặc `self.pending_permissions.values().any(|p| p.parent_session_id.as_deref() == Some(&session.id))` hoặc `session.has_active_subagent()`.
  - `pending_permissions_for_active(&self) -> Vec<&PendingPermissionInfo>`:
    - Nếu `self.new_session_draft.is_some()` → rỗng.
    - Nếu `ChatViewMode::Subagent { subagent_id, .. }` → lọc `perm.session_id == *subagent_id` (chỉ hiện các quyền của chính subagent đang mở xem!).
    - Ngược lại (`Chat` / `Diff`) → lọc `perm.belongs_to_session(selected_session_id)` (gom đủ cả quyền phiên cha lẫn mọi subagent của phiên cha!).
  - `apply_hook_permission_requested(&mut self, info: PendingPermissionInfo) -> bool`:
    - Kiểm tra `target_id = info.effective_session_id()` có nằm trong `snapshot.sessions` hoặc `synthetic_sessions` hay chưa (thay vì chỉ check `info.session_id` vốn là subagent ID và luôn trigger reload thừa).
  - `open_subagent(&mut self, parent_session_id: String, subagent_id: String)`: đảm bảo `selected_session_id == Some(parent_session_id)`, tắt `new_session_draft`, chuyển `self.chat_view_mode = ChatViewMode::Subagent { parent_session_id, subagent_id }`, xóa `subagent_error`, reset `visible_message_limit = DEFAULT_VISIBLE_MESSAGES`.
  - `close_subagent(&mut self)`: nếu đang ở `ChatViewMode::Subagent { .. }`, đặt về `ChatViewMode::Chat`, xóa `subagent_loading`/`subagent_error`.
  - `active_subagent_info(&self) -> Option<(&Session, Option<&SubagentInfo>)>`: trả về phiên cha + `SubagentInfo` nếu đang ở `ChatViewMode::Subagent`.
  - `has_any_active_subagent_for_poll(&self) -> bool`: trả `true` khi bất kỳ phiên nào trong `snapshot.sessions` có `has_active_subagent()` **HOẶC** đang ở `ChatViewMode::Subagent`.
  - `is_session_active_for_mutation(&self, session_id: &str) -> bool`: dùng chung cho `view.rs` (`is_session_active_for_metadata`), kiểm tra `streaming_turns`, `pending_permissions` với `belongs_to_session`, và `effective_session_status` / `has_active_subagent()`.
  - `build_chat_rows(&self)` khi ở `ChatViewMode::Subagent { subagent_id, .. }`: đọc từ `self.subagent_messages.get(subagent_id)` (phân trang `LoadMore` như chat bình thường, **không** render `StreamingTurn` của phiên cha vào khung subagent).
  - Cập nhật `select_session`: nếu đổi sang phiên khác khi đang ở `ChatViewMode::Subagent` thì tự thoát về `ChatViewMode::Chat`.

#### 5.3.2. `crates/app/src/main.rs` & `crates/app/src/view.rs` (GPUI)
- **Trong `crates/app/src/main.rs`:**
  - Sau khi tạo `acp_manager`, gọi `acp_manager.set_subagent_resolver(...)` dùng `paths.clone()` gọi `resolve_subagent_parent_with_name(&paths, sid)` chuyển sang `ResolvedSubagentParent`.
- **Trong `crates/app/src/view.rs`:**
  - **Inbox Cột 2 (`render_session_card`):**
    - Nếu `effective_status == Running && self.state.effective_waiting_subagents(sess)` → pill hiển thị **`"Chờ subagent"`** (màu hổ phách/cyan dịu phân biệt với `"Đang chạy"`).
    - Nếu `!sess.subagents.is_empty()` và có subagent active: thêm dòng gọn bên dưới tóm tắt (ví dụ **`"Subagent: <tên 1>, <tên 2> (+N)"`** với chấm amber nếu đang `waiting_permission`, xanh nếu `running`).
  - **Thẻ danh sách Subagents trong Chat phiên cha (`render_subagents_card` trong `render_chat`):**
    - Đặt ngay dưới `branch-origin-banner` (trước `body_container` hoặc đầu danh sách nếu gọn — cố định một khối gọn có thể thu gọn/mở rộng để không trôi mất khi chat dài):
      - Khi có subagent đang hoạt động (`Running` / `WaitingPermission`): mở sẵn, hiển thị tối đa danh sách active (`chấm trạng thái + tên + role + activity/summary + trạng thái + nút Xem / nút ■ Dừng nhanh`), và thanh toggle `"Đã hoàn tất (M)"` cho các subagent đã xong.
      - Khi không còn subagent đang hoạt động: thu gọn thành 1 dòng nhấn mở **`"Subagents · N đã xong ▾"`**.
  - **Permission Card & Question Wizard Card (`render_permission_card`, `render_question_wizard_card`):**
    - Nếu `perm.parent_session_id.is_some()`:
      - Hiển thị badge **`"Subagent: <subagent_name>"`** trong header của card.
      - Nếu hiện **không** ở `ChatViewMode::Subagent` trỏ đúng `perm.session_id`: thêm nút **`"Xem subagent"`** ở thanh action để nhảy thẳng sang `open_subagent(parent_id, perm.session_id)`.
  - **Khung xem Subagent Read-Only ở Cột 3 (`ChatViewMode::Subagent`):**
    - **Header Cột 3:** Hiện nút **`← Phiên cha`**, tên subagent + badge `role`, trạng thái (`Cần duyệt` / `Đang chạy` / `Rảnh` / `Lỗi`), và nút **`■ Dừng Subagent`** (khi subagent `Running` / `WaitingPermission` / `has_pending_permission`; trạng thái disable `"Đang dừng..."` khi `subagent_stopping_ids` chứa ID), kèm nút `Làm mới`.
    - **Nội dung danh sách (`chat_list`):** Hiển thị `role == "system"` thành card nền nổi **"Nhiệm vụ giao cho Subagent"** ở đầu transcript; các bước user/assistant/tool/thinking dùng chung renderer gọn với chat nhưng **tắt nút `Rẽ nhánh`**; nút `Tải thêm tin cũ` hoạt động bình thường.
    - **Phần đáy:** Thay Composer bằng thanh trạng thái read-only **`"Đang xem tiến độ Subagent (chỉ đọc)"`** + nút **`"Quay về phiên cha"`** (và vẫn render `render_pending_permissions` nếu chính subagent này có quyền chờ duyệt).
    - **Phím `Esc` trong `on_root_key_down`:** Khi không mở modal/popover/inline rename và không ở IME composition, nếu đang ở `ChatViewMode::Subagent` thì quay về `ChatViewMode::Chat` của phiên cha (`close_subagent`).
  - **Hành động Dừng Subagent & Dừng Phiên Cha trên Desktop (`handle_stop_subagent`, `handle_cancel_active_turn`, `reload`):**
    - `handle_stop_subagent`: đánh dấu `subagent_stopping_ids` + `stopped_subagents` (`now_ms`); nếu có `self.server_handle` chạy `handle.stop_subagent(&parent_id, &sub_id)` trên `background_executor` (ngược lại fallback `acp.cancel_session(&sub_id)` + `cancel_cascade_direct(&sub_id)`). Khi xong bỏ khỏi `subagent_stopping_ids`, ghi `warning` (nếu có) dạng thông báo nhẹ, và gọi `self.reload(cx)`.
    - `handle_cancel_active_turn`: nếu có `self.server_handle`, gọi `handle.stop_session(&session_id)` trên `background_executor` để huỷ luôn hook permissions và các subagent đang chạy của phiên cha qua Language Server (fallback `self.acp.cancel_session(&session_id)` nếu `server_handle` là `None`).
    - `reload(cx)`: sử dụng `load_workspace_snapshot_with_meta` + trộn `server_handle.active_stopped_subagents()` vào `self.state.stopped_subagents` trước khi gọi `replace_snapshot_with_meta`.
  - **Polling có điều kiện (`_subagent_poll_task`) & Đồng bộ `WorkspaceMetadataChanged`:**
    - Thêm `_subagent_poll_task: Task<()>` vòng lặp nền nghỉ mỗi `3s`; mỗi nhịp kiểm tra nếu `self.state.has_any_active_subagent_for_poll()` == `true` (và chưa quá tải reload đang chạy), mới kích hoạt làm mới `reload` / nạp lại `subagent_messages` cho subagent đang xem! Khi nhàn rỗi không tốn CPU/SQLite I/O.
    - Khi nhận `ServerUiEvent::WorkspaceMetadataChanged` trong `_server_ui_pump_task`, gọi `self.reload(cx)` và nếu đang ở `ChatViewMode::Subagent`, đồng thời gọi `request_subagent_messages_load(...)`.
  - Cập nhật `is_session_active_for_metadata` dùng `self.state.is_session_active_for_mutation(session_id)` để bảo vệ Move Project & Delete Session trên Desktop khỏi thao tác nhầm lúc có subagent đang chạy.

---

### 5.4. `web/` — Mobile PWA & Rebuild `web/dist/`

- **`web/src/types.ts`:**
  - Thêm interface `SubagentInfo`:
    ```ts
    export interface SubagentInfo {
      id: string;
      parentId: string;
      name: string;
      role?: string;
      status: SessionStatus;
      summary?: string;
      activity?: string;
      nestingDepth?: number;
      hasPendingPermission?: boolean;
      updatedAt: number;
    }
    ```
  - Thêm vào `Session`: `subagents?: SubagentInfo[]`, `waitingSubagents?: boolean`.
  - Thêm vào `PendingPermissionInfo`: `parentSessionId?: string`, `subagentName?: string`.
  - Thêm `SubagentMessagesResponse` (`parentSession`, `subagent`, `messages`, `hasMore`, `nextBeforeStep`) và `StopSubagentResponse` (`ok`, `subagentId`, `lsCancelled`, `warning?`).
  - Thêm helper `effectivePermissionSessionId(perm)` & `permissionBelongsToSession(perm, sessionId)` & `hasActiveSubagent(session)`.
- **`web/src/api.ts`:**
  - Thêm `ERROR_CODE_MESSAGES.subagent_not_found = "Không tìm thấy subagent này hoặc không thuộc phiên đã chọn."`.
  - Thêm `getSubagentMessages(parentId, subagentId, opts?: { limit?: number; beforeStep?: number }): Promise<SubagentMessagesResponse>` gọi `GET /api/sessions/${encodeURIComponent(parentId)}/subagents/${encodeURIComponent(subagentId)}/messages`.
  - Thêm `stopSubagent(parentId, subagentId): Promise<StopSubagentResponse>` gọi `POST /api/sessions/${encodeURIComponent(parentId)}/subagents/${encodeURIComponent(subagentId)}/stop`.
- **`web/src/App.tsx`:**
  - Mở rộng phân tích URL hash hỗ trợ cả:
    - `#/session/:id`
    - `#/session/:id/subagent/:subId` → lưu `activeSessionId` + `activeSubagentId`.
  - Gom quyền duyệt cho phiên đang mở: `activeSessionPermissions` lọc bằng `permissionBelongsToSession(p, activeSessionId)`.
  - Trong WS handler `permissionRequested` / `permissionResolved`: kiểm tra `permissionBelongsToSession` với `activeSessionId` và `p.effectiveSessionId` trong danh sách `sessions`; nếu chưa tồn tại thì gọi `loadState()`.
  - **Polling có điều kiện khi trang đang hiển thị (`document.visibilityState === "visible"`):** cứ mỗi `3500ms`, **chỉ khi** có phiên mang `hasActiveSubagent(s)` hoặc đang mở `activeSubagentId`, gọi `loadState()` (và tăng `refreshSignal` cho `SubagentDetail`). Khi nhàn rỗi hoàn toàn không chạy request nền thừa.
- **`web/src/components/SessionInbox.tsx`:**
  - `permsBySession`: đánh index theo `perm.parentSessionId?.trim() || perm.sessionId` (nếu một quyền thuộc subagent, cộng dồn lên phiên gốc!).
  - `effectiveStatus(sess, ...)`: nâng lên `"waiting_permission"` nếu có quyền trong `permsBySession.get(sess.id)` hoặc có subagent `waiting_permission`/`hasPendingPermission`; nâng lên `"running"` nếu `hasActiveSubagent(sess)`.
  - Pill trạng thái: khi `status === "running" && sess.waitingSubagents` → hiển thị **`"Chờ subagent"`** (`.badge-subagent`).
  - Trên thẻ phiên cha có subagent đang hoạt động: hiển thị dòng ngắn **`"Subagent: <tên1>, <tên2> (+N)"`** với chấm amber khi có subagent chờ duyệt, chấm xanh khi đang chạy.
- **`web/src/components/QuestionWizardCard.tsx` & `web/src/components/SessionDetail.tsx`:**
  - Cả `PermissionCard` lẫn `QuestionWizardCard` hiển thị pill **`Subagent: {perm.subagentName}`** khi `perm.subagentName` có giá trị, kèm nút **`Xem subagent`** (khi truyền callback `onOpenSubagent`) — ẩn nút này khi đang ở trong chính `SubagentDetail`.
  - Trong `SessionDetail.tsx`:
    - Bổ sung **`SubagentsCard`** (đặt ngay dưới header/banner nguồn nhánh của khung Chat): tự mở khi có subagent `running`/`waiting_permission`, tự thu gọn 1 dòng `"Subagents · N đã xong"` khi tất cả đã xong; mỗi dòng subagent bấm mở `#/session/:id/subagent/:subId` và có nút dừng nhanh.
    - Cập nhật `isBusyActive` / bảo vệ Chuyển Dự án & Xóa phiên trong Action Sheet kiểm tra thêm `hasActiveSubagent(session)`.
- **Component mới `web/src/components/SubagentDetail.tsx` + `web/src/styles.css`:**
  - Header cố định: nút `←` quay về `#/session/:id`, tên subagent + badge vai trò, pill trạng thái, nút **`■ Dừng`** khi đang chạy/chờ duyệt (touch target `>= 44px`).
  - Thân trang: lỗi/cảnh báo dừng nhẹ (nếu `warning` có nội dung), nút `Tải tin nhắn cũ hơn` (`beforeStep`), thẻ **"Nhiệm vụ được giao"** riêng cho tin nhắn `role === "system"`, bong bóng chat/tool/thinking **chỉ đọc** (không có nút `Rẽ nhánh`), các `PermissionCard` / `QuestionWizardCard` lọc riêng `p.sessionId === subagentId`.
  - Chân trang: thanh read-only `"Đang xem tiến độ Subagent (chỉ đọc)"` + nút `Về phiên cha`.
- **Tái tạo `web/dist/`:** chạy `npm --prefix web run typecheck && npm --prefix web run build` để `crates/server` nhúng bản PWA mới qua `rust-embed`.

---

## 6. Phần để ngỏ cho người triển khai, Quyết định thiết kế & Tiêu chí nghiệm thu

### Các quyết định kỹ thuật đã chốt trong thiết kế *(Builder-Check Calls)*
- **Tách `WorkspaceSnapshotWithMeta` (`base_statuses` + `waiting_subagents_hints`) khỏi `Session`:** `load_workspace_snapshot_with_meta` giữ nguyên `Session` (không thêm field `#[serde(skip)]` làm vỡ `PartialEq` tests) lẫn chữ ký `derive_summary_status` cũ, đồng thời cho phép `apply_live_subagent_overlay` ở cả `server` và `app` (`active_stopped_subagents()`) hạ cấp sạch `parent.status` về `Idle` và gỡ `409 session_active` ngay khi subagent cuối cùng bị dừng, trong khi vẫn giữ `Running` nếu bản thân phiên cha là `CASCADE_RUN_STATUS_RUNNING`.
- **Phạm vi Dừng Phiên Cha (`stop_session_coordinated`):** `POST /api/sessions/{id}/stop` và Desktop `handle_cancel_active_turn` (khi có `server_handle`) cùng hủy turn ACP, từ chối mọi pending hook permission của cả cha lẫn subagent con (`belongs_to_session`), đánh dấu `stop_guard` 8s và gọi `cancel_cascade_direct` best-effort cho các subagent Antigravity đang hoạt động, nhưng **không** gọi `cancel_cascade_direct` lên chính `parent_session_id` (dừng phiên cha chạy ngoài ACP thuộc Chặng 2).
- **Truyền CSRF token qua `--config -` stdin của `/usr/bin/curl` & `CoreError::Ls(String)`:** thay vì thêm `reqwest` + `rustls-tls` vào `crates/core` (vi phạm ranh giới gọn nhẹ và yêu cầu 0 dependency mới), `/usr/bin/curl` chỉ dùng cho 4 RPC tới `127.0.0.1`/`localhost`/`[::1]`, giúp tránh lộ CSRF token trên `ps` và dùng variant mới `CoreError::Ls(String)`.
- **Chặn auto-cancel & pass-through ở ranh giới ACP/Hook cho subagent + wiring ở `start_inner`:** `AcpManager::set_subagent_resolver(...)` được gắn ở cả `runtime.rs::start_inner` (phục vụ luôn integration tests) lẫn `main.rs`; quyền mang `subagent_id` được đối chiếu `parent_session_id` để tránh ACP auto-cancel, còn `handle_pre_tool_use_hook` chỉ pass-through `is_acp_direct` khi chính `raw_sid` nằm trong `live.streaming_turns`.
- **Phân trang chuẩn `role = "system"` & Polling có điều kiện:** tin nhắn nhiệm vụ đầu tiên `role = "system"` của subagent nằm trong luồng `messages` được phân trang đồng nhất (`DEFAULT_MESSAGES_LIMIT = 30`, `MAX_MESSAGES_LIMIT = 200`, Desktop `DEFAULT_VISIBLE_MESSAGES = 30`), và cả Desktop GPUI (`3s`) lẫn Mobile PWA (`3.5s`) chỉ poll khi có subagent đang active hoặc đang xem màn hình subagent.

### Phân chia triển khai dự kiến (6 Task)
1. **Task 1 (`crates/core`):** `SubagentInfo`, `Session.{subagents, waiting_subagents}`, `PendingPermissionInfo` attribution, SQL top-level + subagents trong `antigravity.rs`, lineage resolver, parent transcript hints (`invoke_subagent`/`swarm`), `parse_subagent_transcript_details`, overlay & loader `workspace.rs`.
2. **Task 2 (`crates/core`):** Module `antigravity_ls.rs` (loopback validation, process/log/lsof parsers, discovery cache, `/usr/bin/curl` RPC, `cancel_cascade_direct`) + cập nhật `acp/manager.rs` (`SubagentParentResolver`, permission attribution, parent `AutoApprove`, parent cancel cleanup).
3. **Task 3 (`crates/server`):** `hook_bridge.rs`, `live.rs` (`stopped_subagents`), 2 routes subagent mới, coordinated `stop_subagent`, tích hợp Hook `PreToolUse` / `Stop` / push URL / `is_session_active` / `WorkspaceMetadataChanged` & `Resync`, + integration tests trong `tests/http_ws_api.rs`.
4. **Task 4 (`crates/app`):** Pure state trong `state.rs` (`ChatViewMode::Subagent`, `apply_subagent_overlays_to_snapshot`, rollup status/permissions, guards, pagination) & unit tests.
5. **Task 5 (`crates/app`):** Wiring `acp.set_subagent_resolver` ở `main.rs` + GPUI UI ở `view.rs` (Inbox badge/dòng tóm tắt, `SubagentsCard`, badge + `Xem subagent` trên permission cards, `ChatViewMode::Subagent` viewer, nút Dừng, conditional 3s poll, `Esc` thoát).
6. **Task 6 (`web/` & `web/dist/`):** `types.ts`, `api.ts`, `App.tsx`, `SessionInbox.tsx`, `SessionDetail.tsx`, `QuestionWizardCard.tsx`, `SubagentDetail.tsx`, `styles.css`, `npm typecheck` + `npm build`.

### Kế hoạch kiểm chứng & Cổng kiểm tra (Verification Gates)
- Unit tests ở `crates/core`: truy vấn top-level không bị subagent đẩy ra ngoài `LIMIT`; `resolve_root_parent_id` 10 tầng & chống chu trình; `extract_parent_subagent_hints` cho `invoke_subagent` và `swarm`; `parse_subagent_transcript_details` giữ `<SYSTEM_MESSAGE>` đầu tiên & bỏ qua message sau; `apply_live_subagent_overlay` (`8s` stop guard + pending perm upsert + cap 10 idle); `validate_loopback_address` & `order_ls_candidates`; `cancel_cascade_with_rpc` (Invocation ok, fallback Steps, từ chối `agy-*`); `AcpManager` không auto-cancel quyền của subagent khi phiên cha đang chạy và thừa kế `AutoApprove` phiên cha.
- Integration tests ở `crates/server`: `GET /api/state` có `subagents` & `waitingSubagents`; `GET /api/sessions/{id}/subagents/{subId}/messages` (`200`, pagination, `404` IDOR); `POST /api/sessions/{id}/subagents/{subId}/stop` (huỷ pending hook permission, `409 session_active` được gỡ, `Resync`); `PreToolUse` hook với `conversation_id` là subagent gắn `parentSessionId` + kế thừa AutoApprove + Push URL về subagent.
- Pure state tests ở `crates/app`: rollup `WaitingPermission` / `Running`, `pending_permissions_for_active` ở mode `Chat` vs `Subagent`, `open_subagent` / `close_subagent`, `has_any_active_subagent_for_poll`, `is_session_active_for_mutation`.
- Cổng bắt buộc:
  - `npm --prefix web run typecheck` — **0 lỗi**
  - `npm --prefix web run build` — **PASS**
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check` — **0 lỗi**
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings` — **0 warning**
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace` — **100% PASS**
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk` — **PASS**
  - `git diff -- Cargo.toml Cargo.lock crates/*/Cargo.toml web/package.json` — **trống** (0 dependency mới).
