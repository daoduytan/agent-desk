//! Session context token usage model, zero-dependency local estimator, model
//! context-window lookup, and compact display formatters.

use serde::{Deserialize, Serialize};

use crate::models::ChatMessage;

/// Provenance of a [`SessionContextUsage`] measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextUsageSource {
    /// Reported directly by the coding agent backend, CLI, or RPC protocol.
    Exact,
    /// Estimated locally from normalized [`ChatMessage`] content.
    #[default]
    Estimated,
}

/// Token consumption snapshot for a single session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionContextUsage {
    pub source: ContextUsageSource,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_read_tokens: u64,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}

const ESTIMATED_IMAGE_ATTACHMENT_TOKENS: u64 = 256;

/// Estimates token count for `text` using a deterministic zero-dependency
/// heuristic (ASCII ~4 chars/token, non-ASCII Unicode ~2 chars/token).
pub fn estimate_text_tokens(text: &str) -> u64 {
    if text.trim().is_empty() {
        return 0;
    }
    let mut ascii_chars: u64 = 0;
    let mut non_ascii_chars: u64 = 0;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_chars = ascii_chars.saturating_add(1);
        } else {
            non_ascii_chars = non_ascii_chars.saturating_add(1);
        }
    }
    ascii_chars
        .div_ceil(4)
        .saturating_add(non_ascii_chars.div_ceil(2))
}

/// Looks up a known model context window size (in tokens) by model name.
pub fn lookup_model_context_window(model: &str) -> Option<u64> {
    let lower = model.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if lower.contains("gemini") || lower.contains("gpt-4.1") {
        Some(1_000_000)
    } else if lower.contains("gpt-5") || lower.contains("codex") {
        Some(400_000)
    } else if lower.contains("claude")
        || lower.contains("o1")
        || lower.contains("o3")
        || lower.contains("o4")
    {
        Some(200_000)
    } else {
        None
    }
}

/// Estimates session context usage from normalized [`ChatMessage`] entries.
pub fn estimate_session_context_usage(
    messages: &[ChatMessage],
    model: &str,
) -> SessionContextUsage {
    let mut input_tokens: u64 = 0;
    let mut output_tokens: u64 = 0;
    let mut reasoning_tokens: u64 = 0;

    for msg in messages {
        let content_tokens = estimate_text_tokens(&msg.content);
        if msg.role.eq_ignore_ascii_case("assistant") {
            output_tokens = output_tokens.saturating_add(content_tokens);
        } else {
            input_tokens = input_tokens.saturating_add(content_tokens);
        }

        if !msg.thinking.is_empty() {
            reasoning_tokens = reasoning_tokens.saturating_add(estimate_text_tokens(&msg.thinking));
        }
        if !msg.tool_name.is_empty() {
            input_tokens = input_tokens.saturating_add(estimate_text_tokens(&msg.tool_name));
        }
        if !msg.tool_args.is_empty() {
            input_tokens = input_tokens.saturating_add(estimate_text_tokens(&msg.tool_args));
        }
        for attachment in &msg.attachments {
            input_tokens = input_tokens.saturating_add(estimate_text_tokens(&attachment.name));
            if attachment.is_image {
                input_tokens = input_tokens.saturating_add(ESTIMATED_IMAGE_ATTACHMENT_TOKENS);
            }
        }
    }

    let total_tokens = input_tokens
        .saturating_add(output_tokens)
        .saturating_add(reasoning_tokens);
    let trimmed_model = model.trim();
    let model_opt = (!trimmed_model.is_empty()).then(|| trimmed_model.to_string());
    let context_window_limit = model_opt.as_deref().and_then(lookup_model_context_window);

    SessionContextUsage {
        source: ContextUsageSource::Estimated,
        input_tokens,
        output_tokens,
        reasoning_tokens,
        cache_read_tokens: 0,
        total_tokens,
        context_window_limit,
        model: model_opt,
        updated_at_ms: None,
    }
}

fn format_scaled(value: f64, suffix: &str) -> String {
    let formatted = format!("{value:.1}");
    let trimmed = formatted.strip_suffix(".0").unwrap_or(&formatted);
    format!("{trimmed}{suffix}")
}

/// Formats a token count compactly (e.g. `850`, `42.1k`, `200k`, `1.2M`).
pub fn format_token_count(tokens: u64) -> String {
    if tokens < 1_000 {
        tokens.to_string()
    } else if tokens < 1_000_000 {
        format_scaled(tokens as f64 / 1_000.0, "k")
    } else {
        format_scaled(tokens as f64 / 1_000_000.0, "M")
    }
}

