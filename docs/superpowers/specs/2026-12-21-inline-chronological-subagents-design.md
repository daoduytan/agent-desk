# Thiết kế Hiển thị SubAgent Inline Theo Dòng Thời Gian

- **Ngày:** 2026-12-21
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu (chỉ đọc):**
  - `../agent-manager/web/src/components/chat/ChatStream.tsx`
  - `../agent-manager/web/src/components/chat/SubagentList.tsx`
  - `../agent-manager/web/src/components/chat/ChatSplitSecondaryPane.tsx`
- **Spec liên quan:**
  - [2026-12-15-stage4a2b-runtime-subagents-design.md](./2026-12-15-stage4a2b-runtime-subagents-design.md)
  - [2026-12-20-ui-part3-chat-markdown-diff-design.md](./2026-12-20-ui-part3-chat-markdown-diff-design.md)

---

## 1. Mục tiêu & Lý do (Intent & Why)

Hiện tại trong `agent-desk-with-rust`, danh sách runtime subagents (`SubagentsCard`) đang bị đặt **cố định ở đầu phiên (ngoài vùng cuộn chat)** ở cả Desktop GPUI (`crates/app/src/chat_view.rs`) lẫn Mobile PWA (`web/src/components/SessionDetail.tsx`), và sắp xếp theo mức ưu tiên trạng thái thay vì theo mạch hội thoại. Trong khi đó:

1. Thanh `SubagentsCard` ghim ở đầu phiên chiếm cố định phần trên của khung chat và tách rời hoàn toàn khỏi ngữ cảnh lúc phiên cha khởi chạy subagent.
2. Khi đọc lại lịch sử hội thoại hoặc theo dõi một phiên dài gọi nhiều subagent qua nhiều lượt (kể cả gọi song song), người dùng không biết subagent nào được sinh ra ở lượt nào — trải nghiệm không tự nhiên như các coding agent hiện đại (Claude Code, Cursor, Antigravity IDE).
3. Trong `transcript.jsonl` của phiên cha, bước gọi `invoke_subagent` / `swarm(action="add")` hiện chỉ được `extract_parent_subagent_hints` dùng để đặt tên cho card ở top, còn trong luồng chat nó bị biến thành dòng synthetic `"Tool: invoke_subagent"` và chìm vào `ToolGroup` thường.

**Mục tiêu:** Đưa runtime SubAgent vào **hiển thị inline trực tiếp trong dòng chat theo đúng thời điểm phiên cha gọi nó** (tách khỏi `ToolGroup` thường), bỏ hoàn toàn khung ghim ở đầu phiên, đồng bộ trên **Desktop GPUI** (cả khung chính lẫn secondary split pane) và **Mobile PWA**, đồng thời bảo đảm không bao giờ làm mất dấu các subagent đang chạy/chờ duyệt quyền hoặc chưa gắn được bước gọi.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **0 dependency ngoài mới** ở cả Rust (`Cargo.toml`) và frontend (`web/package.json`).
- **Gắn mốc thời gian chính xác ở `crates/core`:**
  - Mở rộng `extract_parent_subagent_hints` và parser transcript của phiên cha (`antigravity.rs`) để ghi nhận `parent_step_index` + `spawn_order` cho từng subagent (hỗ trợ cả gọi song song nhiều `invoke_subagent` trong cùng 1 step và `swarm(action="add")` đơn hoặc sharded theo `tasks`/`n`).
  - Gắn `spawned_subagents: Vec<SpawnedSubagentRef>` (chứa `id`, `name`, `role`) vào `ChatMessage` của bước gọi tương ứng, và gắn `parent_step_index: Option<i64>` + `spawn_order: usize` vào `SubagentInfo`.
  - Hỗ trợ kế thừa `parent_step_index` cho subagent lồng (`nesting_depth > 1`) từ subagent tổ tiên trực tiếp dưới phiên gốc.
- **Hiển thị inline theo dòng thời gian (Desktop GPUI + Mobile PWA):**
  - Bỏ hoàn toàn `SubagentsCard` khỏi vị trí cố định trên top (ngoài vùng cuộn).
  - Tại đúng bước phiên cha gọi subagent, hiển thị khối thẻ SubAgent inline tương tác (tên, vai trò, badge tầng lồng nếu `nesting_depth > 1`, chấm trạng thái live, hoạt động hiện tại hoặc tóm tắt, badge trạng thái, bấm để mở transcript subagent, nút **■ Dừng** khi đang chạy/chờ duyệt quyền).
  - Khi một lượt chỉ chứa lời gọi khởi chạy subagent (không có văn bản trả lời, không có `thinking`, không có file đính kèm, không có tool thường khác), **ẩn dòng synthetic `"Tool: invoke_subagent"` / `"Tool: swarm"`** để tránh trùng lặp và không nhét vào `ToolGroup`.
  - Khi một lượt vừa có nội dung văn bản (hoặc `thinking` / tool thường khác) vừa gọi subagent, giữ nguyên tin nhắn/tool thường đó và chèn khối SubAgent inline **ngay bên dưới**.
  - Khi bấm vào thẻ SubAgent inline: giữ hành vi hiện tại — mở/focus Subagent split pane trên Desktop GPUI (fallback sang `ChatViewMode::Subagent` khi không dùng split) và mở `#/session/:id/subagent/:subId` trên Mobile PWA.
