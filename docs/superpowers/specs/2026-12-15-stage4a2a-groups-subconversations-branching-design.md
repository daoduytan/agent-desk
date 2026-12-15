# Thiết kế Chặng 4A-2a — Session Groups, Sub-conversations 1 cấp & Branching

- **Ngày:** 2026-12-15
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu (chỉ đọc):**
  - `../agent-manager/internal/store/{groups.go,branch.go,sqlite.go}`
  - `../agent-manager/internal/hub/{groups.go,server.go}`
  - `../agent-manager/internal/node/handoff.go`
  - `../agent-manager/web/src/components/groups/GroupModal.tsx`
  - `../agent-manager/web/src/components/{DesktopSidebar.tsx,SessionCard.tsx}`
- **Phạm vi:** Nhịp **4A-2a** — Hoàn thiện quản lý **Session Groups** theo từng project, **Sub-conversations 1 cấp**, và **Branching** (rẽ nhánh hội thoại từ bất kỳ tin nhắn nào kèm handoff context) lưu bền qua lớp override/tombstone trong `~/.agent-desk/state.db` (giữ `~/.agent-manager/hub.db` **100% read-only**), đồng bộ 2 chiều giữa **Desktop GPUI** và **Mobile PWA**. *(Phần **Runtime Subagents** được tách sang nhịp **4A-2b** kế tiếp.)*

---

## 1. Mục tiêu & Lý do (Intent & Why)

Sau Chặng 4A-1, `agent-desk` đã có đầy đủ metadata phẳng 2 chiều (tiêu đề, ghim, lifecycle, nhãn, đổi dự án, ẩn/xóa phiên) và Spotlight `Cmd+K`. Tuy nhiên, khi một dự án có nhiều phiên dài song song, người dùng vẫn thiếu 3 công cụ tổ chức cấu trúc cốt lõi từ `agent-manager`:
1. **Session Groups theo dự án:** Gom các phiên liên quan trong cùng một project (ví dụ theo feature, sprint hoặc bug lớn) mà không làm loãng danh sách dự án hay danh sách nhãn toàn cục.
2. **Sub-conversations 1 cấp:** Tách các luồng tìm hiểu/thử nghiệm phụ bám dưới một phiên cha mà vẫn giữ cấu trúc Inbox gọn gàng (tối đa 1 tầng lồng, tránh cây đa tầng phức tạp).
3. **Branching (Rẽ nhánh từ bất kỳ tin nhắn nào):** Thử hướng giải quyết khác từ một bước hội thoại trước đó mà không làm hỏng mạch phiên gốc — phiên nhánh mới giữ nguyên bối cảnh lịch sử (`is_branch_context`) để đọc lại và nhận khối handoff context tự động qua `agy acp`, đồng thời gắn làm phiên con của phiên gốc.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **0 dependency ngoài mới:** Không sửa phiên bản hay thêm crate/package vào `Cargo.toml`, `crates/{core,server,app}/Cargo.toml`, hoặc `web/package.json`.
- **Bảo toàn tuyệt đối dữ liệu ngoài:** `~/.agent-manager/hub.db` luôn mở `SQLITE_OPEN_READ_ONLY`; dữ liệu hội thoại gốc trong `~/.gemini/antigravity/` không bị sửa hay xóa.
- **Session Groups 2 chiều trong `state.db`:**
  - CRUD nhóm theo `projectId` (`session_group_def`, `deleted_group`, `session_group`), hỗ trợ đổi tên/xóa cả nhóm có nguồn từ `hub.db` qua lớp override/tombstone.
  - Tên nhóm `1..=48` ký tự Unicode (không `\0`), không trùng không phân biệt hoa/thường trong cùng `projectId`.
  - Gán/bỏ nhóm cho 1 phiên (`PUT /api/sessions/{id}/group`), cập nhật danh sách phiên của nhóm (`PUT /api/groups/{id}/sessions`), và tạo phiên mới gắn sẵn nhóm (`POST /api/sessions` với `groupId`).
  - Xóa nhóm chỉ gỡ `group_id` của các phiên thành viên (không xóa phiên); đổi project của phiên tự ghi tombstone gỡ `group_id`.
- **Sub-conversations 1 cấp trong `state.db`:**
  - Gắn/tách phiên cha (`PUT /api/sessions/{id}/parent`, truyền `""` để tách về phiên độc lập, đè được cả `session_parent` từ `hub.db`), và tạo phiên con mới trực tiếp (`POST /api/sessions` với `parentSessionId`).
  - Bảo đảm bất biến **1 cấp**: không tự trỏ mình, không gắn vào phiên đang là con, không gắn phiên đang có con làm con của phiên khác; tạo phiên con từ một phiên đang là con tự chuẩn hóa lên phiên gốc.
  - Phiên con không tự giữ `group_id` riêng (đi theo nhóm của phiên cha); xóa phiên cha tự tách mọi phiên con về độc lập.
- **Branching đầy đủ qua `state.db` + `agy acp`:**
  - Rẽ nhánh từ bất kỳ tin nhắn nào (`stepIndex`, bao gồm cả tin nhắn `is_branch_context` kế thừa từ nhánh trước) của phiên có lịch sử tin nhắn và thư mục workspace hợp lệ.
  - Lưu bền `session_branch/{new_sid}` (`SessionBranchOrigin` + mảng `snapshotMessages` chuẩn hóa `step_index = i - n`, `is_branch_context = true`) và tự gắn `session_parent/{new_sid}` về phiên gốc của phiên nguồn ngay khi `agy acp` trả về `session_id` thực.
  - Đóng gói khối handoff `[AGENT_MANAGER_HANDOFF_START]...[AGENT_MANAGER_HANDOFF_END]` (tối đa `24_000` bytes, gồm header, tối đa `20` file đã chạm tới và các lượt `user`/`assistant`) truyền qua `dispatched_prompt` xuống `session/prompt`, trong khi `AcpEvent::SessionCreated` và bong bóng người dùng giữ nguyên prompt sạch.
  - Hiển thị ngay snapshot nhánh cha trong Chat ngay cả trước khi Antigravity kịp ghi `transcript.jsonl` đầu tiên, kèm banner `"Nhánh từ ..."` (có thể bấm nhảy về phiên nguồn).
