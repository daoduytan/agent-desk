# Thiết kế Hiển thị Tin nhắn Streaming Có Cấu trúc (Desktop GPUI + Mobile PWA)

- **Ngày:** 2026-12-22
- **Repo đích:** `agent-desk-with-rust`
- **Spec liên quan:**
  - [2026-12-20-ui-part3-chat-markdown-diff-design.md](./2026-12-20-ui-part3-chat-markdown-diff-design.md)
  - [2026-12-21-session-status-spinner-design.md](./2026-12-21-session-status-spinner-design.md)
  - [2026-12-21-inline-chronological-subagents-design.md](./2026-12-21-inline-chronological-subagents-design.md)

---

## 1. Mục tiêu & Lý do (Intent & Why)

Hiện tại trong `agent-desk-with-rust`, khi người dùng gửi prompt và agent đang thực thi một lượt (`StreamingTurn`), giao diện streaming ở cả **Desktop GPUI** (`crates/app`) lẫn **Mobile PWA** (`web/`) khác khá nhiều so với trải nghiệm chuẩn của các coding agent hiện đại (Antigravity IDE, Codex, Claude Code, OpenCode):

1. **Dữ liệu có cấu trúc bị nén phẳng ở `crates/core`:**
   - `parse_session_update` (`crates/core/src/acp/wire.rs`) và `map_update_notification` (`crates/core/src/codex/convert.rs`) đều bỏ qua `toolCallId` / `itemId`, `toolName`, `status`, `rawInput`, `rawOutput`, và Codex còn bỏ qua hẳn `item/completed`, ép mọi cập nhật về một chuỗi `text` phẳng trên `AcpEvent::Update`.
2. **UI gộp phẳng & mất lịch sử tool trong lượt:**
   - `StreamingTurn` (`crates/app/src/state.rs`) chỉ lưu 3 chuỗi rời (`assistant_text`, `thinking_text`, `activity`). Mỗi lần có `ToolActivity` mới, `turn.activity` bị ghi đè nên mất toàn bộ các tool đã chạy trước đó; mọi thinking và text bị dồn vào 2 khung cố định nên mất hoàn toàn nhịp xen kẽ *suy nghĩ → giải thích → chạy tool → suy nghĩ tiếp → trả lời*.
   - Trên server (`crates/server/src/live.rs`) và Mobile PWA (`web/src/App.tsx`, `SessionDetail.tsx`), các event `ToolActivity` thậm chí không được đưa vào `ServerStreamingTurn`, nên điện thoại hoàn toàn không thấy tool nào đang chạy trong lúc stream.
3. **Bố cục bị giật khi kết thúc lượt (`TurnCompleted`):**
   - Vì giao diện lúc đang stream khác xa bố cục sau khi đọc lại transcript (`Thinking` card thu gọn, `ToolGroup` card, Markdown), khi lượt kết thúc người dùng thấy khung chat nhảy đột ngột.

**Mục tiêu:** Xây dựng hệ thống streaming có cấu trúc end-to-end (**Mức 2**) xuyên suốt `crates/core` → `crates/server` → `crates/app` (Desktop GPUI, bao gồm cả secondary split pane) và `web/` (Mobile PWA), hiển thị đúng dòng thời gian các khối `Thinking` ↔ `ToolGroup` ↔ `AssistantText`, cập nhật trạng thái trực tiếp theo từng `toolCallId` / `itemId` (spinner đang chạy → hoàn thành / lỗi), cho phép bấm mở xem tham số (`args`) và log đầu ra (`output`) ngay trong lúc chạy, đồng thời giữ tương thích ngược hoàn toàn với các agent gửi ít metadata.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **0 dependency ngoài mới** ở cả Rust (`Cargo.toml`) và frontend (`web/package.json`).
- **Giữ đầy đủ metadata tool call ở `crates/core`:**
  - Mở rộng `ParsedSessionUpdate` và `AcpEvent::Update` với trường tùy chọn `tool: Option<AcpToolUpdate>` (`tool_call_id`, `tool_name`, `title`, `status`, `args`, `output`, `output_append`), vẫn giữ `text: String` để tương thích ngược.
  - Cập nhật `parse_session_update` (ACP: Antigravity, OpenCode, Cline, Cursor/Grok Build, Devin) để trích xuất `toolCallId`, `title`, `toolName`/`kind`, `status`, `rawInput`, `rawOutput`/`content` (bao gồm cả text content, nested content, và diff preview).
  - Cập nhật `map_update_notification` (Codex) để trích xuất đầy đủ `item/started`, `item/commandExecution/outputDelta`, `item/fileChange/outputDelta`, và bổ sung xử lý `item/completed` (chỉ cho các item loại tool, gồm cả trạng thái lỗi khi `exitCode != 0`).
- **Một mô hình timeline & reducer dùng chung (`crates/core/src/streaming.rs`):**
  - Định nghĩa `StreamingToolCall`, `StreamingBlock` (`Thinking`, `AssistantText`, `ToolGroup`) và hàm reducer thuần `apply_streaming_update(...)` dùng chung cho cả `crates/app` và `crates/server`, đồng thời cài đặt bản mirror 1-1 ở `web/src/lib/streamingTurn.ts`.
  - Upsert tại chỗ theo `tool_call_id`, gom nhóm tool call liên tiếp, tự hoàn tất các tool cũ còn `Running` khi model chuyển sang phát text/thinking mới (nhưng vẫn cho phép `tool_call_update(failed)` đến muộn cập nhật lại trạng thái), và xử lý fallback gọn gàng cho agent không gửi `tool_call_id`.