- **An toàn tuyệt đối cho subagent chưa gắn step hoặc đang chạy ngoài cửa sổ phân trang (`LoadMore`):**
  - Bất kỳ subagent nào **đang hoạt động** (`running` / `waiting_permission` / `has_pending_permission`) nhưng chưa xuất hiện inline trong vùng tin nhắn đang hiển thị (ví dụ: vừa khởi chạy chưa kịp có UUID trong transcript, nằm sau `LoadMore`, hoặc phiên `hub.db` không có transcript Antigravity) **bắt buộc** hiển thị ở khối fallback gọn nằm **bên trong vùng cuộn, ở cuối dòng chat** (ngay trước `StreamingTurn` / activity indicator / `PermissionCard`, giống bố cục bản Go).
  - Subagent đã hoàn tất nhưng **không có `parent_step_index`** (ví dụ thiếu transcript cha) cũng rơi về khối fallback thu gọn ở cuối dòng chat để không biến mất.
  - Subagent đã hoàn tất **có `parent_step_index`** nhưng nằm trước trang tin nhắn hiện tại (`step < first_visible_step`) **không** nhồi xuống cuối chat — chúng nằm yên trong lịch sử và tự hiện inline khi người dùng bấm `LoadMore` (kể cả khi vượt quá giới hạn top-10 `MAX_IDLE_SUBAGENTS_PER_SESSION` trên `Session.subagents`).
- **Đồng bộ cả Secondary Split Pane trên Desktop GPUI** (`crates/app/src/desktop_ux_view.rs`): phiên hiển thị ở split pane phụ cũng render thẻ SubAgent inline + fallback cuối dòng cuộn giống pane chính.

### Non-Goals
- Không thay đổi màn hình đọc transcript của bản thân subagent (`ChatViewMode::Subagent`, `SubagentDetail.tsx`, `render_subagent_split_pane`).
- Không bung nội dung transcript của subagent trực tiếp dạng accordion bên trong dòng chat cha (bấm vào thẻ vẫn mở pane/màn hình xem chi tiết như hiện tại).
- Không thay đổi cách gom quyền duyệt (`PermissionCard` / `QuestionWizardCard`), bộ lọc Inbox (`inbox_active_subagents_summary`), hay cơ chế dừng subagent qua Language Server.
- Không bổ sung runtime subagent cho các agent ngoài Antigravity (giữ nguyên phạm vi Antigravity; các trường mới đều optional nên không ảnh hưởng OpenCode/Codex/Cline).

### Anti-Goals
- **Không hiển thị trùng lặp:** Một `subagent_id` không bao giờ xuất hiện đồng thời cả ở inline lẫn ở khối fallback cuối dòng chat trong cùng một khung nhìn.
- **Không phình payload `GET /api/state`:** Giữ nguyên giới hạn `MAX_IDLE_SUBAGENTS_PER_SESSION = 10` và ngữ nghĩa `sort_and_cap_subagents` trên `Session.subagents`; lịch sử subagent cũ vượt quá top-10 được phục vụ tự nhiên qua `ChatMessage.spawned_subagents` khi người dùng tải thêm tin nhắn cũ.
- **Không làm hỏng tương thích ngược JSON / chữ ký API:** Mọi trường mới trên `SubagentInfo` và `ChatMessage` đều dùng `#[serde(default, skip_serializing_if = ...)]`; giữ nguyên mọi route HTTP hiện có.
- **Không làm nhảy vị trí cuộn trên GPUI `ListState`:** Cập nhật `chat_row_unchanged` và `compute_chat_list_splice` để cập nhật tại chỗ khi trạng thái live của subagent thay đổi mà không reset toàn bộ danh sách cuộn.

---

## 3. Ràng buộc kỹ thuật (Constraints)

- **Biên phụ thuộc (`AGENTS.md`):**
  - `crates/core`: chỉ `std`, `rusqlite`, `serde`, `serde_json` (cấm `gpui`, `axum`, `regex`).
  - `crates/server`: cấm `gpui`.
  - `crates/app`: tách toàn bộ logic sắp xếp/ghép dòng chat vào state thuần (`crates/app/src/state.rs`) để unit test không cần GPU.
- **Tương thích `conversation_summaries.db` và `transcript.jsonl`:** Luôn mở chỉ đọc (read-only); không sửa dữ liệu của Antigravity hay `../agent-manager`.
- **An toàn Rust & UI:** Không `.unwrap()`/`.expect()` trong code sản phẩm, dùng `saturating_*`, không dùng `window.confirm()`, giữ nguyên xử lý IME tiếng Việt và rebuild `web/dist/` sau khi sửa `web/`.
- **Quy ước `camelCase` wire JSON:** `parentStepIndex`, `spawnOrder`, `spawnedSubagents`.