- **Giao diện đồng bộ Desktop GPUI ↔ Mobile PWA:**
  - **Desktop GPUI:** Nhóm hiển thị lồng dưới Project đang chọn ở Sidebar Cột 1 (bấm lọc + nút `Quản lý` / `+`), badge tên nhóm trên thẻ phiên gốc, phiên con thụt lề ngay dưới phiên cha ở Inbox Cột 2 (thu gọn/mở rộng), mục `Nhóm` trong Spotlight `Cmd+K`, nút **Rẽ nhánh** trên từng tin nhắn, nút quản lý Nhóm / Tạo phiên con / Gắn-Tách phiên cha ở Header Cột 3, và banner nguồn nhánh ở đầu Chat.
  - **Mobile PWA (`web/`):** Lọc Inbox theo Nhóm (khi chọn project), hiển thị cây con 1 cấp thu gọn/mở rộng, hành động Nhóm / Phiên cha / Tạo phiên con trong Session Actions Bottom Sheet, nút **Rẽ nhánh** trên tin nhắn kèm Branch Sheet, mục **Quản lý Nhóm** trong Settings Sheet, và rebuild `web/dist/`.

### Non-Goals *(tách sang Chặng 4A-2b hoặc chặng sau)*
- **Runtime Subagents** (đọc subagent từ `conversation_summaries.db`, xem transcript subagent, gom pending permission subagent, nút Dừng Subagent qua Antigravity Language Server) → **Chặng 4A-2b**.
- **Rẽ nhánh sang Agent đích khác** (OpenCode / Codex / Cline / Grok Build / Devin làm agent thực thi nhánh mới) → **Chặng 2F**. *(Lưu ý: rẽ nhánh **từ** lịch sử tin nhắn của bất kỳ phiên nguồn nào — kể cả phiên `hub.db` cũ — sang phiên đích **Antigravity** vẫn được hỗ trợ.)*
- **Đính kèm file/ảnh trong prompt rẽ nhánh** → **Chặng 2E**.
- **Kéo thả (drag-and-drop)** để gán nhóm hoặc đổi cha-con, **Split Panes**, **Quote Reply**.

### Anti-Goals
- Tuyệt đối không mở ghi `~/.agent-manager/hub.db` hay sửa/xóa dữ liệu `~/.gemini/antigravity/`.
- Tuyệt đối không để lộ khối `[AGENT_MANAGER_HANDOFF_START]...[AGENT_MANAGER_HANDOFF_END]` ra tiêu đề phiên synthetic, `AcpEvent::SessionCreated`, bong bóng tin nhắn live, hay khung lịch sử chat.
- Tuyệt đối không giữ khóa `AcpManager::state` hay `ServerLiveState` trong lúc ghi `state.db` ở callback `on_created` hoặc phát `Resync`.
- Tuyệt đối không để lọt chu trình cha-con hoặc lồng >= 2 cấp kể cả khi trộn dữ liệu cũ từ `hub.db` với dữ liệu mới ở `state.db`.
- Không dùng `window.confirm()` / `window.prompt()` trên Mobile PWA; giữ nguyên toàn bộ cơ chế bảo vệ IME tiếng Việt (`is_composing_ime()` / `compositionstart`/`compositionend`).

---

## 3. Ràng buộc kỹ thuật (Constraints)

- **Biên phụ thuộc (`AGENTS.md`):**
  - `crates/core` chỉ dùng `std`, `rusqlite`, `serde`, `serde_json` (cấm `gpui`, `tokio`, `axum`, `rand`).
  - `crates/server` cấm `gpui`.
- **Tương thích ngược chữ ký công khai:**
  - Giữ nguyên `WorkspacePaths`, `load_workspace_snapshot(paths, now_ms)`, `load_session_messages(paths, session)` (ủy quyền sang `load_session_messages_with_store(paths, session, None)`).
  - Giữ nguyên `SessionGroup { id, project_id, name }` và các chữ ký `AcpManager::start_session` / `start_session_with_model` (ủy quyền sang `start_session_with_options`).
  - Bổ sung `#[serde(default, skip_serializing_if = "Option::is_none")] pub branch_origin: Option<SessionBranchOrigin>` vào `models::Session` (mọi struct literal hiện có đều dùng `..Session::default()`, giữ JSON tương thích chuẩn `agent-manager`).
  - Giữ nguyên `AcpEvent::SessionCreated` (không thêm trường bắt buộc làm vỡ các consumer/test cũ) và giữ `POST /api/sessions` trả `202 Accepted { "accepted": true }` (thêm các field tùy chọn `parentSessionId`, `groupId`, `branchFromSessionId`, `branchFromStepIndex`).
- **An toàn sản phẩm:** Không `unwrap()`/`expect()` trong code sản phẩm; dùng `saturating_*` cho chỉ số/bộ đếm; cắt chuỗi UTF-8 an toàn theo biên `char`.

---

## 4. Các phương án đã cân nhắc (Approaches)

| Phương án | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 *(Đã chọn)*** | Tách Chặng 4A-2 làm 2 nhịp: **4A-2a** (`Session Groups` + `Sub-conversations 1 cấp` + `Branching`) trước, **4A-2b** (`Runtime Subagents`) sau. | 3 tính năng gắn chặt về mô hình dữ liệu (`Branch` → `Sub-conversation` → kế thừa `Group`), 0 dependency mới, không bị nút Stop Subagent nửa vời, quy mô vừa tầm (~1 nhịp 4A-1). Phần Subagents có ở nhịp ngay sau. |
| **Cách 2** | Gộp đủ cả 4 mảng vào 1 nhịp `4A-2`, nút Stop Subagent chạy best-effort (ACP `session/cancel` + hủy pending hook). | Đủ cả 4 phần trong 1 lần merge, nhưng diff rất lớn (~1.7x 4A-1) và nút Stop Subagent không dừng được subagent do Antigravity Desktop chạy ngoài ACP. |
| **Cách 3** | Gộp đủ 4 mảng + viết luôn Antigravity Language Server client (`CancelCascadeDirect`) trong `4A-2`. | Kéo phần khám phá daemon/CSRF/TLS của Chặng 2 vào giữa Chặng 4, phạm vi quá lớn và rủi ro cao. |

