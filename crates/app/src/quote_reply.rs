use std::collections::HashMap;

use agent_desk_core::models::ChatMessage;
use serde::{Deserialize, Serialize};

/// Maximum character count kept inside a quoted selection.
pub const MAX_QUOTED_SELECTION_LENGTH: usize = 4000;

/// Quoted text excerpt attached to the next prompt sent in a session or draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotedSelection {
    pub text: String,
    pub author: Option<String>,
    pub source_session_id: Option<String>,
    pub source_message_id: Option<String>,
}

/// Normalizes CRLF/CR line endings, trims whitespace, and truncates safely on
/// UTF-8 character boundaries to [`MAX_QUOTED_SELECTION_LENGTH`] characters.
pub fn normalize_selected_quote_text(raw: &str) -> String {
    let cleaned = raw.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut char_indices = trimmed.char_indices();
    if let Some((byte_idx, _)) = char_indices.nth(MAX_QUOTED_SELECTION_LENGTH) {
        let prefix = trimmed[..byte_idx].trim_end();
        format!("{prefix}...")
    } else {
        trimmed.to_string()
    }
}

/// Formats a quoted selection as standard Markdown blockquote lines.
pub fn format_quote_markdown(quote: &QuotedSelection) -> String {
    let normalized = normalize_selected_quote_text(&quote.text);
    if normalized.is_empty() {
        return String::new();
    }
    normalized
        .split('\n')
        .map(|line| {
            if line.is_empty() {
                ">".to_string()
            } else {
                format!("> {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Detects a leading slash/dollar skill token (`/review`, `$brainstorming`).
/// Rejects file paths such as `/Users/dev/file.rs`.
pub fn detect_leading_skill_token(prompt: &str) -> Option<&str> {
    let trimmed = prompt.trim_start();
    let first = trimmed.chars().next()?;
    if first != '/' && first != '$' {
        return None;
    }
    let token_end = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
    let token = &trimmed[..token_end];
    let rest = &token[first.len_utf8()..];
    if rest.is_empty() {
        return None;
    }
    let valid_body = rest
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ':' | '-'));
    if valid_body { Some(token) } else { None }
}

/// Combines an optional quote and user prompt while keeping any leading skill
/// token at position 0 so coding agents still recognize skill invocations.
pub fn compose_prompt_with_quote(
    quote: Option<&QuotedSelection>,
    user_prompt: &str,
    leading_skill_token: Option<&str>,
) -> String {
    let trimmed_prompt = user_prompt.trim();
    let quoted_block = quote.map(format_quote_markdown).unwrap_or_default();
    if quoted_block.is_empty() {
        return trimmed_prompt.to_string();
    }
    if trimmed_prompt.is_empty() {
        return quoted_block;
    }

    let skill_token = leading_skill_token
        .map(str::trim)
        .filter(|tok| !tok.is_empty())
        .or_else(|| detect_leading_skill_token(trimmed_prompt));
    if let Some(token) = skill_token
        && let Some(after_token) = trimmed_prompt.strip_prefix(token)
        && (after_token.is_empty() || after_token.starts_with(char::is_whitespace))
    {
        let rest = after_token.trim();
        return if rest.is_empty() {
            format!("{token}\n\n{quoted_block}")
        } else {
            format!("{token} {rest}\n\n{quoted_block}")
        };
    }

    format!("{quoted_block}\n\n{trimmed_prompt}")
}

fn message_quote_author(msg: &ChatMessage, from_tool: bool) -> String {
    if from_tool {
        let name = msg.tool_name.trim();
        return if name.is_empty() {
            "Tool".to_string()
        } else {
            format!("Tool: {name}")
        };
    }
    match msg.role.trim().to_ascii_lowercase().as_str() {
        "user" => "You".to_string(),
        "system" => "System".to_string(),
        _ => msg
            .agent_type
            .as_ref()
            .map(|agent| agent.display_name().to_string())
            .unwrap_or_else(|| "Agent".to_string()),
    }
}

/// Extracts a quotable selection from a chat message.
/// Prefers `msg.content` and falls back to `msg.tool_args` when content is empty.
pub fn quote_from_chat_message(msg: &ChatMessage, session_id: &str) -> Option<QuotedSelection> {
    let content = normalize_selected_quote_text(&msg.content);
    let (text, from_tool) = if !content.is_empty() {
        (content, false)
    } else {
        let args = normalize_selected_quote_text(&msg.tool_args);
        if args.is_empty() {
            return None;
        }
        (args, true)
    };
    let clean_sid = session_id.trim();
    let clean_mid = msg.id.trim();
    Some(QuotedSelection {
        text,
        author: Some(message_quote_author(msg, from_tool)),
        source_session_id: (!clean_sid.is_empty()).then(|| clean_sid.to_string()),
        source_message_id: (!clean_mid.is_empty()).then(|| clean_mid.to_string()),
    })
}

/// Extracts a quotable selection from a tool card's arguments/payload.
/// Note: `ChatMessage` in `agent-desk-core` stores `tool_args` (no separate `tool_output` field).
pub fn quote_from_tool_output(msg: &ChatMessage, session_id: &str) -> Option<QuotedSelection> {
    let text = normalize_selected_quote_text(&msg.tool_args);
    if text.is_empty() {
        return None;
    }
    let clean_sid = session_id.trim();
    let clean_mid = msg.id.trim();
    Some(QuotedSelection {
        text,
        author: Some(message_quote_author(msg, true)),
        source_session_id: (!clean_sid.is_empty()).then(|| clean_sid.to_string()),
        source_message_id: (!clean_mid.is_empty()).then(|| clean_mid.to_string()),
    })
}

/// Collapses a quote into a single-line UTF-8-safe preview snippet.
pub fn quote_preview_snippet(quote: &QuotedSelection, max_chars: usize) -> String {
    let collapsed = quote.text.split_whitespace().collect::<Vec<_>>().join(" ");
    if max_chars == 0 || collapsed.is_empty() {
        return String::new();
    }
    let mut char_indices = collapsed.char_indices();
    if let Some((byte_idx, _)) = char_indices.nth(max_chars) {
        let prefix = collapsed[..byte_idx].trim_end();
        format!("{prefix}…")
    } else {
        collapsed
    }
}

/// Builds the storage key for pending quotes in the composer (`"draft"` or `"session:<id>"`).
pub fn quote_target_key_for_session(session_id: &str) -> String {
    format!("session:{}", session_id.trim())
}

/// Pure state holding pending quote replies per composer target (`"draft"` or `"session:<id>"`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuoteReplyState {
    pending_by_key: HashMap<String, QuotedSelection>,
    editing_excerpt: bool,
}

impl QuoteReplyState {
    pub fn get(&self, key: &str) -> Option<&QuotedSelection> {
        self.pending_by_key.get(key)
    }

    pub fn set(&mut self, key: impl Into<String>, mut quote: QuotedSelection) {
        let normalized = normalize_selected_quote_text(&quote.text);
        let key = key.into();
        self.editing_excerpt = false;
        if normalized.is_empty() {
            self.pending_by_key.remove(&key);
            return;
        }
        quote.text = normalized;
        self.pending_by_key.insert(key, quote);
    }

    pub fn update_text(&mut self, key: &str, raw_text: &str) {
        let normalized = normalize_selected_quote_text(raw_text);
        if normalized.is_empty() {
            self.pending_by_key.remove(key);
            self.editing_excerpt = false;
            return;
        }
        if let Some(existing) = self.pending_by_key.get_mut(key) {
            existing.text = normalized;
        }
    }

    pub fn take(&mut self, key: &str) -> Option<QuotedSelection> {
        self.editing_excerpt = false;
        self.pending_by_key.remove(key)
    }

    pub fn clear(&mut self, key: &str) {
        self.editing_excerpt = false;
        self.pending_by_key.remove(key);
    }

    pub fn is_editing(&self) -> bool {
        self.editing_excerpt
    }

    pub fn toggle_editing(&mut self) {
        self.editing_excerpt = !self.editing_excerpt;
    }

    pub fn close_editing(&mut self) {
        self.editing_excerpt = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::models::AgentType;

    fn sample_msg(role: &str, content: &str, tool_name: &str, tool_args: &str) -> ChatMessage {
        ChatMessage {
            id: "m1".to_string(),
            session_id: "s1".to_string(),
            step_index: 1,
            role: role.to_string(),
            content: content.to_string(),
            attachments: Vec::new(),
            thinking: String::new(),
            tool_name: tool_name.to_string(),
            tool_args: tool_args.to_string(),
            agent_type: Some(AgentType::Antigravity),
            model: String::new(),
            backend_session_id: String::new(),
            source_step_index: None,
            is_branch_context: false,
            spawned_subagents: Vec::new(),
            created_at_ms: 1_700_000_000_000,
        }
    }

    #[test]
    fn normalize_quote_handles_crlf_and_vietnamese_truncation_safely() {
        assert_eq!(normalize_selected_quote_text("  \r\n  \r  "), "");
        assert_eq!(
            normalize_selected_quote_text("  dòng 1\r\ndòng 2\rdòng 3  "),
            "dòng 1\ndòng 2\ndòng 3"
        );

        let long_vi = "ệ".repeat(MAX_QUOTED_SELECTION_LENGTH + 50);
        let normalized = normalize_selected_quote_text(&long_vi);
        assert!(normalized.ends_with("..."));
        assert_eq!(normalized.chars().count(), MAX_QUOTED_SELECTION_LENGTH + 3);
    }

    #[test]
    fn format_quote_markdown_prefixes_lines_and_preserves_blank_lines() {
        let q = QuotedSelection {
            text: "Dòng một\n\nDòng hai".to_string(),
            author: Some("Antigravity".to_string()),
            source_session_id: Some("s1".to_string()),
            source_message_id: Some("m1".to_string()),
        };
        assert_eq!(format_quote_markdown(&q), "> Dòng một\n>\n> Dòng hai");
    }

    #[test]
    fn detect_leading_skill_token_accepts_skills_and_rejects_paths() {
        assert_eq!(
            detect_leading_skill_token("/review hãy kiểm tra"),
            Some("/review")
        );
        assert_eq!(
            detect_leading_skill_token("$brainstorming"),
            Some("$brainstorming")
        );
        assert_eq!(
            detect_leading_skill_token("/stage.4:plan ok"),
            Some("/stage.4:plan")
        );
        assert_eq!(detect_leading_skill_token("/Users/dev/file.rs"), None);
        assert_eq!(detect_leading_skill_token("/"), None);
        assert_eq!(detect_leading_skill_token("hello /review"), None);
    }

    #[test]
    fn compose_prompt_with_quote_preserves_leading_skill_token_and_quote_only() {
        let q = QuotedSelection {
            text: "Đoạn A\nĐoạn B".to_string(),
            author: Some("Antigravity".to_string()),
            source_session_id: None,
            source_message_id: None,
        };
        assert_eq!(
            compose_prompt_with_quote(Some(&q), "", None),
            "> Đoạn A\n> Đoạn B"
        );
        assert_eq!(
            compose_prompt_with_quote(Some(&q), "Giải thích thêm", None),
            "> Đoạn A\n> Đoạn B\n\nGiải thích thêm"
        );
        assert_eq!(
            compose_prompt_with_quote(Some(&q), "/review sửa hàm này", None),
            "/review sửa hàm này\n\n> Đoạn A\n> Đoạn B"
        );
        assert_eq!(
            compose_prompt_with_quote(Some(&q), "$brainstorming", Some("$brainstorming")),
            "$brainstorming\n\n> Đoạn A\n> Đoạn B"
        );
        assert_eq!(
            compose_prompt_with_quote(Some(&q), "/Users/dev/file.rs là gì?", None),
            "> Đoạn A\n> Đoạn B\n\n/Users/dev/file.rs là gì?"
        );
        assert_eq!(compose_prompt_with_quote(None, "  hi  ", None), "hi");
    }

    #[test]
    fn quote_extractors_handle_user_assistant_system_and_tool_messages() {
        let user = sample_msg("user", "Xin chào", "", "");
        let qu = quote_from_chat_message(&user, "s1").expect("user quote");
        assert_eq!(qu.author.as_deref(), Some("You"));
        assert_eq!(qu.source_session_id.as_deref(), Some("s1"));
        assert_eq!(qu.source_message_id.as_deref(), Some("m1"));

        let assistant = sample_msg("assistant", "Trả lời", "", "");
        let qa = quote_from_chat_message(&assistant, "s1").expect("assistant quote");
        assert_eq!(qa.author.as_deref(), Some("Antigravity"));

        let system = sample_msg("system", "Thông báo", "", "");
        let qs = quote_from_chat_message(&system, "s1").expect("system quote");
        assert_eq!(qs.author.as_deref(), Some("System"));

        let tool_only = sample_msg("assistant", "  ", "run_command", r#"{"cmd":"cargo test"}"#);
        let qt = quote_from_chat_message(&tool_only, "s1").expect("tool fallback quote");
        assert_eq!(qt.author.as_deref(), Some("Tool: run_command"));
        assert_eq!(qt.text, r#"{"cmd":"cargo test"}"#);

        let t_out = quote_from_tool_output(&tool_only, "s1").expect("tool output quote");
        assert_eq!(t_out.author.as_deref(), Some("Tool: run_command"));
        assert_eq!(t_out.text, r#"{"cmd":"cargo test"}"#);

        let empty = sample_msg("assistant", "", "noop", "   ");
        assert!(quote_from_chat_message(&empty, "s1").is_none());
        assert!(quote_from_tool_output(&empty, "s1").is_none());
    }

    #[test]
    fn quote_preview_snippet_collapses_whitespace_and_truncates_utf8() {
        let q = QuotedSelection {
            text: "  Kiểm tra\n\ttiếng Việt   có dấu  ".to_string(),
            author: None,
            source_session_id: None,
            source_message_id: None,
        };
        assert_eq!(quote_preview_snippet(&q, 80), "Kiểm tra tiếng Việt có dấu");
        assert_eq!(quote_preview_snippet(&q, 8), "Kiểm tra…");
    }

    #[test]
    fn quote_reply_state_manages_targets_editing_and_empty_updates() {
        let mut st = QuoteReplyState::default();
        let q = QuotedSelection {
            text: "Đoạn gốc".to_string(),
            author: Some("You".to_string()),
            source_session_id: Some("s1".to_string()),
            source_message_id: Some("m1".to_string()),
        };
        st.set("session:s1", q.clone());
        st.toggle_editing();
        assert!(st.is_editing());
        st.set("session:s1", q);
        assert!(!st.is_editing());

        st.update_text("session:s1", "  Đã cắt ngắn \r\n dòng 2 ");
        assert_eq!(
            st.get("session:s1").map(|x| x.text.as_str()),
            Some("Đã cắt ngắn \n dòng 2")
        );

        st.update_text("session:s1", "   ");
        assert!(st.get("session:s1").is_none());

        st.set(
            "draft",
            QuotedSelection {
                text: "Quote cho draft".to_string(),
                author: None,
                source_session_id: None,
                source_message_id: None,
            },
        );
        assert_eq!(st.take("draft").unwrap().text, "Quote cho draft");
        assert!(st.get("draft").is_none());
    }
}