- **Trải nghiệm đóng/mở mặc định đúng như đã chốt:**
  - **Thinking:** Mở gọn khi là khối đang stream cuối cùng; **tự động thu gọn** thành 1 dòng preview (`Thinking — ...`) ngay khi agent chuyển sang khối tiếp theo (`ToolGroup` hoặc `AssistantText`). Người dùng bấm vào có thể tự đóng/mở ghi đè mà không bị chunk tiếp theo reset lại.
  - **ToolGroup:** **Mở sẵn danh sách từng bước** trong lúc đang stream để thấy ngay spinner / tích xanh / dấu lỗi của từng bước; người dùng có thể bấm header để thu gọn cả nhóm.
  - **Chi tiết từng bước tool (args + output):** **Đóng mặc định**; bấm vào bước có args hoặc output để mở xem trực tiếp (kể cả output đang nối dài theo `outputDelta`).
- **Đồng bộ xuyên suốt Desktop GPUI + Mobile PWA:**
  - Desktop GPUI: cột chat chính (`chat_view.rs`) và secondary split pane (`desktop_ux_view.rs`), giữ cơ chế batch flush (`STREAM_UI_FLUSH_INTERVAL`) và chỉ splice dòng `ChatRow::StreamingTurn` cuối danh sách để không giật vị trí cuộn.
  - Embedded Server & Mobile PWA: `ServerStreamingTurn` lưu sẵn `blocks` + `activity` để client mới kết nối hoặc F5 giữa chừng nhận ngay toàn bộ tiến trình đang chạy qua `GET /api/state` và `WsServerMessage::Hello`; cập nhật trực tiếp qua `/ws` bằng `AcpEvent::Update`.

### Non-Goals
- Không thay đổi định dạng lưu trữ hay parser transcript lịch sử (`antigravity.rs`, `hub_reader.rs`, `agent_store.rs`) và không thay đổi cách hiển thị tin nhắn đã lưu sau khi `TurnCompleted`.
- Không hiển thị inline diff syntax-highlighted đầy đủ (side-by-side / hunk viewer) ngay bên trong bước tool đang stream — output/diff trong bước tool hiển thị dạng văn bản monospace gọn gàng (Diff Viewer ở tab Diff giữ nguyên).
- Không thay đổi luồng `PermissionCard` / `QuestionWizardCard` hoặc nút Stop/Cancel trên Composer.
- Không thêm hỗ trợ streaming subagent lồng riêng biệt vào `StreamingTurn` (subagent vẫn theo cơ chế inline timeline ở spec trước).

### Anti-Goals
- **Không làm nhân bản dòng tool giả** khi Codex phát hàng chục `outputDelta` hoặc ACP phát nhiều `tool_call_update` cho cùng một `toolCallId`.
- **Không làm phình RAM hoặc giật UI** khi một lệnh chạy in ra hàng trăm KB log: bắt buộc giới hạn bộ đệm `output` và `args` an toàn theo biên UTF-8 (giữ phần đuôi mới nhất cho output).
- **Không phá vỡ tương thích JSON / API cũ:** Mọi trường mới trên `AcpEvent::Update` và `ServerStreamingTurn` đều dùng `#[serde(default, skip_serializing_if = ...)]`; giữ nguyên `assistantText` / `thoughtText` cho các consumer hiện hữu (`workflow_bridge`, Voice TTS, deduplication).
- **Không để dòng command dài làm vỡ xuống dòng chữ 1 ký tự trong GPUI:** Mọi container bên trong `render_streaming_turn` bắt buộc tuân thủ quy tắc `min_w(px(0.0))` + `truncate()` cho nhãn 1 dòng và bọc ngoài bằng `centered_chat_row`.

---

## 3. Ràng buộc kỹ thuật (Constraints)

- **Biên phụ thuộc (`AGENTS.md`):**
  - `crates/core`: chỉ dùng `std`, `serde`, `serde_json` (cấm `gpui`, `axum`).
  - `crates/server`: chỉ phụ thuộc `crates/core` và thư viện server (cấm `gpui`).
  - `crates/app`: toàn bộ trạng thái toggle/override và cập nhật `StreamingTurn` nằm trong state thuần (`crates/app/src/state.rs`) để unit test chạy không cần GPU.
- **An toàn Rust & UTF-8:** Không `.unwrap()` / `.expect()` trong code sản phẩm; dùng phép toán `saturating_*`; cắt chuỗi theo ranh giới ký tự UTF-8 hợp lệ (dùng `floor_char_boundary` hoặc duyệt `char_indices`).
- **Build frontend:** Mọi thay đổi trong `web/src/` bắt buộc kiểm thử bằng Vitest (`npm test`) và build lại `web/dist/` (`npm run build`) để nhúng vào `agent-desk-server`.
- **Quy ước wire JSON `camelCase`:** `toolCallId`, `toolName`, `outputAppend`, `outputTruncated`, `hasUpstreamId`, `blocks`, `activity`.

---

## 4. Các phương án đã cân nhắc (Approaches)

| Phương án | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Mức 1 — Timeline phẳng ở UI** | Giữ nguyên `AcpEvent::Update { session_id, kind, text }`, chỉ đổi `StreamingTurn` sang danh sách block theo thứ tự nhận event. | Sửa nhỏ hơn, không đụng `crates/core`. **Nhược điểm lớn:** không phân biệt được tạo mới tool vs cập nhật trạng thái vs `outputDelta` (Codex bắn hàng chục `outputDelta` cho 1 lệnh), dẫn tới trùng lặp dòng tool giả hoặc buộc phải ghi đè 1 dòng đơn — không thể hiển thị spinner/check/lỗi hay mở xem output theo từng tool. |
| **Mức 2 *(Đã chọn)*** — **Structured streaming end-to-end** | Giữ thêm `tool: Option<AcpToolUpdate>` ở `crates/core` (ACP + Codex), dùng một timeline reducer chung (`StreamingBlock`) cho `core`, `server`, `app` và mirror sang `web/`. | Phạm vi chạm cả 4 tầng (`core`, `server`, `app`, `web`), cần xử lý cẩn thận giới hạn bộ đệm log và fallback cho agent thiếu `toolCallId`. **Ưu điểm:** upsert chính xác từng tool call, hiển thị spinner → tích xanh / lỗi, xem trực tiếp args + output đang chạy, chuyển tiếp mượt khi `TurnCompleted`, và đồng bộ hoàn toàn giữa Desktop GPUI với Mobile PWA. |