---

## 4. Các phương án đã cân nhắc (Approaches)

| Hướng | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1** | **Đưa nguyên khối `SubagentsCard` vào cuối vùng cuộn chat (đúng như bản Go `agent-manager`).** | Thay đổi nhỏ, không đụng `crates/core` hay parser transcript, giải quyết ngay lỗi bị ghim trên top. Tuy nhiên mọi subagent của một phiên dài vẫn gom chung ở cuối phiên, không theo đúng mạch thời gian từng lượt gọi. |
| **Cách 2 *(Đã chọn)*** | **Hiển thị SubAgent inline theo đúng thời gian gọi trong dòng chat (giống Claude Code / Cursor / Antigravity IDE), kèm fallback ở cuối dòng cuộn cho subagent đang chạy ngoài trang hoặc chưa gắn được step.** | Cần mở rộng parser transcript + model ở `crates/core` và xử lý cẩn thận các ca biên (gọi song song nhiều subagent trong 1 step, phân trang `LoadMore`, subagent vừa khởi chạy chưa có UUID, đồng bộ `ListState::splice`). Đổi lại, luồng đọc hội thoại hoàn toàn tự nhiên theo thời gian và vẫn giữ an toàn như bản Go nhờ khối fallback. |

**Lý do chọn Cách 2:** Người dùng muốn trải nghiệm đọc/theo dõi SubAgent theo đúng dòng thời gian giống các coding agent hiện đại. Nền tảng `extract_parent_subagent_hints` trong `crates/core/src/antigravity.rs` đã có sẵn cơ chế ghép lời gọi `invoke_subagent`/`swarm` với UUID subagent, nên mở rộng để gắn vào timeline vừa tận dụng tối đa hạ tầng sẵn có vừa tránh trùng lặp hay mất trạng thái live.

---

## 5. Thiết kế chi tiết theo tầng

### 5.1. `crates/core` — Models, Transcript Linkage & Workspace Rollup

#### 5.1.1. Mở rộng Models (`crates/core/src/models.rs`)
- Thêm struct nhẹ mô tả tham chiếu subagent được khởi chạy từ một `ChatMessage`:
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
  #[serde(rename_all = "camelCase", default)]
  pub struct SpawnedSubagentRef {
      #[serde(deserialize_with = "deserialize_null_default")]
      pub id: String,
      #[serde(deserialize_with = "deserialize_null_default")]
      pub name: String,
      #[serde(
          default,
          skip_serializing_if = "String::is_empty",
          deserialize_with = "deserialize_null_default"
      )]
      pub role: String,
  }
  ```
- Mở rộng `ChatMessage`:
  ```rust
  #[serde(
      default,
      skip_serializing_if = "Vec::is_empty",
      deserialize_with = "deserialize_null_default"
  )]
  pub spawned_subagents: Vec<SpawnedSubagentRef>,
  ```
- Mở rộng `SubagentInfo`:
  ```rust
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub parent_step_index: Option<i64>,
  #[serde(
      default,
      skip_serializing_if = "is_zero_usize",
      deserialize_with = "deserialize_null_default"
  )]
  pub spawn_order: usize,
  ```

#### 5.1.2. Trích xuất mốc bước gọi & liên kết SubAgent (`crates/core/src/antigravity.rs`)
- Mở rộng `SubagentHint`:
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct SubagentHint {
      pub name: String,
      pub role: String,
      pub step_index: i64,
      pub spawn_order: usize,
  }
  ```
- **Helper phân loại tool khởi chạy subagent (`is_subagent_launch_tool_call`):**
  - Trả `true` cho `invoke_subagent` (không phân biệt hoa/thường), hoặc `swarm` với `args["action"]` (không phân biệt hoa/thường) == `"add"`.
  - Trong `extract_parent_subagent_hints`:
    - Với `invoke_subagent`: đẩy 1 `SubagentHint` với `step_index = effective_step` và `spawn_order` tăng tuần tự `0, 1, 2, ...` trong step đó.
    - Với `swarm(action="add")`:
      - Nếu `args["tasks"]` là mảng không rỗng độ dài `k`: đẩy `k` hint tên `"{name}-1".."{name}-{k}"`, `role = "swarm"`, `step_index = effective_step`, `spawn_order` tăng dần.
      - Else nếu `args["n"]` là số nguyên `k > 1` (chặn trên hợp lý, ví dụ tối đa `64`): đẩy `k` hint tên `"{name}-1".."{name}-{k}"`.
      - Else: đẩy 1 hint tên `name`, `role = "swarm"`.
    - Khi ghép FIFO với UUID ở các bước `GENERIC` / `SYSTEM` / `conversationId` tiếp theo: giữ nguyên logic chống trùng lặp và lưu vào `HashMap<String, SubagentHint>` theo key lowercase UUID.