**Lý do chọn Cách 1:** Giải quyết trọn vẹn mô hình tổ chức phiên 1 cấp + rẽ nhánh trên cả Desktop GPUI và Mobile PWA với độ phức tạp gọn gàng và độ tin cậy cao.

---

## 5. Thiết kế chi tiết theo tầng

### 5.1. `crates/core` — Models, `metadata.rs`, `branch.rs`, `hub_reader.rs`, `workspace.rs`, `acp/manager.rs`

#### 5.1.1. Mở rộng `models.rs` & `hub_reader.rs`
- Trong `crates/core/src/models.rs`:
  - Thêm struct công khai:
    ```rust
    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", default)]
    pub struct SessionBranchOrigin {
        #[serde(deserialize_with = "deserialize_null_default")]
        pub source_session_id: String,
        #[serde(deserialize_with = "deserialize_null_default")]
        pub source_session_title: String,
        #[serde(deserialize_with = "deserialize_null_default")]
        pub source_step_index: i64,
        #[serde(deserialize_with = "deserialize_null_default")]
        pub snapshot_count: usize,
        #[serde(
            rename = "createdAt",
            alias = "createdAtMs",
            alias = "created_at_ms",
            deserialize_with = "deserialize_timestamp_ms"
        )]
        pub created_at_ms: i64,
    }
    ```
  - Thêm vào `models::Session`:
    ```rust
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_origin: Option<SessionBranchOrigin>,
    ```
- Trong `crates/core/src/hub_reader.rs`:
  - Thêm `pub session_branch_origins: HashMap<String, SessionBranchOrigin>` vào `HubData`.
  - Khi đọc `hub.db`, đọc nhẹ chỉ phần `origin` của bucket `session_branch` (bằng SQL `SELECT id, json_extract(payload, '$.origin') FROM kv_records WHERE bucket = 'session_branch'` hoặc struct chỉ parse trường `origin`, không deserialize mảng `snapshotMessages` lúc tải snapshot) để mọi phiên rẽ nhánh cũ từ `hub.db` cũng hiện banner nguồn nhánh.
  - Giữ `load_hub_branch_snapshots(db_path, session_id)` tải đủ `snapshotMessages` theo nhu cầu (lazy).

#### 5.1.2. Schema `state.db` (`kv_records`) & CRUD cho Groups / Parent / Branch trong `crates/core/src/metadata.rs`
Bổ sung 5 bucket ghi vào `state.db` (cùng cấu trúc nguyên tử qua `SettingsStore::with_transaction`):

1. **`session_group_def`** (`id = group_id`) & **`deleted_group`** (`id = group_id`):
   - Hằng số: `pub const MAX_GROUP_NAME_CHARS: usize = 48;`
   - Payload `session_group_def`: `{"id": String, "projectId": String, "name": String, "createdAt": i64, "updatedAt": i64}`.
   - Payload `deleted_group`: `{"deletedAt": i64}` (tombstone ẩn nhóm gốc từ `hub.db`).
   - Sinh ID `grp_<12hex>` thuần `std` (cùng bộ sinh SplitMix64 + `AtomicU64` của nhãn, vòng lặp tránh trùng key).
   - Validate tên: trim, `1..=48` chars, không chứa `\0` → lỗi `InvalidInput("invalid_group")`.
   - Kiểm tra `projectId` phải khớp một project trong `snapshot.projects` → `NotFound("project_not_found")`; kiểm tra trùng tên không phân biệt hoa/thường trong cùng `projectId` trên tập nhóm hiệu lực → `Conflict("duplicate_group")`.
   - Hàm CRUD:
     - `list_effective_groups(store, paths, snapshot) -> Result<Vec<SessionGroup>, CoreError>` *(hoặc đọc từ `snapshot.groups`)*
     - `create_group(store, snapshot, project_id, name, session_ids: &[String], now_ms) -> Result<SessionGroup, MetadataError>`: trong 1 TX, tạo `session_group_def/{gid}` và (nếu `session_ids` không rỗng) phân giải từng phiên lên phiên gốc hợp lệ (`resolve_root_session_id`), xác nhận thuộc đúng `project_id` (`InvalidInput("session_project_mismatch")`), ghi `session_group/{root_id} = {"groupId": Some(gid)}` và dọn khóa `session_group/{child_id}` nếu truyền vào ID con.
     - `rename_group(store, snapshot, group_id, name, now_ms) -> Result<SessionGroup, MetadataError>`: cho phép đổi tên cả nhóm nguồn `hub.db` (ghi đè vào `state.db session_group_def/{group_id}` giữ nguyên `projectId`).
     - `delete_group(store, snapshot, group_id, now_ms) -> Result<(), MetadataError>`: trong 1 TX, xác nhận nhóm tồn tại (`NotFound("group_not_found")`), xóa `session_group_def/{gid}`, ghi `deleted_group/{gid}`, và với mọi phiên hiện đang mang `group_id == gid` (cả từ `state.db` lẫn `hub.db` trong `snapshot.sessions`), ghi `session_group/{sid} = {"groupId": null}` để che sạch liên kết.
     - `set_group_sessions(store, snapshot, group_id, session_ids: &[String], now_ms) -> Result<SessionGroup, MetadataError>`: thay thế tập phiên thuộc nhóm trong 1 TX (phân giải về phiên gốc, kiểm tra cùng project, ghi `{"groupId": null}` cho các phiên bị gỡ ra và `{"groupId": Some(gid)}` cho các phiên mới).
2. **`session_group`** (`id = session_id`):
   - Payload: `{"groupId": Option<String>}` (`Some(gid)` = gán; `None` = gỡ nhóm, che luôn dữ liệu từ `hub.db`).
   - `set_session_group(store, snapshot, session_id, group_id: Option<&str>, now_ms) -> Result<String, MetadataError>`: phân giải `session_id` lên phiên gốc `root_id` (trả về `root_id` thực tế bị cập nhật). Nếu `group_id` là `Some(gid)` khác rỗng: kiểm tra nhóm tồn tại (`NotFound("group_not_found")`) và `root_sess` thuộc đúng project của nhóm (`InvalidInput("session_project_mismatch")`). Ghi `session_group/{root_id}` (và xóa `session_group/{child_id}` nếu đầu vào là con).
   - Cập nhật `set_session_project` hiện có (từ 4A-1): trong cùng TX chuyển dự án, ghi thêm `session_group/{session_id} = {"groupId": null}` để chắc chắn xóa luôn liên kết nhóm thuộc dự án cũ (kể cả khi xuất phát từ `hub.db`).