**Lý do chọn Mức 2:** Cả giao thức ACP và Codex vốn đã gửi đầy đủ `toolCallId`/`itemId`, trạng thái và input/output trên dây truyền; giữ lại siêu dữ liệu này bằng trường tùy chọn `Option<AcpToolUpdate>` vừa sạch về kiến trúc vừa giải quyết triệt để vấn đề nhân bản tool call và tạo trải nghiệm sát nhất với các coding agent.

---

## 5. Thiết kế chi tiết theo tầng

### 5.1. `crates/core` — Wire Metadata, Parsers & Shared Streaming Reducer

#### 5.1.1. Mở rộng Wire Types (`crates/core/src/acp/wire.rs`, `manager.rs`, `mod.rs`)

Thêm 2 kiểu dữ liệu công khai và re-export tại `agent_desk_core::acp`:

```rust
/// Lifecycle state of a single tool call inside a live streaming turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpToolStatus {
    #[default]
    Running,
    Completed,
    Failed,
}

/// Optional structured tool-call payload attached to [`AcpEvent::Update`]
/// when `kind == AcpUpdateKind::ToolActivity`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AcpToolUpdate {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tool_call_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default)]
    pub status: AcpToolStatus,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub args: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub output_append: bool,
}
```

Mở rộng `ParsedSessionUpdate` (`wire.rs`) và `AcpEvent::Update` (`manager.rs`):

```rust
pub struct ParsedSessionUpdate {
    pub session_id: String,
    pub kind: AcpUpdateKind,
    pub text: String,
    pub tool: Option<AcpToolUpdate>,
}

// Trong enum AcpEvent:
Update {
    session_id: String,
    kind: AcpUpdateKind,
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool: Option<AcpToolUpdate>,
},
```

#### 5.1.2. Parser ACP `session/update` (`crates/core/src/acp/wire.rs`)

Khi `parse_session_update` xác định `kind == AcpUpdateKind::ToolActivity` (các `sessionUpdate` dạng `tool_call`, `tool_call_update`, chứa `"tool"`, hoặc chỉ có `title`):

- **`tool_call_id`:** Đọc lần lượt `update.toolCallId` → `update.callId` → `update.id` (trim chuỗi).
- **`tool_name`:** Đọc `update.toolName` → `update.name` → `update.kind` (bỏ qua nếu giá trị là `"other"` rỗng nghĩa; chuẩn hóa trim).
- **`status`:** Ánh xạ không phân biệt hoa/thường từ `update.status`:
  - `"completed" | "done" | "succeeded" | "success"` → `AcpToolStatus::Completed`
  - `"failed" | "error" | "cancelled" | "canceled" | "rejected" | "denied"` → `AcpToolStatus::Failed`
  - Còn lại (`"pending"`, `"in_progress"`, `"running"`, `"started"`, hoặc vắng mặt) → `AcpToolStatus::Running`
- **`args`:** Đọc từ `update.rawInput` → `update.arguments` → `update.input`. Nếu là JSON object/array không rỗng thì serialize gọn (`serde_json::to_string_pretty` hoặc compact, giới hạn `MAX_STREAMING_TOOL_ARGS_BYTES = 16 * 1024` bằng hàm cắt an toàn UTF-8); nếu là chuỗi không rỗng thì giữ nguyên chuỗi đã trim.
- **`title`:**
  - Ưu tiên `update.title` (đã trim).
  - Nếu `title` rỗng nhưng `rawInput` là object chứa `command`/`CommandLine`/`path`/`Path`/`query`, tự dựng nhãn ngắn dạng `"{name}: {value}"` (đồng nhất với `format_tool_step_label`).
  - Nếu vẫn rỗng và `tool_name` không rỗng, dùng `tool_name`.
- **`output` & `output_append`:**
  - Kiểm tra `update.delta` (chuỗi không rỗng) → `output = delta`, `output_append = true`.
  - Nếu không có `delta`, kiểm tra `update.rawOutput` (chuỗi hoặc JSON stringify), rồi tới `update.content`:
    - Hỗ trợ đầy đủ các biến thể content của ACP `tool_call_update`:
      1. `{ "type": "text", "text": "..." }`
      2. `{ "type": "content", "content": { "type": "text", "text": "..." } }`
      3. `{ "type": "diff", "path": "...", "oldText": "...", "newText": "..." }` → định dạng tóm tắt gọn (`"Diff: {path}"` kèm nội dung mới nếu ngắn)
      4. Mảng các phần tử trên, ghép bằng `"\n"`.
    - `output_append = false` (snapshot mới nhất của tool output).
  - **Tránh trùng `title` với `output`:** Nếu `update.content` được dùng làm fallback cho `text` (khi không có `title` và không có `tool_call_id`), không nhân bản nó vào `output` nữa.