- **Gắn `spawned_subagents` vào `ChatMessage` trong `parse_transcript_internal`:**
  - Khi `!is_subagent` (đọc transcript phiên cha):
    - Thu thập `hints = extract_parent_subagent_hints(transcript_path, session_id)` (hoặc chạy chung một lượt đọc `stream_transcript_steps` để tránh đọc file 2 lần).
    - Gom nhóm `hints` theo `step_index` thành `BTreeMap<i64, Vec<SpawnedSubagentRef>>`, trong đó mỗi bước được sắp xếp theo `(spawn_order ASC, id ASC)`.
    - **Chọn `tool_name` ưu tiên tool không phải subagent trong `build_chat_message`:**
      - Khi một step chứa hỗn hợp cả tool thường (như `read_file`) lẫn `invoke_subagent` / `swarm(add)`, chọn **tool không phải subagent đầu tiên** làm `(tool_name, tool_args_value, tool_args)` của `ChatMessage`.
      - Nhờ vậy, nếu `msg.tool_name` là `invoke_subagent` hoặc `swarm` (cùng `spawned_subagents` không rỗng) thì chắc chắn toàn bộ tool call của step đó đều là lệnh gọi subagent — không làm mất hiển thị của tool thường đi kèm.
    - Sau khi xây dựng `by_step`, gắn `spawned_subagents` tương ứng vào `ChatMessage` khớp `effective_step`.
    - Trường hợp biên: nếu một `step_index` có `spawned_subagents` nhưng vì lý do hiếm nào đó chưa nằm trong `by_step`, không tạo message rác; các subagent đó vẫn được chèn đúng vị trí theo khoảng `step_index` nhờ `SubagentInfo.parent_step_index`.

#### 5.1.3. Gắn `parent_step_index`, Kế thừa tầng lồng & Biên an toàn (`crates/core/src/workspace.rs`, `crates/core/src/branch.rs`)
- Trong `attach_discovered_subagents`:
  - **Biên an toàn phiên Multi-Agent *(quyết định mặc định)*:** Nếu `sess.is_multi_agent == true`, giữ `parent_step_index = None` và `spawn_order = 0` cho các subagent gắn vào phiên đó (vẫn dùng `hints` để phân giải `name`/`role` như cũ). Lý do: phiên multi-agent đọc tin nhắn từ sổ cái hợp nhất (`handoff.rs` / `state.db`) có hệ tọa độ `step_index` khác với `transcript.jsonl` Antigravity; giữ `None` giúp subagent rơi an toàn về khối `SubagentsFallback` cuối dòng cuộn thay vì bị neo nhầm vào lượt của Codex/OpenCode.
  - Với phiên không phải multi-agent, cho mỗi `raw` subagent gắn vào phiên gốc `sess`:
    - Tra cứu `hints.get(&raw.conversation_id.to_ascii_lowercase())` để lấy `parent_step_index = Some(hint.step_index)` và `spawn_order = hint.spawn_order`.
    - **Kế thừa cho subagent lồng (`nesting_depth > 1`):** Nếu `raw.conversation_id` không có trực tiếp trong `hints` của phiên gốc, lần ngược `parent_links` (tối đa `MAX_SUBAGENT_LINEAGE_DEPTH` bước, có tập `visited` chống vòng lặp) cho tới nút tổ tiên có mặt trong `hints`, kế thừa `parent_step_index = Some(ancestor_hint.step_index)` và gán `spawn_order = ancestor_hint.spawn_order.saturating_add(1000).saturating_add(raw.nesting_depth)` để subagent con luôn đứng ngay sau subagent cha của nó trong cùng lượt.
  - Giữ nguyên `sort_and_cap_subagents` (`MAX_IDLE_SUBAGENTS_PER_SESSION = 10`) và `reconcile_parent_subagent_rollup` không đổi ngữ nghĩa.
- Trong `normalize_branch_snapshot` (`crates/core/src/branch.rs`) ***(quyết định mặc định)***:
  - Xóa `normalized.spawned_subagents.clear()` khi nhân bản các tin nhắn ngữ cảnh nhánh (`is_branch_context = true`, `step_index` âm `-n..=-1`), vì các subagent lịch sử đó thuộc quyền sở hữu của phiên nguồn (bấm từ phiên nhánh mới sẽ bị `load_subagent_messages_for_parent` từ chối `404`). Người dùng vẫn có nút `Open source` trên `BranchDivider` để quay về phiên nguồn khi cần.
- Trong `apply_live_subagent_overlay`:
  - Khi chèn `SubagentInfo` tổng hợp mới từ pending permission chưa có trong DB, để `parent_step_index: None, spawn_order: 0` (tự động xuất hiện ngay trong khối fallback cuối dòng chat cho đến khi transcript/DB đồng bộ).

---

### 5.2. `crates/server` — Hợp đồng Wire API

