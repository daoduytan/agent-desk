# Message Rendering Go Parity (GPUI + Web PWA)

## 1. Bối cảnh & Mục tiêu

Đối chiếu giữa bản Go tham chiếu (`../agent-manager/web/src/components/chat/MessageBubble.tsx`, `MarkdownContent.tsx`) và bản Rust (`crates/app`, `web/`) cho thấy phần render nội dung tin nhắn còn thiếu 6 hạng mục so với bản Go:

1. **Skill badge (`/skill`, `$skill`)** trong tin nhắn user (cả GPUI và Web PWA).
2. **Coding agent mention badge (`@agy`, `@opencode`, `@codex`, `@cline`, `@grok`, `@cursor`, `@devin`, ...)** trong tin nhắn user (cả GPUI và Web PWA).
3. **Icon Coding Agent + short model label** ở header tin nhắn assistant và streaming turn (GPUI & Web PWA).
4. **Danh sách câu hỏi (`MessageQuestionsList`)** với số thứ tự, `Multi-select`, và nhãn `Recommended` cho tin nhắn assistant thuộc `ask_question` / `user_question` hoặc mảng JSON câu hỏi (GPUI & Web PWA).
5. **Nút Copy trên `Table` và `Blockquote`** (GFM markdown cho table, plain text sạch cho blockquote) kèm trạng thái phản hồi `"Copied"` (GPUI & Web PWA).
6. **File link inline trong markdown** ở GPUI (hiển thị nút bấm mở file ngay trong dòng văn bản thay vì chỉ tách xuống chip cuối đoạn).

Mục tiêu: đạt parity đầy đủ cho cả ứng dụng desktop GPUI (`crates/app`) và giao diện Web PWA (`web/`), giữ nguyên tính năng drag-to-select trên GPUI và không vi phạm ranh giới phụ thuộc giữa `core`, `server`, `app`.

## 2. Thiết kế kiến trúc

### 2.1. `crates/core` (`agent-desk-core`)

- **`crates/core/src/questions.rs`**:
  - Thêm `extract_questions_from_message(msg: &ChatMessage) -> Vec<AskQuestionItem>`:
    - Chỉ áp dụng cho `msg.role.eq_ignore_ascii_case("assistant")`.
    - Nếu `is_ask_tool(&msg.tool_name)` và `parse_ask_question_items_from_json(&msg.tool_args)` không rỗng → trả về danh sách đó.
    - Ngược lại nếu `msg.content.trim()` bắt đầu bằng `[` và kết thúc bằng `]` và `parse_ask_question_items_from_json(trimmed)` không rỗng → trả về danh sách đó.
    - Trả về `Vec::new()` trong các trường hợp còn lại.
- **`crates/core/src/model_catalog.rs`**:
  - Thêm `format_model_short_label(model_id: &str, models: &[AgentModelInfo]) -> String`:
    - Tra cứu `model_id.trim()` trong `models`; nếu tìm thấy và `name` không rỗng, bỏ tiền tố `<provider>/` nếu khớp `provider`, trả về `name`.
    - Nếu không tìm thấy trong catalog: cắt phần sau dấu `/` đầu tiên (nếu có và không ở đầu/cuối), ví dụ `openai/gpt-5.2` → `gpt-5.2`; ngược lại giữ nguyên `clean_id`.

### 2.2. `crates/app` (GPUI Desktop)

- **`crates/app/src/markdown.rs`**:
  - Thêm `MarkdownRenderOptions { highlight_skills: bool, highlight_agent_mentions: bool }`.
  - Mở rộng `InlineNode`:
    - `SkillToken { prefix: char, name: String, raw: String }`
    - `AgentMention { agent_type: AgentType, raw: String }`
  - Thêm hàm pure parsing:
    - `find_skill_tokens_in_text(text: &str, allow_leading_slash: bool) -> Vec<SkillTextSpan>`:
      - `/skill-name` ở đầu block hoặc ngay sau `\n` (cho phép spaces/tabs đầu dòng), `[a-zA-Z][a-zA-Z0-9_:-]*`, kết thúc bằng EOF hoặc whitespace.
      - `$skill-name` ở đầu dòng hoặc giữa dòng với preceding boundary `^|[\s(\[{"']` và trailing boundary `$|[\s.,!?;:)\]}"']`.
    - `find_agent_mentions_in_text(text: &str) -> Vec<AgentMentionTextSpan>`:
      - Khớp toàn bộ built-in aliases từ `prompt_mention_bars::BUILTIN_MENTION_SPECS` (dài nhất trước, case-insensitive) với preceding/trailing boundary tránh email/identifier.
    - `apply_inline_highlights(nodes, options, at_block_start)`: chỉ biến đổi `InlineNode::Text` và các node format lồng nhau (`Bold`, `Italic`, `Strike`), bỏ qua `InlineNode::Code` và `InlineNode::Link`.
  - Thêm hàm pure serialization cho copy block:
    - `serialize_table_markdown(headers, rows) -> String` (chuẩn GFM, escape `|`).
    - `serialize_blockquote_text(blocks) -> String` (plain text giữ xuống dòng hợp lý).
  - Cập nhật `render_inlines`:
    - Khi block không chứa inline widget (`SkillToken`, `AgentMention`, hay `FileLink` có `file_link_ctx`) → giữ nguyên 1 `StyledText` + `SelectableText`.
    - Khi block có inline widget → chia theo từng dòng (`\n`) và kết hợp text runs (`SelectableText` theo sub-block id) với:
      - **Skill pill**: icon `IconName::Command` + `raw`, tông `accent_amber_*`, bo tròn `999px`, monospace.
      - **Agent mention pill**: `agent_logo(&agent_type, p.link_ink, px(12.0))` + `raw`, tông `link_ink`, bo tròn `999px`.
      - **Inline file link button**: nút inline ngay vị trí link với icon `Book` / `Code` + label, bấm mở file/line tương ứng trong split panel; không lặp lại trong `render_link_chips` (chỉ giữ chip cho external HTTP links).
  - Cập nhật `render_block`:
    - `CodeBlock`: nút Copy có feedback `"Copied"` qua `copied_feedback_key` khi có `view_entity`.
    - `Table`: thêm thanh toolbar gọn phía trên bảng với nút `Copy` / `Copied` gọi `serialize_table_markdown`.
    - `Blockquote`: thêm nút `Copy` / `Copied` gọn ở đầu blockquote gọi `serialize_blockquote_text`.