- **Hỗ trợ bản cập nhật thuần trạng thái / output:** Nếu `kind == ToolActivity` mà cả `title` và `content` text đều rỗng nhưng có `tool_call_id` (ví dụ `tool_call_update` chỉ báo `{ "toolCallId": "tc-1", "status": "completed" }`), `parse_session_update` **vẫn trả về `Some(...)`** với `text = ""` và `tool = Some(...)`. Như vậy UI vẫn đóng được spinner của `tc-1` mà không ghi đè `session.activity` bằng chuỗi rỗng.
- **Giữ nguyên hành vi cho `AgentMessageChunk`, `AgentThoughtChunk`, `OtherSummary`:** `tool = None`, bảo toàn whitespace/newline cho message & thought chunks như hiện tại.

#### 5.1.3. Parser Codex (`crates/core/src/codex/convert.rs`)

Mở rộng `map_update_notification(session_id, method, params)`:

1. **`"item/started"`:**
   - Lấy `item = params.item`, `item_id = item.id` (fallback `params.itemId`).
   - Giữ nguyên chuỗi `text` hiện có (ví dụ `"Đang chạy lệnh: cargo test"`, `"Đang sửa tệp: ..."`, `"Đang gọi fs.read"`, `"Tìm web: ..."`, `"Đang lập kế hoạch"`) để giữ nguyên `session.activity` và tương thích test cũ.
   - Đính kèm `tool: Some(AcpToolUpdate)`:
     - `commandExecution`: `tool_name = "run_command"`, `title = "run_command: {cmd}"`, `args = json!({ "command": cmd })`, `status = Running`.
     - `fileChange`: `tool_name = "file_change"`, `title = "file_change: {paths}"` (hoặc `"file_change"`), `args = json!({ "paths": paths })`, `status = Running`.
     - `mcpToolCall`: `tool_name = "{server}.{tool}"` (hoặc phần không rỗng), `title = tool_name`, `args` từ `item.arguments` (nếu có), `status = Running`.
     - `webSearch`: `tool_name = "web_search"`, `title = "web_search: {query}"`, `args = json!({ "query": query })`, `status = Running`.
     - `plan`: `tool_name = "plan"`, `title = "plan"`, `status = Running`.

2. **`"item/commandExecution/outputDelta"` và `"item/fileChange/outputDelta"`:**
   - Lấy `raw_delta = params.delta` (không drop nếu chỉ có newline khi có `item_id`), `item_id = params.itemId` (fallback `params.id`).
   - `text`: dòng cuối không rỗng sau khi trim (giống hiện tại; nếu không có thì `""`).
   - `tool`:
     - `tool_call_id = item_id`
     - `tool_name`: `"run_command"` (cho `commandExecution`) hoặc `"file_change"` (cho `fileChange`)
     - `title`: để rỗng `""` khi có `item_id` (để upsert giữ nguyên tiêu đề lệnh gốc từ `item/started`), hoặc fallback về `text` khi không có `item_id`.
     - `status = Running`
     - `output = raw_delta`, `output_append = true`.
   - Nếu cả `item_id` rỗng lẫn `text` rỗng → trả `None`.

3. **`"item/completed"` *(bổ sung mới)*:**
   - Chỉ xử lý khi `item.type` thuộc `{"commandExecution", "fileChange", "mcpToolCall", "webSearch", "plan"}` (bỏ qua `agentMessage`, `reasoning`, `userMessage`).
   - Lấy `item_id = item.id` (fallback `params.itemId`).
   - Tính `status`:
     - Nếu `item.status` là `"failed" | "declined" | "error" | "cancelled" | "canceled" | "interrupted"` → `Failed`.
     - Hoặc nếu `item.type == "commandExecution"` và `item.exitCode` (hoặc `item.exit_code`) là số nguyên `!= 0` → `Failed`.
     - Ngược lại → `Completed`.
   - Tính `title`: dựng lại nhãn tương tự `item/started`, kèm hậu tố `" (exit {code})"` nếu `commandExecution` có `exitCode != 0`.
   - Tính `output` (`output_append = false`): lấy từ `item.aggregatedOutput` / `item.output` / `item.result` / `item.error.message` nếu không rỗng (nếu rỗng thì giữ nguyên output đã gom qua `outputDelta`).
   - `text`: rỗng `""` (không ghi đè activity của session bằng thông báo đã xong), `tool: Some(...)`.

#### 5.1.4. Module Timeline Dùng chung (`crates/core/src/streaming.rs`)

Thêm module `pub mod streaming;` trong `crates/core/src/lib.rs` chứa mô hình và reducer thuần:

```rust
pub const MAX_STREAMING_TOOL_ARGS_BYTES: usize = 16 * 1024;
pub const MAX_STREAMING_TOOL_OUTPUT_BYTES: usize = 32 * 1024;
pub const MAX_STREAMING_BLOCKS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamingToolCall {
    pub id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_upstream_id: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tool_name: String,
    pub title: String,
    #[serde(default)]
    pub status: AcpToolStatus,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub args: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub output_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum StreamingBlock {
    Thinking { id: String, text: String },
    AssistantText { id: String, text: String },
    ToolGroup { id: String, calls: Vec<StreamingToolCall> },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamingTimeline {
    pub blocks: Vec<StreamingBlock>,
    pub next_seq: u64,
}
```

**Quy tắc của `StreamingTimeline::apply_update(kind, text, tool)`:**

1. **Chuyển pha từ Tool sang Thinking / AssistantText (`finalize_prior_running_tools`):**
   - Trước khi tạo một block `Thinking` hoặc `AssistantText` mới nằm ngay sau một `ToolGroup` (tức là block cuối không cùng loại với chunk mới đến), tự động chuyển các `StreamingToolCall` đang ở trạng thái `Running` trong các `ToolGroup` trước đó sang `Completed`.
   - Lý do: nhiều agent ACP chỉ gửi `tool_call` lúc bắt đầu mà không gửi `tool_call_update(completed)` trước khi trả lời; nếu có `tool_call_update(failed)` đến sau bằng `tool_call_id`, bước upsert vẫn cập nhật lại về `Failed`.