- Không thêm endpoint mới, không phá vỡ chữ ký hiện tại.
- `GET /api/state` tự động trả thêm `parentStepIndex?` và `spawnOrder?` trong từng phần tử của `session.subagents`.
- `GET /api/sessions/{id}/messages` tự động trả thêm `spawnedSubagents?` trên từng `ChatMessage` có gọi subagent.
- `GET /api/sessions/{id}/subagents/{subagent_id}/messages` đã có sẵn nhánh fallback `resolve_subagent_lineage`, nên bấm vào thẻ subagent lịch sử (kể cả khi đã bị loại khỏi top-10 `session.subagents`) vẫn tải transcript thành công bình thường.

---

### 5.3. Thuật toán dựng dòng chat theo thời gian (Dùng chung quy tắc cho Rust & TypeScript)

Cả `AgentDeskState::build_chat_rows` (`crates/app/src/state.rs`) và `buildChatStreamItems` (`web/src/lib/chatStream.ts`) triển khai **cùng một thuật toán chuẩn hóa** với đầu vào: `visible_messages`, `session_subagents: &[SubagentInfo]`, `is_subagent_view: bool`:

1. **Khi `is_subagent_view == true`:** Không chèn inline subagent hay fallback (giữ nguyên chế độ xem read-only của subagent).
2. **Chuẩn bị chỉ mục (khi `is_subagent_view == false`):**
   - `live_by_id`: map `id.to_ascii_lowercase() -> &SubagentInfo` từ `session_subagents`.
   - `anchored_by_step`: `BTreeMap<i64, Vec<&SubagentInfo>>` gom các `SubagentInfo` có `parent_step_index == Some(step)`, mỗi bucket sắp xếp theo `(spawn_order ASC, id ASC)`.
   - `rendered_ids: HashSet<String>` (lưu ID dạng lowercase để chống trùng lặp tuyệt đối).
   - `first_visible_step` và `last_visible_step`: chỉ tính trên các tin nhắn **không phải `is_branch_context`** (vì tin nhắn branch context nằm trên `BranchDivider` và mang `step_index` âm `-n..=-1`).
3. **Nhận diện bước chỉ gọi subagent (`is_subagent_launch_only_message`):**
   - Trả `true` khi:
     - `!msg.is_branch_context` và `!msg.spawned_subagents.is_empty()`
     - `is_tool_only_message(msg)` là `true` (role assistant/tool, không có `attachments`, không có `thinking`, `content` rỗng hoặc synthetic `"Tool: ..."`)
     - `msg.tool_name` là `"invoke_subagent"` hoặc `"swarm"` (không phân biệt hoa/thường).
4. **Duyệt tuần tự `visible_messages`:**
   - Giữ nguyên logic `LoadMore`, `BranchDivider` và bỏ qua tin nhắn assistant đang stream trùng với `StreamingTurn`.
   - Nếu `msg.is_branch_context == true`: bỏ qua toàn bộ bước neo subagent và xử lý `msg` như tin nhắn ngữ cảnh nhánh bình thường.
   - Với `msg.is_branch_context == false`:
     - Trước khi xử lý `msg` ở `step = msg.step_index`: nếu `anchored_by_step` có bucket `s` với `first_visible_step <= s < step` chưa phát (do step `s` không tạo `ChatMessage`), flush `pending_tools`, phát một dòng `SubagentGroup` cho các subagent chưa nằm trong `rendered_ids` ở bucket `s`, và đánh dấu chúng vào `rendered_ids`.
     - Gom danh sách subagent của `msg.step_index`:
       - Bắt đầu từ `msg.spawned_subagents` (giữ đúng thứ tự): với mỗi `ref`, nếu có trong `live_by_id` thì lấy live `SubagentInfo`, nếu không (ví dụ subagent lịch sử quá top-10) thì dựng bản hiển thị chỉ đọc (`status = Idle`, `name = ref.name`, `role = ref.role`, `id = ref.id`).
       - Nối thêm mọi subagent trong `anchored_by_step[msg.step_index]` chưa có trong danh sách trên (ví dụ subagent lồng `nesting_depth > 1` kế thừa `parent_step_index`), khử trùng lặp theo lowercase `id`.
     - Nếu danh sách subagent của step này **không rỗng**:
       - Nếu `is_subagent_launch_only_message(msg)`:
         - Flush `pending_tools` trước.
         - **Không** phát `Message` và **không** đẩy `msg` vào `pending_tools`.
         - Phát ngay `SubagentGroup` với danh sách subagent vừa gom.
       - Ngược lại (`msg` có văn bản trả lời, `thinking`, `attachments`, hoặc tool thường khác):
         - Xử lý `msg` bình thường (`is_tool_only_message(msg)` → đẩy vào `pending_tools` rồi flush; ngược lại flush `pending_tools` rồi phát `Message`).
         - Phát ngay `SubagentGroup` liền sau `msg`.
       - Đánh dấu mọi ID đã phát vào `rendered_ids`.
     - Nếu danh sách subagent của step này rỗng: xử lý `msg` hoàn toàn như hiện tại.