3. **`session_parent`** (`id = child_session_id`):
   - Payload: `{"parentSessionId": Option<String>}` (`Some(pid)` = gắn cha; `None` = tách về phiên độc lập, che luôn `hub.db`).
   - `set_session_parent(store, snapshot, child_id, parent_id: Option<&str>, now_ms) -> Result<(), MetadataError>`:
     - Kiểm tra `child_id` tồn tại trong tập phiên hiển thị (`NotFound("session_not_found")`).
     - Nếu `parent_id` rỗng / `None`: ghi `session_parent/{child_id} = {"parentSessionId": null}`.
     - Nếu `parent_id` là `Some(pid)`:
       - Chặn `child_id == pid` (`InvalidInput("invalid_session_parent")`).
       - Kiểm tra `pid` tồn tại trong tập phiên hiển thị (`NotFound("session_not_found")`).
       - Bất biến 1 cấp: chặn nếu `pid` đang là con của một phiên hiển thị khác (`InvalidInput("invalid_session_parent")`), và chặn nếu `child_id` đang có bất kỳ phiên con hiển thị nào (`InvalidInput("invalid_session_parent")`).
       - Trong 1 TX: ghi `session_parent/{child_id} = {"parentSessionId": Some(pid)}` và ghi `session_group/{child_id} = {"groupId": null}` (phiên con không tự giữ `group_id`).
   - `resolve_root_session_id(snapshot, session_id) -> Option<String>`: theo chuỗi `parent_session_id` (có `visited` chống vòng lặp) để trả về ID phiên gốc hiển thị.
   - `link_new_session_parent_raw(store, child_id, parent_id, now_ms)` & `link_new_session_group_raw(store, session_id, group_id, now_ms)`: helper dùng bên trong `on_created` của `AcpManager` ngay sau khi `session/new` tạo ra `child_id` mới (khi phiên chưa có trong snapshot đĩa, parent/group đã được validate trước khi dispatch).
4. **`session_branch`** (`id = session_id`):
   - Payload (khớp schema `hub.db`): `{"origin": SessionBranchOrigin, "snapshotMessages": Vec<ChatMessage>}`.
   - `save_session_branch_and_parent(store, new_session_id, parent_session_id, origin, snapshot_messages, now_ms) -> Result<(), CoreError>`: chuẩn hóa `snapshot_messages` (`id = "{new_sid}:branch:{i}"`, `session_id = new_sid`, `step_index = (i as i64) - (n as i64)`, `is_branch_context = true`), cập nhật `origin.snapshot_count = n`, và ghi cả `session_branch/{new_sid}`, `session_parent/{new_sid} = {"parentSessionId": Some(parent_session_id)}`, `session_group/{new_sid} = {"groupId": null}` trong **1 transaction nguyên tử**.
   - `load_state_branch_snapshots(store, session_id) -> Result<Option<Vec<ChatMessage>>, CoreError>`: đọc lười mảng `snapshotMessages` từ `state.db` cho 1 phiên khi tải lịch sử chat.
5. **Cập nhật `delete_session`:**
   - Trong cùng TX của `delete_session`, xóa thêm các khóa `session_group/{id}`, `session_parent/{id}`, `session_branch/{id}` trong `state.db`.
   - Mọi phiên con từng trỏ tới `id` sẽ tự động được tách về độc lập nhờ bước chuẩn hóa hậu hợp nhất (không cần sửa `hub.db`).

#### 5.1.3. Module rẽ nhánh & handoff prompt `crates/core/src/branch.rs`
- Tách module thuần `crates/core/src/branch.rs` (0 dependency mới):
  - Hằng số: `MAX_BRANCH_HANDOFF_BYTES: usize = 24_000`, `MAX_HANDOFF_FILES: usize = 20`.
  - `pub fn filter_messages_up_to_step(messages: &[ChatMessage], up_to_step: i64) -> Vec<ChatMessage>`: giữ các tin nhắn có `step_index <= up_to_step`, sắp xếp ổn định theo `step_index` tăng dần.
  - `pub fn normalize_branch_snapshot(new_session_id: &str, messages: &[ChatMessage]) -> Vec<ChatMessage>`: gán `id = "{new_session_id}:branch:{i}"`, `session_id = new_session_id`, `step_index = i - n`, `is_branch_context = true`.
  - `pub fn build_branch_handoff_prompt(target_agent: AgentType, snapshot_messages: &[ChatMessage], user_prompt: &str) -> (String, bool)`:
    - Lọc lượt `user` / `assistant` có nội dung sau khi gỡ mọi khối `[AGENT_MANAGER_HANDOFF_START]...[AGENT_MANAGER_HANDOFF_END]` lồng nhau (`strip_nested_handoff_blocks`).
    - Trích tối đa `20` đường dẫn file đã chạm tới từ `tool_name`/`tool_args` (tái sử dụng logic trích đường dẫn file sẵn có từ `gitdiff`/tool args nếu phù hợp hoặc helper nhẹ).
    - Nếu không có lượt hay file hợp lệ, trả `(user_prompt.to_string(), false)`.
    - Đóng gói trong `[AGENT_MANAGER_HANDOFF_START]\nBranched conversation context for antigravity from prior turns:\n...\n[AGENT_MANAGER_HANDOFF_END]\n\n{user_prompt}` với ngân sách byte `<= MAX_BRANCH_HANDOFF_BYTES` (ưu tiên giữ các lượt gần điểm rẽ nhánh nhất nếu vượt ngân sách, cắt chuỗi an toàn theo biên `char`).
- Tương thích ngược hoàn toàn với `crates/core/src/antigravity.rs::strip_handoff_context` hiện có.