2. **`AgentThoughtChunk`:**
   - Bỏ qua nếu `text.is_empty()`.
   - Nếu block cuối là `Thinking { text: buf, .. }` → nối `text` vào `buf`.
   - Ngược lại → gọi `finalize_prior_running_tools()` rồi đẩy `Thinking { id: "think-{seq}", text }`.
3. **`AgentMessageChunk`:**
   - Bỏ qua nếu `text.is_empty()`.
   - Nếu block cuối là `AssistantText { text: buf, .. }` → nối `text` vào `buf`.
   - Ngược lại → gọi `finalize_prior_running_tools()` rồi đẩy `AssistantText { id: "text-{seq}", text }`.
4. **`ToolActivity`:**
   - **Nhánh A — Có `tool` với `!tool.tool_call_id.is_empty()` (upsert theo ID):**
     - Duyệt ngược `blocks` tìm `StreamingToolCall` có `has_upstream_id && call.id == tool.tool_call_id`.
     - **Nếu tìm thấy:**
       - Nếu `!tool.tool_name.is_empty()` → cập nhật `call.tool_name`.
       - Nếu `!tool.title.is_empty()` và không phải bản cập nhật `output_append` thuần làm mờ tiêu đề cũ → cập nhật `call.title`.
       - Cập nhật `call.status`: luôn nhận `Completed`/`Failed`; nhận `Running` nếu hiện chưa ở trạng thái terminal (hoặc khi chưa completed/failed).
       - Nếu `!tool.args.is_empty()` → gán `call.args` (cắt đầu-giữ-đầu an toàn UTF-8 ở `MAX_STREAMING_TOOL_ARGS_BYTES`).
       - Nếu `!tool.output.is_empty()`:
         - `output_append == true`: nối vào `call.output`, nếu vượt `MAX_STREAMING_TOOL_OUTPUT_BYTES` thì giữ phần **đuôi mới nhất** theo biên UTF-8 và đặt `call.output_truncated = true`.
         - `output_append == false`: thay thế `call.output` (áp dụng cùng giới hạn đuôi `MAX_STREAMING_TOOL_OUTPUT_BYTES`).
     - **Nếu chưa tìm thấy:**
       - Khởi tạo `StreamingToolCall` mới (`has_upstream_id = true`, `title` lấy từ `tool.title`, fallback `text.trim()`, fallback `tool.tool_name`, fallback `"Tool step"`).
       - Nếu block cuối là `ToolGroup { calls, .. }` → đẩy vào `calls`; ngược lại tạo `ToolGroup { id: "tools-{seq}", calls: vec![call] }`.
   - **Nhánh B — Không có `tool_call_id` (fallback không cấu trúc):**
     - Xác định `label` từ `tool.title` (nếu có) hoặc `text.trim()`. Nếu rỗng → bỏ qua.
     - Nếu block cuối là `ToolGroup { calls, .. }`:
       - Nếu phần tử cuối là ẩn danh (`!has_upstream_id`) và `title == label` → cập nhật tại chỗ (status/args/output) để tránh lặp.
       - Ngược lại, nếu phần tử cuối là ẩn danh đang `Running` → chuyển nó sang `Completed`, rồi đẩy call ẩn danh mới (`id = "anon-{seq}"`, `has_upstream_id = false`).
     - Ngược lại → tạo `ToolGroup` mới chứa call ẩn danh này.
5. **`OtherSummary`:**
   - Không tạo block trong `blocks` (chỉ để `StreamingTurn.activity` / `ServerStreamingTurn.activity` hiển thị nhãn trạng thái phụ).
6. **Giới hạn `MAX_STREAMING_BLOCKS`:**
   - Nếu `blocks.len() >= MAX_STREAMING_BLOCKS` khi chuẩn bị đẩy block mới: nối vào block cuối nếu cùng loại, hoặc bỏ bớt block cũ nhất (hoặc gom vào cuối) để số block không vượt trần.

**Quy ước tương thích ngược `assistant_text` / `thinking_text`:**
- Bên cạnh `timeline: StreamingTimeline`, cả `StreamingTurn` (`app`) và `ServerStreamingTurn` (`server`) vẫn tiếp tục duy trì `assistant_text` và `thinking_text`/`thought_text` (nối như cũ, kèm `\n\n` giữa các đoạn cách bởi tool) để `is_in_progress_streaming_assistant_message`, `last_completed_outputs` (Workflows/Voice) và các test/client cũ không bị ảnh hưởng.

---

### 5.2. `crates/server` — Live State & WebSocket Contract

- **`crates/server/src/live.rs`:**
  - Mở rộng `ServerStreamingTurn`:
    ```rust
    #[derive(Debug, Clone, PartialEq, Eq, Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct ServerStreamingTurn {
        pub session_id: String,
        pub user_prompt: String,
        #[serde(default)]
        pub attachments: Vec<PromptAttachment>,
        pub assistant_text: String,
        pub thought_text: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        pub activity: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pub blocks: Vec<StreamingBlock>,
        #[serde(skip)]
        pub next_block_seq: u64,
        #[serde(rename = "startedAt")]
        pub started_at_ms: i64,
    }
    ```
  - Trong `LiveState::apply_acp_event` cho `AcpEvent::Update { session_id, kind, text, tool }`:
    - Cập nhật `assistant_text` / `thought_text` như cũ (thêm ngắt `\n\n` khi xen giữa `ToolActivity` cho nhất quán với GPUI).
    - Gọi `apply_streaming_update(&mut turn.blocks, &mut turn.next_block_seq, *kind, text, tool.as_ref())` cho **mọi** `kind` (kể cả `ToolActivity`!).
    - Với `ToolActivity` / `OtherSummary`: cập nhật `turn.activity` và `synth.activity` nếu `clean_session_summary(text)` không rỗng (nếu rỗng — ví dụ `item/completed` thuần — giữ nguyên activity cũ).
    - Nếu `ToolActivity` đến trước cả `AgentMessageChunk`/`AgentThoughtChunk` trên turn chưa khởi tạo tối thiểu, vẫn tạo/cập nhật qua `streaming_turn_or_minimal`.
