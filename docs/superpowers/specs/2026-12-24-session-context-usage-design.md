# Thiết kế: Đo và hiển thị dung lượng context theo từng session (`SessionContextUsage`)

- **Ngày:** 2026-12-24
- **Trạng thái:** Chờ duyệt
- **Hướng đã chọn:** **Hướng A — Hybrid** (ưu tiên usage thật từ từng agent, thiếu thì fallback ước lượng cục bộ từ `ChatMessage`)

---

## 1. Mục đích & Bối cảnh

Người dùng muốn theo dõi dung lượng context hiện tại của từng session để biết mức tiêu thụ thực tế khi làm việc với nhiều coding agent (Antigravity, OpenCode, Codex, Cline, Cursor/Grok Build, Devin).

Hiện tại trong repo `agent-desk-with-rust`:
- [models.rs](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/crates/core/src/models.rs): `Session` và `ChatMessage` chưa có trường token usage hay context window.
- [coding_agent_quota.rs](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/crates/core/src/coding_agent_quota.rs): mới có probe **tổng hợp** (quota bucket của Antigravity/Codex, stats 30 ngày của OpenCode, lịch sử 30 ngày của Cline cộng dồn rồi bỏ chi tiết từng session).
- [convert.rs](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/crates/core/src/codex/convert.rs) và [wire.rs](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/crates/core/src/acp/wire.rs): chưa parse token usage từ notification/response.
- Dữ liệu text chuẩn hóa của từng session đã có đầy đủ trong `ChatMessage` (`content`, `thinking`, `tool_name`, `tool_args`, `attachments`, `role`, `model`, `is_branch_context`).

---

## 2. Mục tiêu, Non-goals & Anti-goals

### Mục tiêu
- Một mô hình dữ liệu chung `SessionContextUsage` trong `agent-desk-core` biểu diễn rõ **nguồn số liệu** (`exact` vs `estimated`).
- Mọi session đều có thể hiển thị được mức dùng context ngay ở **Pha 1** (nhờ bộ ước lượng cục bộ từ `ChatMessage`).
- Ở **Pha 2**, các agent có API/dữ liệu usage thật theo session (bắt đầu từ Cline và Codex, mở rộng cho OpenCode/Antigravity khi xác minh được schema) sẽ tự động ghi đè bằng số liệu `exact`.
- Hiển thị gọn, dễ đọc ngay trên Desktop (pill nhỏ + chi tiết breakdown) và có dữ liệu sẵn qua API `agent-desk-server` cho Web PWA.

### Non-goals
- Không thay thế `CodingAgentQuota` (quota bucket 5h/tuần và stats 30 ngày ở màn hình Quota hiện tại).
- Không kéo dependency tokenizer nặng (như `tiktoken-rs`) hoặc gọi network/API ngoài để đếm token ở Pha 1.
- Không sửa mã nguồn hoặc dữ liệu của các CLI agent hay repo tham chiếu `../agent-manager`.

### Anti-goals
- **Không trộn lẫn âm thầm số ước lượng với số thật:** UI và JSON API bắt buộc phân biệt rõ `estimated` (hiển thị tiền tố `~`) và `exact`.
- **Không để việc probe usage làm chậm luồng chat hoặc làm treo UI:** mọi tính toán ước lượng chạy thuần trên bộ nhớ; mọi probe CLI/RPC (Pha 2) phải có timeout giới hạn.

---

## 3. Các hướng đã cân nhắc

| Hướng | Mô tả | Đánh đổi | Kết luận |
|---|---|---|---|
| **A. Hybrid** | Struct chung `SessionContextUsage` có `source = exact \| estimated`; ưu tiên dữ liệu thật từ từng backend, thiếu thì fallback ước lượng từ `ChatMessage`. | Sạch, bền vững, đáp ứng cả yêu cầu chính xác nhất có thể lẫn có số dùng ngay cho mọi agent. Cần thêm adapter cho từng nguồn ở Pha 2. | **Đã chọn** |
| **B. Chỉ ước lượng cục bộ** | Chỉ đếm token gần đúng từ `ChatMessage`. | Triển khai nhanh nhất, đồng nhất mọi agent; nhưng không tận dụng được usage thật mà Cline/Codex cung cấp, sai số cao hơn (±15–30%). | Loại |
| **C. Chỉ usage thật** | Chỉ hiện số cho backend nào trả usage per-session; còn lại để `N/A`. | Chính xác 100%, nhưng bỏ trống Antigravity và các agent chưa mở API per-session. | Loại |

---

## 4. Thiết kế chi tiết

Tuân thủ ranh giới dependency trong `AGENTS.md`: logic domain, estimator và parser đặt hoàn toàn trong `crates/core`; không kéo `gpui` hay HTTP framework vào `core`.