#### 5.1.4. Hợp nhất Group / Parent / Branch trong `crates/core/src/workspace.rs`
- Mở rộng `StateOverrides` thêm:
  - `groups: HashMap<String, SessionGroup>`
  - `deleted_groups: HashSet<String>`
  - `session_groups: HashMap<String, Option<String>>`
  - `session_parents: HashMap<String, Option<String>>`
  - `session_branch_origins: HashMap<String, SessionBranchOrigin>` *(chỉ đọc trường `origin`, không tải `snapshotMessages` lúc reload workspace!)*
- Trong `load_workspace_snapshot_with_store`:
  1. Hợp nhất `groups`: `hub_data.groups` → đè bằng `local_overrides.groups` → trừ `local_overrides.deleted_groups` → *(Quyết định kỹ thuật sau Builder Check)* hỗ trợ đầy đủ cả dự án quản lý từ `hub.db` lẫn dự án cục bộ `inferred:<name_key>` (để người dùng thuần `agent-desk` không có `hub.db` vẫn tạo được nhóm); nếu một nhóm trong `state.db` mang `project_id = "inferred:<name_key>"` mà `projects` hiện có một dự án quản lý khớp cùng `<name_key>` (và không còn `inferred:<name_key>`), ánh xạ read-time `group.project_id` sang dự án quản lý đó; chỉ hiển thị các nhóm có `project_id` tồn tại trong `projects` (không xóa dữ liệu trong `state.db` nếu dự án tạm thời hết phiên) → sắp xếp theo `(project_id, name, id)`.
  2. Áp `hub_data` + `local_overrides` lên từng phiên (`session_groups`, `session_parents`, `session_branch_origins`).
  3. **Bước chuẩn hóa quan hệ hậu hợp nhất (`normalize_session_hierarchy_and_groups`):** chạy trên toàn bộ danh sách `sessions` hiển thị (cũng gọi được cho danh sách đã trộn `synthetic_sessions` ở `server` và `app`):
     - Xóa `parent_session_id` nếu rỗng, tự trỏ chính mình, hoặc phiên cha không tồn tại trong tập hiển thị.
     - Bảo đảm 1 cấp: nếu cha của `A` là `B` mà `B` cũng có cha `C` hợp lệ → chuẩn hóa `A.parent_session_id = C` (hoặc cắt nếu vòng lặp).
     - Nếu `sess.parent_session_id` không rỗng → xóa `sess.group_id` (phiên con không tự giữ `group_id`).
     - Nếu `sess.group_id` không rỗng → xác nhận `group_id` tồn tại trong `groups` và phiên thuộc đúng `group.project_id` (so khớp đường dẫn workspace đã chuẩn hóa hoặc tên project không phân biệt hoa/thường); nếu không khớp → xóa `sess.group_id`.
- Bổ sung `pub fn load_session_messages_with_store(paths: &WorkspacePaths, session: &Session, store: Option<&SettingsStore>) -> Result<Vec<ChatMessage>, CoreError>`:
  - Đọc snapshot nhánh ưu tiên từ `state.db` (`load_state_branch_snapshots`), nếu không có mới đọc `load_hub_branch_snapshots(&paths.hub_db, sid)`.
  - Với phiên Antigravity: đọc `transcript.jsonl` nếu tồn tại; ghép `[branch_snapshots..., tx_msgs...]`. **Lưu ý quan trọng:** nếu `tx_msgs` rỗng nhưng `branch_snapshots` không rỗng (ví dụ ngay sau khi vừa tạo nhánh, trước khi Antigravity kịp xả `transcript.jsonl`), vẫn trả ngay `branch_snapshots` thay vì rơi về danh sách rỗng!
  - Giữ `load_session_messages(paths, session)` ủy quyền sang `load_session_messages_with_store(paths, session, None)`.

#### 5.1.5. Mở rộng tạo phiên trong `crates/core/src/acp/manager.rs`
- Thêm struct công khai:
  ```rust
  #[derive(Default)]
  pub struct StartSessionOptions {
      pub model: Option<String>,
      pub dispatched_prompt: Option<String>,
      pub on_created: Option<Box<dyn FnOnce(&str) + Send>>,
  }
  ```
- Thêm `pub fn start_session_with_options(&self, workspace_path: String, prompt: String, options: StartSessionOptions) -> Result<(), CoreError>` (giữ `start_session` & `start_session_with_model` ủy quyền sang nó).
- Thứ tự trong `run_start_session_worker`:
  1. Gọi `create_session_and_register(...)` (nhận `session_id` từ `session/new`, đã **nhả khóa `inner.state`**).
  2. Nếu có `options.on_created`, gọi `on_created(&session_id)` **ngoài khóa `inner.state`** và **trước** `inner.emit_event(AcpEvent::SessionCreated { ..., prompt: display_prompt })` — nhờ đó `session_branch`, `session_parent`, `session_group` đã nằm sẵn trong `state.db` trước khi bất kỳ listener nào xử lý `SessionCreated`.
  3. Gửi `options.dispatched_prompt.unwrap_or(prompt)` xuống `execute_prompt_turn(...)`.

---

### 5.2. `crates/server` — REST API Groups/Parent/Branch & Đồng bộ `Resync`