5. **Cuối vòng lặp & Khối Fallback:**
   - Flush `pending_tools` còn lại.
   - Nếu `last_visible_step` tồn tại: phát các bucket `anchored_by_step` có `s > last_visible_step` chưa nằm trong `rendered_ids` (ví dụ subagent vừa sinh ở step mới nhất khi tin nhắn chưa kịp reload) dưới dạng `SubagentGroup` cuối dòng và đánh dấu vào `rendered_ids`.
   - Xây dựng `fallback_subagents` từ `session_subagents` (giữ nguyên thứ tự ưu tiên từ `sort_and_cap_subagents`) với các phần tử có lowercase `id` **không** thuộc `rendered_ids` và thỏa ít nhất một điều kiện:
     - `is_subagent_active(sub)` (`Running` / `WaitingPermission` / `has_pending_permission`) — đảm bảo không bao giờ ẩn subagent đang chạy/chờ duyệt dù nằm trước `LoadMore`, chưa có UUID trong transcript, hay phiên chưa tải tin nhắn.
     - `sub.parent_step_index.is_none()` — subagent đã xong nhưng không định vị được bước gọi trong transcript (bao gồm phiên multi-agent).
     - `first_visible_step.is_none()` — phiên chưa có tin nhắn gốc nào ngoài branch context hoặc đang rỗng.
   - *(Lưu ý: subagent đã xong có `parent_step_index < first_visible_step` không đưa vào `fallback_subagents`; chúng sẽ xuất hiện đúng vị trí inline khi người dùng bấm tải thêm tin nhắn cũ.)*
   - Nếu `!fallback_subagents.is_empty()`: phát một dòng `SubagentsFallback` đặt sau tin nhắn cuối cùng và **trước** `StreamingTurn` / activity indicator / `PermissionCard`.

---

### 5.4. `crates/app` — Desktop GPUI