- **Route & WebSocket (`routes.rs`, `runtime.rs`):**
  - Không đổi URL hay cấu trúc gói ngoài; `GET /api/state` và `WsServerMessage::Hello` tự động trả thêm `blocks` và `activity` trong `streamingTurns`.
  - `WsServerMessage::AcpEvent { event }` tự động serialize thêm `tool` khi có giá trị (`skip_serializing_if = "Option::is_none"`).

---

### 5.3. `crates/app` — Desktop GPUI

#### 5.3.1. State thuần (`crates/app/src/state.rs`)
- Mở rộng `StreamingTurn`:
  - Giữ các trường hiện có (`user_prompt`, `assistant_text`, `thinking_text`, `activity`, `started_at_ms`, `attachments`, `baseline_user_count`).
  - Thêm:
    ```rust
    pub blocks: Vec<StreamingBlock>,
    pub next_block_seq: u64,
    ```
- Thêm bản đồ ghi đè trạng thái đóng/mở cho UI streaming trên `AgentDeskState` (key là `(session_id, item_id)` hoặc chuỗi `"<session_id>::<item_id>"` để tránh va chạm giữa các phiên):
  - `streaming_thinking_overrides: HashMap<String, bool>`
  - `streaming_tool_group_overrides: HashMap<String, bool>`
  - `streaming_tool_step_expanded: HashSet<String>` (mặc định đóng → chỉ lưu tập các bước đang mở)
- Helper thuần có unit test:
  - `is_streaming_thinking_expanded(session_id, block_id, is_last_block) -> bool`:
    - Trả về override trong `streaming_thinking_overrides` nếu người dùng đã bấm.
    - Ngược lại trả về `is_last_block` (mở khi đang suy nghĩ ở cuối, tự thu gọn khi đã có block tiếp theo).
  - `is_streaming_tool_group_expanded(session_id, block_id) -> bool`:
    - Trả về override trong `streaming_tool_group_overrides` nếu người dùng đã bấm; mặc định `true` (mở sẵn danh sách step trong lúc stream).
  - `is_streaming_tool_step_expanded(session_id, call_id) -> bool`:
    - Mặc định `false` (đóng chi tiết args/output cho tới khi người dùng bấm).
  - Các hàm toggle tương ứng + hàm dọn sạch toàn bộ override của `session_id` khi nhận `SessionCreated`, `TurnStarted`, `TurnCompleted`, hoặc `ProcessExited`.
- Trong `apply_acp_event` cho `AcpEvent::Update { session_id, kind, text, tool }`:
  - Gọi `apply_streaming_update(&mut turn.blocks, &mut turn.next_block_seq, kind, &text, tool.as_ref())` song song với cập nhật `assistant_text`, `thinking_text`, `activity`.

#### 5.3.2. Giao diện Chat chính (`crates/app/src/chat_view.rs`) & Handler (`crates/app/src/view.rs`)