- **`routes.rs`:**
  - Mở rộng `StateResponse`: thêm `pub groups: Vec<SessionGroup>`.
  - Thay `load_session_messages` trong `get_session_messages` bằng `load_session_messages_with_store(&paths, &session, state.settings_store.as_deref())`.
  - Mở rộng `CreateSessionRequest` (giữ tương thích ngược 100%, các trường mới đều `#[serde(default)]`):
    - `parent_session_id: Option<String>`
    - `group_id: Option<String>`
    - `branch_from_session_id: Option<String>`
    - `branch_from_step_index: Option<i64>`
  - Luồng `POST /api/sessions`:
    - Khi `branch_from_session_id` có giá trị:
      - Yêu cầu `branch_from_step_index.is_some()` (`400 invalid_branch`), yêu cầu có `settings_store` (`503`). *(Quyết định kỹ thuật sau Builder Check)* Cho phép rẽ nhánh **từ bất kỳ phiên nguồn nào** có lịch sử tin nhắn và thư mục workspace hợp lệ trên đĩa (kể cả phiên đọc từ `hub.db` hay phiên multi-agent), nhưng agent đích thực thi nhánh mới luôn là `AgentType::Antigravity` (nếu client truyền thêm `agentType` khác rỗng và khác `"antigravity"` thì trả `400 unsupported_agent` cho tới Chặng 2F).
      - Tìm `source_sess` (trên snapshot + `synthetic_sessions`) → `404 session_not_found`.
      - Xác thực workspace đích (mặc định dùng `source_sess.workspace_path`, nếu client gửi `workspacePath` thì phải khớp `source_sess.workspace_path` sau chuẩn hóa → `400 invalid_project`), và kiểm tra nằm trong `allowed_roots` + `is_dir()`.
      - Tải tin nhắn nguồn bằng `load_session_messages_with_store` + `filter_messages_up_to_step` → nếu rỗng trả `400 empty_branch_snapshot`.
      - Xác định `effective_parent_id = resolve_root_session_id(...)` của `source_sess`.
      - Tạo `dispatched_prompt` qua `build_branch_handoff_prompt(AgentType::Antigravity, &snapshot_msgs, &body.prompt)`.
      - Truyền `StartSessionOptions { model, dispatched_prompt: Some(dispatched_prompt), on_created: Some(...) }` xuống `state.acp.start_session_with_options(...)`. Trong `on_created(new_sid)`: gọi `save_session_branch_and_parent(...)` vào `state.db` rồi phát `emit_metadata_resync(&state)`.
      - Trả `202 Accepted { "accepted": true }` (khớp luồng không chặn hiện tại).
    - Khi không rẽ nhánh nhưng có `parent_session_id` hoặc `group_id`:
      - Validate trước (yêu cầu `settings_store` `503`; `parent_session_id` phân giải lên phiên gốc hiển thị → `404 session_not_found`; nếu không có `parent_session_id` mà có `group_id` → kiểm tra nhóm tồn tại `404 group_not_found` và `workspace_path` khớp project của nhóm `400 session_project_mismatch`).
      - Truyền `on_created(new_sid)` để ghi `session_parent` (hoặc `session_group`) vào `state.db` + gọi `emit_metadata_resync(&state)`.
  - Thêm **7 PIN-protected REST routes** (dưới `require_auth`, có phát `WsServerMessage::Resync` + `ServerUiEvent::WorkspaceMetadataChanged` sau mọi mutation thành công):
    - `GET /api/groups` → `200 { "groups": Vec<SessionGroup> }`
    - `POST /api/groups` (body `{ projectId, name, sessionIds? }`) → `201 SessionGroup`
    - `PUT /api/groups/{id}` (body `{ name }`) → `200 SessionGroup`
    - `DELETE /api/groups/{id}` → `200 { "ok": true }`
    - `PUT /api/groups/{id}/sessions` (body `{ sessionIds }`) → `200 { "group": SessionGroup }`
    - `PUT /api/sessions/{id}/group` (body `{ groupId }` — `""` để bỏ nhóm) → `200 Session` *(trả về phiên gốc đã cập nhật)*
    - `PUT /api/sessions/{id}/parent` (body `{ parentSessionId }` — `""` để tách về độc lập) → `200 Session`
  - Bổ sung map lỗi trong `map_metadata_error` cho các mã mới:
    - `400`: `"invalid_group"`, `"session_project_mismatch"`, `"invalid_session_parent"`, `"invalid_branch"`, `"empty_branch_snapshot"`, `"unsupported_agent"`
    - `404`: `"group_not_found"`, `"project_not_found"`, `"session_not_found"`
    - `409`: `"duplicate_group"`
  - Trong `get_state` / `merge_live_sessions_with_overrides`: sau khi áp `StateOverrides` lên `synthetic_sessions`, chạy thêm `normalize_session_hierarchy_and_groups` để phiên synthetic mới tạo từ nhánh/sub-conversation/nhóm phản ánh ngay `parentSessionId`, `groupId`, và `branchOrigin`.

---

### 5.3. `crates/app` — Pure State (`state.rs`) & Giao diện GPUI (`view.rs`)

#### 5.3.1. Pure State trong `crates/app/src/state.rs`
- Mở rộng bộ lọc & trạng thái cây:
  - `selected_group_id: Option<String>` (tự xóa khi đổi project không chứa nhóm đó hoặc khi nhóm bị xóa trong `replace_snapshot*`).
  - `collapsed_parent_ids: HashSet<String>` (mặc định rỗng = các phiên con hiển thị mở để người dùng thấy ngay sau khi tạo nhánh / phiên con; bấm nút thu gọn trên thẻ cha sẽ toggle).
  - Bổ sung `NewSessionDraft` các trường tùy chọn:
    - `parent_session_id: Option<String>` (khi bấm **Tạo phiên con** — khóa workspace theo phiên cha, hiện pill ngữ cảnh `"Phiên con của ..."`).
    - `group_id: Option<String>` (khi tạo phiên mới trong khi đang lọc 1 Group — hiện pill `"Thuộc nhóm ..."`).
    - `branch_source: Option<BranchDraftSource>` (`{ session_id, session_title, step_index, preview_snippet, snapshot_count }` — khi bấm **Rẽ nhánh** trên một tin nhắn; khóa workspace theo phiên nguồn, hiện banner `"Rẽ nhánh từ bước #N — ..."` ngay trên khung soạn prompt và cho phép chọn Model + gõ prompt mới hoặc hủy!).
- Mở rộng `ActiveModal` & `ActiveHeaderPopover`:
  - `ActiveModal` thêm: `GroupManager { project_id: String }`, `AttachParent { session_id: String }`.
  - `ActiveHeaderPopover` thêm: `Group` (gán/bỏ nhóm cho phiên gốc, kèm lối tắt `Quản lý nhóm...`).
  - Thêm `GroupFormState` (tạo/đổi tên nhóm + xác nhận xóa 2 bước + lỗi) tương tự `LabelFormState`.
