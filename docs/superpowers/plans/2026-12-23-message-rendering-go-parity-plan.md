# Implementation Plan: Message Rendering Go Parity

Spec: [2026-12-23-message-rendering-go-parity-design.md](../specs/2026-12-23-message-rendering-go-parity-design.md)

## Tasks

1. **Core helpers (`crates/core`) — TDD**
   - Viết unit test RED rồi triển khai `extract_questions_from_message` trong `crates/core/src/questions.rs`.
   - Viết unit test RED rồi triển khai `format_model_short_label` trong `crates/core/src/model_catalog.rs`.
   - Chạy `cargo test -p agent-desk-core`.

2. **GPUI Markdown engine (`crates/app/src/markdown.rs`) — TDD**
   - Viết unit test RED cho:
     - `find_skill_tokens_in_text` (`/skill` đầu dòng, `$skill` inline, bỏ qua path `/Users/foo` và code span/block).
     - `find_agent_mentions_in_text` (`@agy`, `@opencode`, `@codex`, `@cline`, `@grok`, `@devin`, bỏ qua email và code span).
     - `parse_markdown_with_options` tích hợp `SkillToken` & `AgentMention` trong `InlineNode` mà không ảnh hưởng `Code`/`Link`.
     - `serialize_table_markdown` & `serialize_blockquote_text`.
   - Triển khai parser, `MarkdownRenderOptions`, inline pill renderer (`SkillToken`, `AgentMention`, inline `FileLink`), nút Copy + feedback `"Copied"` cho `CodeBlock`, `Table`, `Blockquote`.
   - Chạy `cargo test -p agent-desk-app markdown::tests`.

3. **GPUI Chat View (`crates/app/src/chat_view.rs`) — TDD**
   - Cập nhật `render_message_item` & `render_streaming_turn`:
     - Truyền `MarkdownRenderOptions { highlight_skills: true, highlight_agent_mentions: true }` cho tin nhắn user & streaming user bubble.
     - Truyền `copied_feedback_key` / `view_entity` cho markdown block copy feedback.
     - Header assistant hiện `agent_logo(...)` + `format_model_short_label(...)` (kèm tên agent khi không có model hoặc multi-agent).
     - Khi `extract_questions_from_message(msg)` không rỗng, hiển thị `render_message_questions_list(...)` với `Question N`, `Multi-select`, `Recommended`.
   - Thêm unit test cho logic quyết định render `MessageQuestionsList` và label header.

4. **Web PWA (`web/`) — TDD**
   - Thêm unit test RED trong `web/tests/markdown.test.ts` và `web/tests/agents.test.ts` (và test `extractQuestionsFromMessage`).
   - Triển khai `web/src/lib/markdown.ts`, `web/src/lib/questions.ts`, `web/src/lib/agents.ts`.
   - Tạo `web/src/components/MessageQuestionsList.tsx`, cập nhật `MarkdownContent.tsx`, `SessionDetail.tsx`, `SubagentDetail.tsx`, `StreamingTurnView.tsx`, `styles.css`.
   - Chạy `npm run typecheck`, `node --test`, và `npm run build` để cập nhật `web/dist/`.

5. **Full Verification Gates**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `cargo build --bin agent-desk`