- **Cấu trúc `render_streaming_turn`:**
  1. Giữ nguyên phần `user_bubble` (optimistic user message, tự ẩn khi đã persist).
  2. Header `Assistant` + chấm/pill `Running` + `status_spinner` nhỏ (12px) và nhãn phụ `turn.activity` gọn (chỉ hiển thị khi không có tool call nào đang `Running` trong `turn.blocks`, tránh lặp thông tin).
  3. **Duyệt tuần tự `turn.blocks.iter().enumerate()`** (tất cả nằm trong cột `w_full().min_w(px(0.0)).flex().flex_col().gap(px(8.0))`):
     - **`StreamingBlock::Thinking { id, text }`:**
       - `is_last = idx + 1 == turn.blocks.len()`.
       - `expanded = self.state.is_streaming_thinking_expanded(sid, id, is_last)`.
       - Phong cách đồng nhất với `render_message_thinking`: nền `p.bg_deep`, viền `p.border_hairline`, bo góc `7px`, header bấm được với `ChevronDown`/`ChevronRight`.
       - Nhãn header:
         - Khi `is_last && expanded`: `"Thinking..."` (kèm `status_spinner` nhỏ `11px`).
         - Khi `!is_last && expanded`: `"Thinking"`.
         - Khi `!expanded`: `"Thinking — {preview}"` (cắt tối đa `THINKING_PREVIEW_MAX_CHARS`).
       - Nội dung khi `expanded`: khung cuộn dọc `max_h(px(180.0))` (`overflow_y_scroll`), `text_size(12.0)`, `line_height(18.0)`, `text_color(p.text_secondary)`.
     - **`StreamingBlock::ToolGroup { id, calls }`:**
       - `expanded = self.state.is_streaming_tool_group_expanded(sid, id)`.
       - Tính `running_count`, `failed_count`, `total = calls.len()`, và tóm tắt badge đếm theo `tool_name` (tối đa 4 badge, giống `tool_group_summary_badges`).
       - Khung card đồng nhất với `render_tool_group_row`: `rounded(8.0)`, `border_1`, `border_color(p.border_hairline)`, `bg(p.bg_card)`.
       - Header bấm được để đóng/mở nhóm:
         - Chevron (`ChevronDown` / `ChevronRight`).
         - Icon: `status_spinner` nếu `running_count > 0`, `IconName::AlertTriangle` (`p.status_negative_ink`) nếu `running_count == 0 && failed_count > 0`, ngược lại `IconName::Terminal` (`p.link_ink`).
         - Nhãn:
           - `running_count > 0`: `"Running tools ({done}/{total})"` (hoặc `"Running {total} tool..."` nếu `total == 1`).
           - `running_count == 0`: `"Ran {total} tool step(s)"`.
         - Bên phải: các badge đếm tên tool.
       - Danh sách step khi `expanded`:
         - Với mỗi `call` trong `calls`:
           - Icon trạng thái 12px bên trái:
             - `Running` → `status_spinner(id, StatusSpinnerTone::Running, px(12.0), p)`
             - `Completed` → `icon(IconName::CheckCircle, p.status_positive_ink, px(12.0))`
             - `Failed` → `icon(IconName::XCircle, p.status_negative_ink, px(12.0))`
           - Nhãn 1 dòng monospace (`Menlo`, `11.5px`, `min_w(0)`, `truncate()`): `truncate_with_ellipsis(&call.title, TOOL_LABEL_MAX_CHARS)`.
           - Có chi tiết (`has_detail = !call.args.is_empty() || !call.output.is_empty()`):
             - Nếu `has_detail`: dòng step bấm được, có chevron bên phải, bấm gọi `handle_toggle_streaming_tool_step(sid, call.id)`.
             - Khi `step_expanded`: hiện khung chi tiết `bg(p.bg_raised)`, `border_1`, `rounded(5.0)` chứa:
               - Mục `Arguments` (nếu `!call.args.is_empty()`): `Menlo`, `11px`, `max_h(px(140.0))`, cuộn dọc.
               - Mục `Output` (nếu `!call.output.is_empty()`): `Menlo`, `11px`, `max_h(px(220.0))`, cuộn dọc, kèm dòng chú thích mờ `"Showing latest output (truncated)"` nếu `call.output_truncated`.
     - **`StreamingBlock::AssistantText { id, text }`:**
       - Render qua `render_markdown(text, &format!("stream-md-{id}"), p, p.text_primary)`.
  4. **Trạng thái rỗng ban đầu (`turn.blocks.is_empty()`):**
     - Hiển thị dòng mờ `"Thinking..."` (kèm `turn.activity` nếu có).
- **Cập nhật `crates/app/src/view.rs`:**
  - Thêm 3 handler click (`handle_toggle_streaming_thinking`, `handle_toggle_streaming_tool_group`, `handle_toggle_streaming_tool_step`) cập nhật state thuần rồi gọi `flush_streaming_tail_now(cx)` (chỉ splice dòng `ChatRow::StreamingTurn` cuối cùng, không reset scroll).
- **Secondary Split Pane (`crates/app/src/desktop_ux_view.rs`):**
  - Nâng cấp khối streaming trong `render_secondary_session_split_pane` để duyệt `turn.blocks` theo dạng rút gọn (chỉ đọc, không cần drawer mở rộng phức tạp):
    - `Thinking`: 1 dòng mờ `"Thinking — ..."` (hoặc mở ngắn nếu là block cuối).
    - `ToolGroup`: danh sách gọn từng step với icon trạng thái (`spinner` / `CheckCircle` / `XCircle`) + `title` cắt ngắn 1 dòng.
    - `AssistantText`: `render_markdown(...)`.

---

### 5.4. `web/` — Mobile PWA (và rebuild `web/dist/`)

#### 5.4.1. Types (`web/src/types.ts`)
- Bổ sung:
  - `export type AcpToolStatus = "running" | "completed" | "failed";`
  - `export interface AcpToolUpdate { toolCallId?: string; toolName?: string; title?: string; status?: AcpToolStatus; args?: string; output?: string; outputAppend?: boolean; }`
  - `export interface StreamingToolCall { id: string; hasUpstreamId?: boolean; toolName?: string; title: string; status: AcpToolStatus; args?: string; output?: string; outputTruncated?: boolean; }`
  - `export type StreamingBlock = { kind: "thinking"; id: string; text: string } | { kind: "assistantText"; id: string; text: string } | { kind: "toolGroup"; id: string; calls: StreamingToolCall[] };`
- Mở rộng `ServerStreamingTurn`: thêm `activity?: string;` và `blocks?: StreamingBlock[];`.
- Mở rộng `AcpEvent` nhánh `kind: "update"`: thêm `tool?: AcpToolUpdate;` trong `data`.

#### 5.4.2. Pure Reducer (`web/src/lib/streamingTurn.ts`)
- Cài đặt `applyStreamingUpdateToTurn(turn: ServerStreamingTurn, update: { kind: AcpUpdateKind; text: string; tool?: AcpToolUpdate }): ServerStreamingTurn` theo đúng 100% quy tắc ở Mục 5.1.4 (kèm hằng số `MAX_STREAMING_TOOL_ARGS_CHARS` / `MAX_STREAMING_TOOL_OUTPUT_CHARS` / `MAX_STREAMING_BLOCKS`).
- Cài đặt helper `resolveStreamingBlocks(turn: ServerStreamingTurn): StreamingBlock[]`: nếu `turn.blocks` có phần tử thì dùng trực tiếp; nếu vắng mặt (snapshot cũ) thì tự dựng fallback từ `thoughtText` / `assistantText` để đảm bảo không bao giờ trắng màn hình.
- Cập nhật `web/src/App.tsx`: nhánh `case "update"` dùng `applyStreamingUpdateToTurn` cho **tất cả** các `AcpUpdateKind` (thay vì chỉ `agentMessageChunk | agentThoughtChunk` như trước).