- Cập nhật `filtered_sessions`, `partitioned_sessions` & `InboxRow` (`build_inbox_rows`):
  - Giữ nguyên `selected_project: Option<String>` theo tên dự án (không phá tương thích ngược với 71 unit test hiện có); bổ sung helper `groups_for_project_name(&self, project_name: &str) -> Vec<&SessionGroup>` và `resolve_project_id_for_name(&self, project_name: &str) -> Option<String>` đối chiếu qua `snapshot.projects` (ưu tiên dự án của phiên đang chọn nếu trùng tên).
  - Lọc theo `selected_group_id`: giữ phiên gốc có `group_id == gid` **và** mọi phiên con hiển thị có `parent_session_id` trỏ tới phiên gốc đó.
  - **Phân vùng theo Thread 1 cấp *(Quyết định kỹ thuật sau Builder Check — khớp `makeThread` của `agent-manager`)*:**
    - Gom các phiên đã lọc thành **Thread** trước khi chia 3 mục (`Đã ghim` / `Đang hoạt động` / `Gần đây`): mỗi phiên gốc đi cùng toàn bộ phiên con khớp bộ lọc (sắp xếp con theo `updated_at_ms` giảm dần); nếu bộ lọc (Lifecycle / Nhãn / Chỉ đang chạy) chỉ khớp phiên con mà phiên cha không khớp → phiên con đó đứng thành thread độc lập để không bao giờ bị ẩn kết quả lọc.
    - Một thread vào **`Đã ghim`** nếu phiên cha **hoặc** bất kỳ phiên con nào được ghim; ngược lại vào **`Đang hoạt động`** nếu phiên cha **hoặc** bất kỳ phiên con nào đang `Running`/`WaitingPermission`; còn lại vào **`Gần đây`**. Nhờ vậy, ngay khi vừa tạo phiên con hoặc rẽ nhánh từ một phiên cha đang rảnh, cả cha lẫn con mới đang chạy vẫn đi cùng nhau trong mục `Đang hoạt động` thay vì tách rời nhau!
    - Thẻ cha hiển thị badge số phiên con + nút thu gọn/mở rộng (`child_count`, `children_collapsed`); tự mở rộng cha nếu `selected_session_id` là con của cha đó.
- Mở rộng `SpotlightItemKind` (`build_spotlight_rows`):
  - Thêm `Group { group_id: String, project_name: String }` để `Cmd+K` tìm & nhảy thẳng vào Nhóm (tự chọn đúng project + group và xóa bộ lọc cạnh tranh).
  - Cộng thêm tên nhóm (của phiên hoặc của phiên cha nếu là sub-conversation) vào `secondaries` khi chấm điểm Session.

#### 5.3.2. Giao diện GPUI trong `crates/app/src/view.rs`
- Tạo thêm 1 `Entity<ComposerView>` chế độ `single_line` (`group_name_input`) trong `AgentDeskView::new` (giữ đủ bảo vệ IME tiếng Việt).
- **Sidebar Cột 1 (`render_sidebar_projects`):**
  - Ngay bên dưới dự án đang được chọn (`selected_project`), hiển thị danh sách **Nhóm** của dự án đó kèm số phiên gốc + nút **`+ Nhóm` / `Quản lý`** (mở `GroupManager` modal: tạo nhóm, đổi tên, gán/bỏ thành viên nhóm nhanh hoặc xóa 2 bước).
  - Nếu đang ở chế độ `Tất cả dự án` và có nhóm, hiển thị gợi ý ngắn hoặc mở quản lý nhóm theo dự án của phiên đang chọn.
- **Inbox Cột 2 (`render_inbox`, `render_session_card`):**
  - Thẻ phiên gốc hiển thị pill **tên Nhóm** (nếu có) và nút thu gọn/mở rộng **`▾ N` / `▸ N`** (kèm `stop_propagation`) khi có phiên con.
  - Thẻ phiên con hiển thị thụt lề trái (`pl(px(18.0))`) với đường kẻ dọc mảnh kết nối cha-con và icon nhánh (nếu có `branch_origin`) hoặc icon phiên con.
- **Chat Header & Stream Cột 3 (`render_chat_header`, `render_chat_message`, `render_composer`):**
  - Thanh thao tác header:
    - Pill **Nhóm** (trên phiên gốc, bấm mở popover `Group` chọn nhóm thuộc dự án hiện tại / `Không thuộc nhóm` / `Quản lý nhóm...`).
    - Nút **`Phiên con`** (mở chế độ soạn phiên con mới gắn với phiên gốc của phiên hiện tại).
    - Nút **`Gắn cha` / `Tách cha`** (trên phiên độc lập không có con → mở modal `AttachParent` chọn phiên cha; trên phiên đang là con → nút bấm nhảy lên phiên cha + nút `Tách khỏi cha`).
  - Banner đầu khung Chat khi `session.branch_origin` có dữ liệu: hiển thị `"Nhánh từ <source_session_title> (bước #<source_step_index>, <snapshot_count> tin nhắn)"` kèm nút bấm nhảy về phiên nguồn (nếu phiên nguồn còn tồn tại).
  - Trên mỗi bong bóng tin nhắn (`render_chat_message`): thêm nút gọn **`Rẽ nhánh`** ở thanh meta phía trên (cho phép rẽ nhánh từ cả tin nhắn thường lẫn tin nhắn `is_branch_context` khi phiên có workspace hợp lệ) → mở draft rẽ nhánh ngay ở Composer Cột 3 với banner ngữ cảnh + nút `Hủy rẽ nhánh`, bấm Gửi sẽ gọi `build_branch_handoff_prompt` + `acp.start_session_with_options(...)` với `on_created` ghi `state.db` + `broadcast_resync()`!
  - Thay `load_session_messages` trong `view.rs` bằng `load_session_messages_with_store(..., Some(&store))`, và khi nhận `AcpEvent::SessionCreated` lập tức áp `StateOverrides` lên `synthetic_sessions` + tải snapshot nhánh nếu phiên mới có `branch_origin`.

---

### 5.4. `web/` — Mobile PWA & Rebuild `web/dist/`