#### 5.4.1. State thuần (`crates/app/src/state.rs`)
- Định nghĩa kiểu hiển thị cho phần tử subagent inline:
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct InlineSubagentEntry {
      pub id: String,
      pub fallback_name: String,
      pub fallback_role: String,
  }
  ```
- Mở rộng `ChatRow`:
  ```rust
  pub enum ChatRow {
      LoadMore { hidden_older: usize },
      BranchDivider,
      Message { message_index: usize },
      ToolGroup { message_indices: Vec<usize> },
      SubagentGroup { entries: Vec<InlineSubagentEntry> },
      SubagentsFallback { subagent_ids: Vec<String> },
      StreamingTurn,
  }
  ```
- Trong `build_chat_rows(&self)`:
  - Nếu `visible.is_empty() && !has_streaming`: vẫn kiểm tra `active_session().subagents` — nếu có subagent thì trả `[ChatRow::SubagentsFallback { ... }]` thay vì rỗng.
  - Thực thi đúng thuật toán ở Mục 5.3.

#### 5.4.2. Virtualized List & Sync (`crates/app/src/view.rs`)
- Cập nhật `chat_row_unchanged` và `compute_chat_list_splice` nhận thêm lát cắt subagents trước/sau (`prev_subagents`, `next_subagents`) và trạng thái `stopping` / `expanded` liên quan:
  - Với `ChatRow::SubagentGroup { entries }`: so sánh bản ghi live `SubagentInfo` tìm theo `entry.id` giữa `prev_subagents` và `next_subagents` (cùng trạng thái đang dừng `subagent_stopping_ids` và trạng thái đang mở trong split pane). Khi thay đổi, splice đúng từ vị trí đó trở đi để `gpui::list` đo lại chiều cao mượt mà mà không giật cuộn.
  - Với `ChatRow::SubagentsFallback { subagent_ids }`: so sánh tương tự cho các ID trong fallback.
- Trong `toggle_idle_subagents_card` và `toggle_finished_subagents_fold`: tìm chỉ số dòng `ChatRow::SubagentsFallback` trong `self.chat_rows` (nếu có) và gọi `self.chat_list.splice(row_ix..row_ix + 1, 1)` để cập nhật chiều cao khi đóng/mở (tương tự `handle_toggle_tool_group`).

#### 5.4.3. Giao diện Chat chính & Secondary Split Pane (`chat_view.rs`, `desktop_ux_view.rs`)
- **`crates/app/src/chat_view.rs`:**
  - **Xóa** lời gọi `self.render_subagents_card(sess, p, cx)` khỏi `render_chat_column` (vị trí cố định trên top ngoài `chat-body-container`).
  - Render `ChatRow::SubagentGroup { entries }` bằng `render_inline_subagent_group`:
    - Canh lề thẳng hàng với khối tin nhắn/tool trong cột chat (`w_full`, `rounded(px(8.0))`, `border_1`, `border_color(p.border_hairline)`, `bg(p.bg_card)`).
    - Nếu có ≥ 2 subagent trong cùng lượt gọi song song, hiển thị tiêu đề gọn phía trên (ví dụ icon + `"2 subagents"` cùng đếm số đang chạy nếu có) rồi xếp các dòng `render_subagent_row` bên dưới; nếu chỉ có 1 subagent, hiển thị trực tiếp thẻ gọn 1 dòng không cần header thừa.
    - Mỗi dòng tái sử dụng `render_subagent_row` (tên, badge `role`, badge `L2`/`L3` khi `nesting_depth > 1`, tóm tắt/activity live, status pill, trạng thái nổi nhẹ khi đang mở ở split pane, bấm mở split pane / `ChatViewMode::Subagent`, nút `■ Stop` khi active).
    - Với `ChatRow::Message`: khi `msg` đã có `spawned_subagents` không rỗng và `msg.tool_name` là `invoke_subagent` / `swarm`, ẩn khối collapsible tool JSON trùng lặp trên bubble tin nhắn (chỉ hiển thị prose / thinking / attachments).
  - Render `ChatRow::SubagentsFallback { subagent_ids }` bằng `render_subagents_fallback_row` (tái sử dụng bố cục gọn của `render_subagents_card`, nằm trong dòng cuộn, không khóa cứng chiều cao tràn ngoài layout).
- **`crates/app/src/desktop_ux_view.rs`:**
  - Trong `render_secondary_session_split_pane`: áp dụng cùng quy tắc gắn inline subagent (dùng `msg.spawned_subagents` + `sess.subagents`) để hiển thị thẻ subagent gọn ngay tại lượt gọi và khối fallback ở cuối `msg_list` (trước streaming card), bấm vào mở/focus subagent trong split layout (`handle_open_subagent_in_split`).

---

### 5.5. `web/` — Mobile PWA (và rebuild `web/dist/`)

- **`web/src/types.ts`:**
  - Thêm `SpawnedSubagentRef { id: string; name: string; role?: string }`.
  - Thêm `parentStepIndex?: number; spawnOrder?: number` vào `SubagentInfo`.
  - Thêm `spawnedSubagents?: SpawnedSubagentRef[]` vào `ChatMessage`.
- **`web/src/lib/chatStream.ts`:**
  - Thêm `ResolvedInlineSubagent` và 2 variant mới vào `ChatStreamItem`:
    - `{ type: "subagent_group"; key: string; items: ResolvedInlineSubagent[] }`
    - `{ type: "subagents_fallback"; key: string; subagents: SubagentInfo[] }`
  - Mở rộng `buildChatStreamItems(messages, opts)` nhận thêm `subagents?: readonly SubagentInfo[]` và `isSubagentView?: boolean`, triển khai đúng thuật toán ở Mục 5.3.
  - Bổ sung helper `isSubagentLaunchOnlyMessage(msg)`.
- **`web/src/components/SessionDetail.tsx`:**
  - **Xóa** `<SubagentsCard ... />` ở vị trí cố định phía trên `.chat-scroll-wrap`.
  - Truyền `subagents: session.subagents` vào `buildChatStreamItems`.
  - Khi `messages.length === 0 && !streamingTurn && (session.subagents?.length ?? 0) > 0`: vẫn render khối fallback subagents thay vì chỉ hiện trạng thái rỗng.
  - Render `streamItem.type === "subagent_group"` bằng component `InlineSubagentGroup` (hiển thị từng subagent với trạng thái live, tóm tắt/activity, badge `role` / tầng lồng, bấm gọi `onOpenSubagent`, nút `■ Dừng` khi active).
  - Render `streamItem.type === "subagents_fallback"` bằng `SubagentsCard` (nhận danh sách `streamItem.subagents` đã lọc) ngay trong `.chat-scroll` trước streaming/permissions.
  - Trên bubble tin nhắn `msg`: ẩn `<CollapsibleBlock label="🛠 Tool: ...">` khi `msg.spawnedSubagents?.length > 0` và `msg.toolName` là `invoke_subagent` / `swarm` để tránh lặp thông tin.
- **`web/src/styles.css` & `web/dist/`:**
  - Thêm style cho `.inline-subagents-group` (căn gọn theo luồng chat, nhẹ hơn card ở top cũ, rõ phân biệt active/waiting/done) và chỉnh `.subagents-card` khi nằm trong `.chat-scroll` (bo góc, margin dọc hợp lý thay vì border full-bleed ở top).
  - Chạy `npm run build` trong `web/` để cập nhật bản nhúng `web/dist/`.

---

## 6. Kiểm thử & Xác minh (Testing Strategy)

- **Unit tests `crates/core`:**
  - `antigravity.rs`: test `extract_parent_subagent_hints` giữ đúng `step_index` + `spawn_order` cho (a) gọi 1 `invoke_subagent`, (b) gọi song song nhiều `invoke_subagent` trong cùng step, (c) `swarm(action="add")` đơn và sharded (`tasks` / `n`), (d) `parse_transcript` gắn đúng `ChatMessage.spawned_subagents` và ưu tiên giữ tool thường khi step có hỗn hợp tool + `invoke_subagent`.
  - `workspace.rs`: test `attach_discovered_subagents` gắn `parent_step_index` + `spawn_order`, kế thừa `parent_step_index` cho subagent lồng (`nesting_depth == 2`), bỏ qua gán `parent_step_index` trên phiên `is_multi_agent == true`, và `apply_live_subagent_overlay` đặt `parent_step_index: None` cho subagent tổng hợp chưa có trong DB.
  - `branch.rs`: test `normalize_branch_snapshot` xóa `spawned_subagents` trên tin nhắn ngữ cảnh nhánh (`is_branch_context == true`).
  - `models.rs`: test serde roundtrip & omit default cho `SpawnedSubagentRef`, `ChatMessage.spawned_subagents`, `SubagentInfo.parent_step_index` / `spawn_order`.
- **Unit tests `crates/app`:**
  - `state.rs`: test `build_chat_rows` cho đủ kịch bản:
    1. Bước thuần `invoke_subagent` bị ẩn synthetic tool bubble và thay bằng `ChatRow::SubagentGroup` đúng vị trí (không rơi vào `ToolGroup`).
    2. Bước có prose + `invoke_subagent` giữ `ChatRow::Message` rồi chèn `ChatRow::SubagentGroup` ngay sau.
    3. Gọi song song nhiều subagent trong 1 lượt → 1 `ChatRow::SubagentGroup` theo đúng `spawn_order`.
    4. Subagent đã xong nằm trước `LoadMore` (`step < first_visible_step`) không rơi vào fallback, và xuất hiện inline khi bấm `LoadMore` (kể cả khi không nằm trong top-10 `session.subagents`).
    5. Subagent đang chạy/chờ quyền nằm trước `LoadMore` hoặc `parent_step_index == None` xuất hiện trong `ChatRow::SubagentsFallback` (không trùng lặp nếu đã xuất hiện inline).
    6. `ChatViewMode::Subagent` không chèn subagent card của phiên cha.
  - `view.rs`: test `compute_chat_list_splice` phát hiện thay đổi trạng thái/activity/stopping của subagent trong `ChatRow::SubagentGroup` và `ChatRow::SubagentsFallback`.
- **Unit tests `web/`:**
  - Test `buildChatStreamItems` trong `web/` (Vitest nếu có hoặc build + TypeScript check `npm run build` / `npx tsc --noEmit`) đối chiếu cùng bộ kịch bản trên.
- **Cổng kiểm tra bắt buộc (`AGENTS.md`):**
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --bin agent-desk`