### 4.1. Schema chung trong `crates/core` (đề xuất file mới `crates/core/src/context_usage.rs`)

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextUsageSource {
    /// Số liệu thật nhận trực tiếp từ agent backend / CLI / RPC.
    Exact,
    /// Số liệu ước lượng cục bộ từ lịch sử `ChatMessage`.
    Estimated,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionContextUsage {
    pub source: ContextUsageSource, // default: Estimated
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_read_tokens: u64,
    /// Tổng token đang được tính vào context hiển thị (ưu tiên giá trị thật từ backend nếu có).
    pub total_tokens: u64,
    /// Giới hạn context window của model hiện tại nếu biết.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window_limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}
```

Gắn thêm trường tùy chọn `pub context_usage: Option<SessionContextUsage>` (với `#[serde(default, skip_serializing_if = "Option::is_none")]`) trên `Session` hoặc trả kèm ở API detail session — ưu tiên trả gọn trên `Session` / state của view để không làm gãy tương thích JSON cũ.

### 4.2. Pha 1 — Bộ ước lượng cục bộ thuần & hiển thị Desktop

- **Ước lượng token thuần (`estimate_session_context_usage(messages: &[ChatMessage], model: &str)`):**
  - Không thêm crate mới.
  - Tính trên `content`, `thinking`, `tool_name`, `tool_args`, và metadata/tên file `attachments` (ảnh tính chi phí ước lượng cố định nhẹ hoặc ghi chú riêng thay vì encode base64).
  - Bỏ qua/chống đếm trùng phù hợp với `is_branch_context` nếu cần.
  - Quy tắc heuristic đơn giản, xác định (deterministic) — ví dụ: phân biệt sơ bộ ký tự ASCII (~4 chars/token) vs ký tự Unicode/CJK/tiếng Việt có dấu (~2–3 chars/token) để giảm sai số cho prompt tiếng Việt và code.
  - Cộng dồn bằng phép toán an toàn (`saturating_add`).
  - `input_tokens` gồm message từ `user`/`system`/`tool`; `output_tokens` gồm `assistant` `content`; `reasoning_tokens` gồm `thinking`; `total_tokens = input + output + reasoning`.
  - Gắn `source = ContextUsageSource::Estimated`.
- **Tra cứu `context_window_limit` theo model *(quyết định của tôi — có thể chỉnh bảng sau)*:**
  - Hàm thuần `lookup_model_context_window(model: &str) -> Option<u64>` với các pattern phổ biến (vd. Claude 200k, Gemini 1M, GPT-5/o-series/Codex 200k–400k, v.v.). Model chưa rõ trả `None` và UI chỉ hiển thị số token (không hiện `%` giả).
- **Format hiển thị *(quyết định của tôi)*:**
  - Dùng `k` / `M` gọn (vd. `42.1k`, `~42.1k / 200k`, `~18.4k`).
  - Đặt một pill nhỏ ở **top bar / session header** trên Desktop (`crates/app/src/top_bar.rs` hoặc khu vực header của `chat_view.rs`). Hover/tooltip hoặc click mở popover xem chi tiết: `Input`, `Output`, `Reasoning`, `Cache read`, `Source: Exact / Estimated`.
- **Server API:** đảm bảo trường `contextUsage` (camelCase) đi qua serialization sẵn có của `agent-desk-server` để Web PWA tái sử dụng sau.

### 4.3. Pha 2 — Nối usage thật từ từng backend

Thực hiện từng agent độc lập theo thứ tự khả thi đã xác minh khi khảo sát:

1. **Cline:** tái sử dụng/tách parser `cline history --json --limit 100` trong `coding_agent_quota.rs` để trả thêm map/list usage **theo từng record/session** (`inputTokens`, `outputTokens`, `cacheReadTokens`, `totalCost`) thay vì chỉ cộng dồn 30 ngày.
2. **Codex:** dùng `codex app-server generate-json-schema` ngoài sandbox để xác minh chính xác tên notification & field usage thật (vd. `thread/tokenUsage/updated` nếu tồn tại trên `codex-cli 0.177.0`), sau đó parse trong `crates/core/src/codex/convert.rs` và phát event cập nhật `SessionContextUsage` (`source = Exact`) vào `agent_store.rs`.
3. **OpenCode & Antigravity:** kiểm tra thêm payload thực tế của OpenCode ACP/DB/CLI và Antigravity LS (`GetCascadeTrajectory*`) / ACP `session/update`. Nếu backend nào trả token thật thì gắn parser; nếu không thì giữ fallback `Estimated` của Pha 1.

---

## 5. Ràng buộc & Kiểm thử

- **TDD bắt buộc** cho từng phần:
  - Unit test cho `estimate_session_context_usage` (chuỗi rỗng, ASCII/code, tiếng Việt Unicode, message có `thinking`, `tool_args`, `attachments`, branch context).
  - Unit test cho `lookup_model_context_window` và hàm format badge (`Exact` không có `~`, `Estimated` có `~`, ẩn `%` khi `context_window_limit` là `None`).
  - Pha 2: unit test parse payload JSON thật đã ẩn thông tin nhạy cảm cho Cline/Codex.
- **Cổng kiểm tra trước khi hoàn tất mỗi pha:**
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  cargo build --bin agent-desk
  ```

---

## 6. Quyết định đã mặc định (để người dùng kiểm tra)

- **Vị trí UI:** Pill nhỏ trên top bar / header của session đang mở trên Desktop, kèm tooltip/chi tiết breakdown.
- **Bộ ước lượng Pha 1:** Heuristic zero-dependency (có tách ASCII vs Unicode/tiếng Việt) thay vì kéo `tiktoken-rs`.
- **Giới hạn context window:** Dùng bảng tra nhẹ theo tên model; model chưa biết thì chỉ hiện tổng token, không bịa `%`.
- **Thứ tự triển khai:** Làm gọn **Pha 1** (core model + estimator + Desktop pill + API) trước để mọi session đều có số dùng ngay, rồi nối **Pha 2** (Cline → Codex → khảo sát thêm OpenCode/Antigravity).