- **`web/src/types.ts` & `web/src/api.ts`:**
  - Thêm `SessionGroup`, `SessionBranchOrigin`, `MAX_GROUP_NAME_CHARS = 48`, thêm `groups: SessionGroup[]` vào `StateResponse`, thêm `branchOrigin?: SessionBranchOrigin` vào `Session`.
  - Cập nhật `ERROR_CODE_MESSAGES` với các mã lỗi mới (`invalid_group`, `duplicate_group`, `group_not_found`, `project_not_found`, `session_project_mismatch`, `invalid_session_parent`, `invalid_branch`, `empty_branch_snapshot`, `unsupported_agent`).
  - Mở rộng `createSession(...)` nhận thêm `parentSessionId?`, `groupId?`, `branchFromSessionId?`, `branchFromStepIndex?`.
  - Thêm 7 hàm API: `fetchGroups`, `createGroup`, `renameGroup`, `deleteGroup`, `setGroupSessions`, `setSessionGroup`, `setSessionParent`.
- **`web/src/App.tsx`:**
  - Lưu state `groups` từ `getState()` / `resync`, thêm helper `handleGroupUpserted` / `handleGroupDeleted` (cập nhật ngay + tiến `loadGenRef` như đã làm cho `labels`), truyền xuống `SessionInbox`, `SessionDetail`, `SettingsSheet`, `NewSessionSheet`.
- **`web/src/components/SessionInbox.tsx`:**
  - Khi người dùng chọn một Project, hiển thị hàng chip lọc **Nhóm** của project đó (chỉ hiển thị khi project có nhóm).
  - Nhóm các phiên con lồng ngay dưới phiên cha (thu gọn/mở rộng, badge số con, thụt lề trái rõ ràng) và hiển thị badge tên nhóm / icon nhánh trên thẻ phiên.
  - Tìm kiếm tiếng Việt (`matchesSearchQuery`) khớp luôn cả tên nhóm của phiên.
- **`web/src/components/SessionDetail.tsx`:**
  - Hiển thị banner nguồn nhánh (`Nhánh từ ...`, bấm mở phiên nguồn) ngay đầu luồng tin nhắn khi `session.branchOrigin` tồn tại, và hiện badge `"Nhánh cha"` trên tin nhắn có `isBranchContext: true`.
  - Nút **`Rẽ nhánh`** gọn trên mỗi tin nhắn → mở **Branch Bottom Sheet** (hiển thị trích đoạn mốc rẽ nhánh, chọn Model, nhập prompt có chặn IME, gửi `createSession({ branchFromSessionId, branchFromStepIndex, prompt, model })`).
  - Trong **Session Actions Bottom Sheet** (nút `⋯`): bổ sung các mục:
    - **Nhóm phiên** (chọn nhóm cùng dự án / bỏ nhóm).
    - **Phiên con & Phiên cha** (nút `Tạo phiên con mới` mở `NewSessionSheet` gắn sẵn `parentSessionId`, nút `Gắn vào phiên cha` chọn từ danh sách phiên gốc hợp lệ, hoặc `Tách khỏi phiên cha` / `Mở phiên cha` nếu đang là phiên con).
- **`web/src/components/NewSessionSheet.tsx` & `web/src/components/SettingsSheet.tsx`:**
  - `NewSessionSheet`: hỗ trợ preset `parentSession` (khóa workspace theo phiên cha, hiện nhãn `"Phiên con của ..."`) hoặc chọn tùy chọn `groupId` trong project đang chọn.
  - `SettingsSheet`: thêm mục **Quản lý Nhóm** (chọn Project → liệt kê nhóm kèm số phiên, tạo/đổi tên nhóm có chặn IME, xác nhận xóa 2 bước không dùng `window.confirm`).
- **`web/dist/`:** Chạy `npm --prefix web run typecheck && npm --prefix web run build` để nhúng vào binary `agent-desk`.

---

## 6. Phần để ngỏ cho người triển khai & Tiêu chí nghiệm thu

### Left to the Builder
- Kiểu dáng chi tiết (khoảng đệm, icon/glyph nhánh, đường nối thụt lề, màu pill nhóm) miễn giữ nhất quán bảng màu tối `#09090b` / `#18181b` / `#27272a` và touch target `>= 44px` trên Mobile PWA.
- Tổ chức tách file helper trong `crates/core/src/metadata.rs` (hoặc submodule nếu file lớn quá mức cần thiết) và cấu trúc test unit/integration miễn giữ nguyên ranh giới crate trong `AGENTS.md`.
- Bộ test TDD phủ đủ các kịch bản trọng yếu:
  - `crates/core`: CRUD Group + tombstone đè `hub.db` + đổi project gỡ group; bất biến Sub-conversation 1 cấp + chống vòng lặp + tách con khi xóa cha; `filter_messages_up_to_step` + `normalize_branch_snapshot` + `build_branch_handoff_prompt` (cắt 24KB an toàn UTF-8 + bỏ nested marker) + `load_session_messages_with_store` trả snapshot ngay khi chưa có `transcript.jsonl`; `AcpManager::start_session_with_options` gọi `on_created` ngoài lock trước `SessionCreated` và gửi `dispatched_prompt` tách biệt với display `prompt`.
  - `crates/server/tests/http_ws_api.rs`: 7 route Groups/Parent mới (auth + 503 không có store + `409 duplicate_group` + `400 session_project_mismatch` + `400 invalid_session_parent` + `Resync` + `WorkspaceMetadataChanged`), `POST /api/sessions` tạo sub-conversation / grouped session / branched session (kể cả lỗi `400 empty_branch_snapshot`), và `GET /api/sessions/{id}/messages` trả về `isBranchContext` snapshot từ `state.db` mà `hub.db` không thay đổi byte nào.
  - `crates/app`: pure state tests cho `selected_group_id`, `build_inbox_rows` cây 1 cấp + thu gọn/mở rộng + promote phiên con khi lọc khớp con, `build_spotlight_rows` tìm & nhảy vào `Group`, và `NewSessionDraft` ở chế độ Sub-conversation / Branching.

### Tiêu chí nghiệm thu (Verification Gates)
- `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check` — **0 lỗi**
- `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings` — **0 warning**
- `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace` — **100% PASS**
- `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk` — **PASS**
- `npm --prefix web run typecheck` và `npm --prefix web run build` — **PASS**
- `~/.agent-manager/hub.db` vẫn **100% read-only**, 0 dependency mới trên toàn workspace.