- **`crates/app/src/chat_view.rs`**:
  - **User messages** (`render_message_item` và `render_streaming_turn`): bật `MarkdownRenderOptions { highlight_skills: true, highlight_agent_mentions: true }`.
  - **Assistant header** (`render_message_item` và `render_streaming_turn`):
    - Xác định `resolved_agent = msg.agent_type.or(active_session.agent_type)`.
    - Hiển thị `agent_logo(&resolved_agent, p.text_secondary, px(13.0))` cùng `format_model_short_label(&msg.model, catalog.models_for(&resolved_agent))` (fallback về `resolved_agent.display_name()` nếu chưa có model; vẫn giữ badge agent nổi bật khi `is_multi_agent` hoặc khác session agent).
  - **`MessageQuestionsList`**:
    - Trong `render_message_item`, gọi `extract_questions_from_message(msg)`.
    - Khi không rỗng: render danh sách câu hỏi có số thứ tự (`Question N` khi >1 câu), pill `Multi-select`, danh sách option với `split_recommended_option` + badge `Recommended`.

### 2.3. `web/` (React PWA)

- **`web/src/lib/markdown.ts`**:
  - Mở rộng `InlineNode` thêm `skill_token` và `agent_mention`.
  - Thêm `findSkillTokensInText`, `findAgentMentionsInText`, `parseMarkdownBlocks(input, options)`, `serializeTableMarkdown`, `serializeBlockquoteText`.
- **`web/src/lib/questions.ts`**:
  - Thêm `extractQuestionsFromMessage(msg: ChatMessage): AskQuestionItem[] | null`.
- **`web/src/lib/agents.ts`**:
  - Thêm `formatModelShortLabel(modelId, models)`.
- **`web/src/components/MarkdownContent.tsx`**:
  - Hỗ trợ `preserveLineBreaks`, `highlightSkills`, `highlightAgentMentions`.
  - Render `.md-skill-badge`, `.md-agent-mention` (dùng `CodingAgentIcon`), `TableBlock` & `BlockquoteBlock` có nút `Copy`/`Copied`.
- **`web/src/components/MessageQuestionsList.tsx`** (hoặc trong `SessionDetail.tsx` / component riêng dùng chung cho `SessionDetail.tsx` và `SubagentDetail.tsx`):
  - Render danh sách câu hỏi chuẩn Go.
- **`web/src/components/SessionDetail.tsx`, `SubagentDetail.tsx`, `StreamingTurnView.tsx`**:
  - User message + streaming user prompt dùng `<MarkdownContent preserveLineBreaks highlightSkills highlightAgentMentions onOpenFileLink={...} />`.
  - Assistant message dùng `<MessageQuestionsList>` khi `extractQuestionsFromMessage(msg)` có kết quả.
  - Header assistant hiển thị `<CodingAgentIcon>` + `formatModelShortLabel(...)`.
- **`web/src/styles.css`**:
  - Thêm đầy đủ style cho `.md-skill-badge`, `.md-agent-mention`, `.md-table-block`, `.md-blockquote-block`, `.md-block-copy-btn`, `.msg-questions-list`, `.msg-question-item`, `.msg-question-num`, `.msg-question-options`, `.option-rec-badge`, `.perm-multi-pill`, `.msg-assistant-header`.

## 3. Kiểm thử & Cổng xác minh

- TDD unit tests (RED → GREEN):
  - `crates/core/src/questions.rs`: `extract_questions_from_message` (tool args, JSON array content, non-assistant ignored, malformed ignored).
  - `crates/core/src/model_catalog.rs`: `format_model_short_label` (catalog match, provider strip, fallback slash strip, plain id).
  - `crates/app/src/markdown.rs`: `find_skill_tokens_in_text`, `find_agent_mentions_in_text`, inline highlighting skipping code/links, `serialize_table_markdown`, `serialize_blockquote_text`, inline file link extraction.
  - `web/tests/markdown.test.ts` & test cho `extractQuestionsFromMessage` / `formatModelShortLabel`.
- Build & Verification gates:
  - `cd web && npm run typecheck && node --test --experimental-strip-types tests/markdown.test.ts tests/agents.test.ts && npm run build`
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --bin agent-desk`