/// Formats a compact header badge for `usage`, prefixing `~` for estimates and
/// omitting the limit when `context_window_limit` is unknown.
pub fn format_context_usage_badge(usage: &SessionContextUsage) -> String {
    let prefix = match usage.source {
        ContextUsageSource::Estimated => "~",
        ContextUsageSource::Exact => "",
    };
    let used = format_token_count(usage.total_tokens);
    match usage.context_window_limit {
        Some(limit) if limit > 0 => format!("{prefix}{used} / {}", format_token_count(limit)),
        _ => format!("{prefix}{used}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::PromptAttachment;

    fn msg(role: &str, content: &str) -> ChatMessage {
        ChatMessage {
            role: role.to_string(),
            content: content.to_string(),
            ..ChatMessage::default()
        }
    }

    #[test]
    fn empty_messages_return_zero_estimated_usage() {
        let usage = estimate_session_context_usage(&[], "");
        assert_eq!(usage.source, ContextUsageSource::Estimated);
        assert_eq!(usage.input_tokens, 0);
        assert_eq!(usage.output_tokens, 0);
        assert_eq!(usage.reasoning_tokens, 0);
        assert_eq!(usage.cache_read_tokens, 0);
        assert_eq!(usage.total_tokens, 0);
        assert_eq!(usage.context_window_limit, None);
        assert_eq!(usage.model, None);
    }

    #[test]
    fn estimate_text_tokens_counts_unicode_denser_than_ascii() {
        assert_eq!(estimate_text_tokens(""), 0);
        assert_eq!(estimate_text_tokens("   \n\t  "), 0);

        let ascii = "a".repeat(40);
        let vietnamese = "ệ".repeat(40);
        let ascii_tokens = estimate_text_tokens(&ascii);
        let vi_tokens = estimate_text_tokens(&vietnamese);

        assert_eq!(ascii_tokens, 10);
        assert_eq!(vi_tokens, 20);
        assert!(vi_tokens > ascii_tokens);
    }

    #[test]
    fn estimate_session_context_usage_buckets_roles_thinking_tools_and_attachments() {
        let mut user = msg("user", "12345678"); // 2 input
        user.attachments = vec![
            PromptAttachment {
                name: "diagram.png".to_string(), // 11 ascii -> 3 input
                is_image: true,                  // +256 fixed image cost
                ..PromptAttachment::default()
            },
            PromptAttachment {
                name: "notes.md".to_string(), // 8 ascii -> 2 input
                is_image: false,
                ..PromptAttachment::default()
            },
        ];

        let mut assistant = msg("assistant", "abcdefgh"); // 2 output
        assistant.thinking = "1234".to_string(); // 1 reasoning
        assistant.tool_name = "read".to_string(); // 1 input
        assistant.tool_args = "abcdefgh".to_string(); // 2 input

        let system = msg("system", "sys!"); // 1 input
        let mut branch = msg("user", "1234"); // 1 input
        branch.is_branch_context = true;

        let usage = estimate_session_context_usage(
            &[system, branch, user, assistant],
            "claude-sonnet-4-20250514",
        );

        assert_eq!(usage.source, ContextUsageSource::Estimated);
        assert_eq!(usage.input_tokens, 2 + 3 + 256 + 2 + 1 + 2 + 1 + 1);
        assert_eq!(usage.output_tokens, 2);
        assert_eq!(usage.reasoning_tokens, 1);
        assert_eq!(
            usage.total_tokens,
            usage.input_tokens + usage.output_tokens + usage.reasoning_tokens
        );
        assert_eq!(usage.context_window_limit, Some(200_000));
        assert_eq!(usage.model.as_deref(), Some("claude-sonnet-4-20250514"));
    }

    #[test]
    fn lookup_model_context_window_matches_common_families_and_returns_none_for_unknown() {
        assert_eq!(
            lookup_model_context_window("claude-sonnet-4"),
            Some(200_000)
        );
        assert_eq!(
            lookup_model_context_window("Gemini-2.5-Pro"),
            Some(1_000_000)
        );
        assert_eq!(lookup_model_context_window("gpt-4.1-mini"), Some(1_000_000));
        assert_eq!(lookup_model_context_window("gpt-5-codex"), Some(400_000));
        assert_eq!(lookup_model_context_window("o3-mini"), Some(200_000));
        assert_eq!(lookup_model_context_window("unknown-model"), None);
        assert_eq!(lookup_model_context_window(""), None);
    }

    #[test]
    fn format_token_count_formats_compact_units() {
        assert_eq!(format_token_count(0), "0");
        assert_eq!(format_token_count(850), "850");
        assert_eq!(format_token_count(1_000), "1k");
        assert_eq!(format_token_count(42_100), "42.1k");
        assert_eq!(format_token_count(200_000), "200k");
        assert_eq!(format_token_count(1_000_000), "1M");
        assert_eq!(format_token_count(1_250_000), "1.2M");
    }

    #[test]
    fn format_context_usage_badge_marks_estimated_and_hides_missing_limit() {
        let est_no_limit = SessionContextUsage {
            source: ContextUsageSource::Estimated,
            total_tokens: 18_400,
            context_window_limit: None,
            ..SessionContextUsage::default()
        };
        assert_eq!(format_context_usage_badge(&est_no_limit), "~18.4k");

        let est_with_limit = SessionContextUsage {
            source: ContextUsageSource::Estimated,
            total_tokens: 42_100,
            context_window_limit: Some(200_000),
            ..SessionContextUsage::default()
        };
        assert_eq!(format_context_usage_badge(&est_with_limit), "~42.1k / 200k");

        let exact_with_limit = SessionContextUsage {
            source: ContextUsageSource::Exact,
            total_tokens: 42_100,
            context_window_limit: Some(200_000),
            ..SessionContextUsage::default()
        };
        assert_eq!(
            format_context_usage_badge(&exact_with_limit),
            "42.1k / 200k"
        );
    }

    #[test]
    fn context_usage_serde_uses_camel_case_and_snake_case_source() {
        let usage = SessionContextUsage {
            source: ContextUsageSource::Exact,
            input_tokens: 1200,
            output_tokens: 300,
            reasoning_tokens: 50,
            cache_read_tokens: 400,
            total_tokens: 1550,
            context_window_limit: Some(200_000),
            model: Some("claude-sonnet-4".to_string()),
            updated_at_ms: Some(1_700_000_000_000),
        };
        let json = serde_json::to_string(&usage).unwrap();
        assert!(json.contains("\"source\":\"exact\""));
        assert!(json.contains("\"inputTokens\":1200"));
        assert!(json.contains("\"outputTokens\":300"));
        assert!(json.contains("\"reasoningTokens\":50"));
        assert!(json.contains("\"cacheReadTokens\":400"));
        assert!(json.contains("\"totalTokens\":1550"));
        assert!(json.contains("\"contextWindowLimit\":200000"));

        let decoded: SessionContextUsage = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, usage);
    }
}