#### 5.4.3. Component hiển thị (`web/src/components/StreamingTurnView.tsx`, `SessionDetail.tsx`, `styles.css`)
- Tạo component `StreamingTurnView`:
  - Nhận `turn: ServerStreamingTurn`, tự giữ state override cục bộ theo `turn.sessionId + turn.startedAt` (`thinkingOverrides`, `groupOverrides`, `stepExpanded`) và reset khi đổi phiên hoặc bắt đầu lượt mới.
  - Render tuần tự `resolveStreamingBlocks(turn)`:
    - `thinking`: tự mở khi `isLast`, tự thu gọn về 1 dòng preview khi có block mới phía sau; bấm tiêu đề để ghi đè đóng/mở.
    - `toolGroup`: mở sẵn danh sách từng bước; mỗi bước có `<StatusSpinner size="sm" status="running" />` khi `running`, icon check xanh khi `completed`, icon lỗi đỏ khi `failed`, nhãn 1 dòng gọn; bấm vào bước có `args`/`output` để mở ngăn chi tiết (đóng mặc định).
    - `assistantText`: `<MarkdownContent content={block.text} />`.
  - Khi `blocks` rỗng: hiện `"Agent đang suy nghĩ..."` (hoặc `turn.activity` nếu có).
- Cập nhật `SessionDetail.tsx`:
  - Thay khối render `streamingTurn` cũ bằng `<StreamingTurnView turn={streamingTurn} />`.
  - Cập nhật `watchKey` của `ScrollToBottomButton` và hiệu ứng auto-scroll theo độ dài/số lượng `blocks` (bao gồm cả khi có tool call mới hoặc output mới) để điện thoại tự cuộn mượt theo diễn biến streaming khi người dùng đang ở đáy.
- Cập nhật `web/src/styles.css` (dùng CSS custom properties sẵn có để đẹp trên cả Light & Dark theme) và chạy `npm run build` cập nhật `web/dist/`.

---

## 6. Chiến lược Kiểm thử & Xác minh (Testing Strategy)

Thực hiện nghiêm túc quy trình TDD (**RED → GREEN → REFACTOR**) cho từng lớp:

1. **`crates/core` unit tests:**
   - `acp/wire.rs`: parse `tool_call` / `tool_call_update` với đầy đủ `toolCallId`, `title`, `kind`/`toolName`, `status` (`pending`, `in_progress`, `completed`, `failed`), `rawInput`, `rawOutput`, `content` dạng text / nested / diff, và bản cập nhật thuần trạng thái không có `title`.
   - `codex/convert.rs`: parse `item/started` (cả 5 loại item), `item/commandExecution/outputDelta` & `item/fileChange/outputDelta` kèm `itemId`, `item/completed` (thành công, lỗi do `status="failed"`, lỗi do `exitCode != 0`, bỏ qua `agentMessage`/`reasoning`).
   - `streaming.rs`: chuỗi xen kẽ `Thinking → AssistantText → ToolGroup (nhiều tool song song + upsert status + append outputDelta) → Thinking → AssistantText`; tự hoàn tất tool cũ khi chuyển sang text/thinking mới; late `Failed` update vẫn ghi đè lại đúng tool; fallback tool không có `tool_call_id` (khử trùng lặp + không để nhiều spinner treo); cắt đuôi UTF-8 an toàn (kể cả tiếng Việt có dấu / emoji) khi vượt `MAX_STREAMING_TOOL_OUTPUT_BYTES`; giới hạn `MAX_STREAMING_BLOCKS`.
2. **`crates/server` unit tests:**
   - `live.rs`: `LiveState::apply_acp_event` dựng đúng `ServerStreamingTurn.blocks` khi nhận chuỗi sự kiện hỗn hợp và trả ra đúng JSON `camelCase` trong `WsServerMessage::Hello` / `GET /api/state`.
3. **`crates/app` unit tests:**
   - `state.rs`: kiểm tra `StreamingTurn.blocks` cập nhật theo `AcpEvent::Update`, kiểm tra quy tắc tự thu gọn Thinking khi có block sau + manual override không bị ghi đè bởi chunk tiếp theo, ToolGroup mở mặc định + step detail đóng mặc định, và dọn sạch override khi `TurnCompleted` / `TurnStarted`.
4. **`web/` unit tests (Vitest) & production build:**
   - `web/tests/streamingTurn.test.ts`: kiểm tra `applyStreamingUpdateToTurn` và `resolveStreamingBlocks` khớp đúng hành vi với `crates/core/src/streaming.rs`.
   - `npm test` và `npm run build` thành công, cập nhật `web/dist/`.
5. **Cổng kiểm tra bắt buộc cuối cùng (`AGENTS.md`):**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `cargo build --bin agent-desk`

---

## 7. Phần để người triển khai tự quyết định (Left to the Builder)

- Tên CSS class cụ thể trong `web/src/styles.css` và chi tiết padding/radius nhỏ miễn nhất quán với theme tokens (`ThemeTokens` trên GPUI và CSS variables trên PWA).
- Cấu trúc tách hàm helper nội bộ trong `crates/core/src/streaming.rs`, `crates/app/src/chat_view.rs` và `web/src/components/StreamingTurnView.tsx`.
- Chi tiết định dạng tóm tắt cho ACP content block kiểu `diff` (miễn ngắn gọn, đọc rõ đường dẫn file và không tràn bộ đệm).