---

## 7. Quyết định mặc định & Phần để lại cho Builder

### Quyết định mặc định đã chốt trong thiết kế *(mời bạn kiểm tra lại khi duyệt)*
- **Hành vi khi bấm thẻ SubAgent inline:** Giữ nguyên cơ chế mở split pane (Desktop) / màn hình `SubagentDetail` (Mobile), không bung transcript dạng accordion trong dòng chat chính.
- **Xóa hẳn khung cố định ở top:** Không giữ thanh sticky ở đầu phiên; mọi subagent chưa gắn step hoặc đang chạy nằm ngoài trang hiện tại hiển thị trong khối fallback gọn ở cuối vùng cuộn (khớp bản Go).
- **Giới hạn `MAX_IDLE_SUBAGENTS_PER_SESSION = 10`:** Giữ nguyên trên `Session.subagents`; lịch sử subagent cũ hơn được hiển thị nhờ `ChatMessage.spawned_subagents` khi tải tin nhắn.
- **Tin nhắn ngữ cảnh nhánh (`is_branch_context == true`):** Xóa `spawned_subagents` trong `normalize_branch_snapshot` và không gắn inline subagent lên phần lịch sử phía trên `BranchDivider` (tránh bấm nhầm vào subagent thuộc phiên nguồn gây lỗi `404`; vẫn có nút `Open source` trên `BranchDivider`).
- **Phiên Multi-Agent (`is_multi_agent == true`):** Giữ `parent_step_index = None` cho runtime subagent Antigravity trong phiên multi-agent để rơi an toàn về khối `SubagentsFallback` cuối dòng cuộn (tránh lệch hệ tọa độ `step_index` của sổ cái hợp nhất `handoff.rs`).

### Phần để lại cho Builder tự quyết hợp lý
- Chi tiết khoảng cách padding, kích thước chữ/icon, màu viền tinh chỉnh theo `ThemeTokens` hiện có trên GPUI và CSS variables trong `web/src/styles.css`.
- Cách tổ chức tách hàm helper nhỏ trong `chat_view.rs`, `desktop_ux_view.rs`, `SessionDetail.tsx` để tránh trùng lặp code render dòng subagent.
