use crate::antigravity::{HANDOFF_END_MARKER, HANDOFF_START_MARKER};
use crate::gitdiff::extract_touched_files_from_messages;
use crate::models::{AgentType, ChatMessage};

/// Maximum UTF-8 byte length allowed for the injected branch handoff sentinel block.
pub const MAX_BRANCH_HANDOFF_BYTES: usize = 24_000;

/// Maximum number of unique touched file paths included in a branch handoff prompt.
pub const MAX_HANDOFF_FILES: usize = 20;

/// Keeps messages at or before `up_to_step` (including negative `is_branch_context` steps),
/// preserving relative order for ties while sorting stably by `step_index` ascending.
pub fn filter_messages_up_to_step(messages: &[ChatMessage], up_to_step: i64) -> Vec<ChatMessage> {
    let mut filtered: Vec<ChatMessage> = messages
        .iter()
        .filter(|msg| msg.step_index <= up_to_step)
        .cloned()
        .collect();
    filtered.sort_by_key(|msg| msg.step_index);
    filtered
}

/// Normalizes branched snapshot messages for `new_session_id` with negative `step_index` values
/// (`-n..=-1`), deterministic `{new_session_id}:branch:{i}` IDs, and `is_branch_context = true`.
pub fn normalize_branch_snapshot(
    new_session_id: &str,
    messages: &[ChatMessage],
) -> Vec<ChatMessage> {
    if messages.is_empty() {
        return Vec::new();
    }
    let sid = new_session_id.trim();
    let total = i64::try_from(messages.len()).unwrap_or(i64::MAX);
    messages
        .iter()
        .enumerate()
        .map(|(i, msg)| {
            let mut normalized = msg.clone();
            let idx = i64::try_from(i).unwrap_or(i64::MAX);
            normalized.id = format!("{sid}:branch:{i}");
            normalized.session_id = sid.to_string();
            normalized.step_index = idx.saturating_sub(total);
            normalized.is_branch_context = true;
            normalized.spawned_subagents.clear();
            normalized
        })
        .collect()
}

/// Removes all nested or inline `[AGENT_MANAGER_HANDOFF_START]...[AGENT_MANAGER_HANDOFF_END]`
/// blocks and stray handoff markers from `text` by stripping innermost pairs first.
pub fn strip_nested_handoff_blocks(text: &str) -> String {
    let mut cur = text.to_string();
    let mut scan_from = 0usize;

    while let Some(rel_end) = cur[scan_from..].find(HANDOFF_END_MARKER) {
        let end_idx = scan_from.saturating_add(rel_end);
        let Some(start_idx) = cur[..end_idx].rfind(HANDOFF_START_MARKER) else {
            scan_from = end_idx.saturating_add(HANDOFF_END_MARKER.len());
            continue;
        };
        let after_end = end_idx.saturating_add(HANDOFF_END_MARKER.len());
        let before = cur[..start_idx].trim_end_matches([' ', '\t', '\r', '\n']);
        let after = cur[after_end..].trim_start_matches([' ', '\t', '\r', '\n']);
        cur = if !before.is_empty() && !after.is_empty() {
            format!("{before}\n{after}")
        } else {
            format!("{before}{after}")
        };
        scan_from = 0;
    }

    if cur.contains(HANDOFF_START_MARKER) {
        cur = cur.replace(HANDOFF_START_MARKER, "");
    }
    if cur.contains(HANDOFF_END_MARKER) {
        cur = cur.replace(HANDOFF_END_MARKER, "");
    }
    cur.trim().to_string()
}

/// Injects `hidden_context` into a single `[AGENT_MANAGER_HANDOFF_START]...[AGENT_MANAGER_HANDOFF_END]`
/// block ahead of `prompt`, merging into an existing leading handoff block when present so
/// nested sentinels are never produced.
pub fn prepend_hidden_context(hidden_context: &str, prompt: &str) -> String {
    let stripped_hidden = strip_nested_handoff_blocks(hidden_context);
    let hidden = stripped_hidden.trim();
    if hidden.is_empty() {
        return prompt.to_string();
    }

    let trimmed_left = prompt.trim_start_matches([' ', '\t', '\r', '\n']);
    if let Some(after_start) = trimmed_left.strip_prefix(HANDOFF_START_MARKER)
        && let Some(end_idx) = after_start.find(HANDOFF_END_MARKER)
    {
        let existing_body = strip_nested_handoff_blocks(&after_start[..end_idx]);
        let clean_tail = crate::antigravity::strip_handoff_context(prompt);
        let merged = if existing_body.trim().is_empty() {
            hidden.to_string()
        } else {
            format!("{}\n\n{hidden}", existing_body.trim())
        };
        return format!("{HANDOFF_START_MARKER}\n{merged}\n{HANDOFF_END_MARKER}\n\n{clean_tail}");
    }

    format!("{HANDOFF_START_MARKER}\n{hidden}\n{HANDOFF_END_MARKER}\n\n{prompt}")
}

/// Packs `user`/`assistant` turns and up to [`MAX_HANDOFF_FILES`] touched files from
/// `snapshot_messages` into a `[AGENT_MANAGER_HANDOFF_START]...[AGENT_MANAGER_HANDOFF_END]`
/// block prepended to `user_prompt`, capped at [`MAX_BRANCH_HANDOFF_BYTES`] on UTF-8 boundaries.
///
/// Returns `(user_prompt, false)` when no eligible turns or touched files exist.
pub fn build_branch_handoff_prompt(
    target_agent: AgentType,
    snapshot_messages: &[ChatMessage],
    user_prompt: &str,
) -> (String, bool) {
    let intro = format!(
        "Branched conversation context for {} from prior turns:",
        target_agent.as_str()
    );
    pack_handoff_prompt(
        &intro,
        snapshot_messages,
        user_prompt,
        MAX_BRANCH_HANDOFF_BYTES,
    )
}

/// Shared UTF-8 byte-budgeted handoff block packer used by branch and delta handoffs.
///
/// Packs `user`/`assistant` turns and up to [`MAX_HANDOFF_FILES`] touched files into a
/// single `[AGENT_MANAGER_HANDOFF_START]...[AGENT_MANAGER_HANDOFF_END]` block ahead of
/// `user_prompt`, capped at `max_bytes`. Returns `(user_prompt, false)` when empty.
pub(crate) fn pack_handoff_prompt(
    intro: &str,
    messages: &[ChatMessage],
    user_prompt: &str,
    max_bytes: usize,
) -> (String, bool) {
    if messages.is_empty() {
        return (user_prompt.to_string(), false);
    }

    let mut ordered = messages.to_vec();
    ordered.sort_by_key(|msg| msg.step_index);

    let mut touched_paths = extract_touched_files_from_messages(&ordered).paths;
    touched_paths.truncate(MAX_HANDOFF_FILES);

    let mut turns = Vec::with_capacity(ordered.len());
    for msg in &ordered {
        let role = msg.role.trim();
        if role != "user" && role != "assistant" {
            continue;
        }
        let content = strip_nested_handoff_blocks(&msg.content);
        if content.is_empty() {
            continue;
        }
        let agent_label = msg
            .agent_type
            .as_ref()
            .map(AgentType::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("previous-agent");
        turns.push(format!("[{agent_label} | {role}] {content}"));
    }

    if turns.is_empty() && touched_paths.is_empty() {
        return (user_prompt.to_string(), false);
    }

    let marker_overhead = HANDOFF_START_MARKER
        .len()
        .saturating_add(HANDOFF_END_MARKER.len())
        .saturating_add(2);
    let max_body_bytes = max_bytes.saturating_sub(marker_overhead);
    if max_body_bytes == 0 {
        return (user_prompt.to_string(), false);
    }

    let mut body_buf = intro.to_string();

    let mut added_files = false;
    if !touched_paths.is_empty() {
        let files_budget = max_body_bytes / 2;
        let mut files_buf = String::from("\nFiles touched:");
        let header_len = files_buf.len();
        for path in &touched_paths {
            let line = format!("\n- {path}");
            if files_buf.len().saturating_add(line.len()) > files_budget {
                break;
            }
            files_buf.push_str(&line);
        }
        if files_buf.len() > header_len {
            body_buf.push_str(&files_buf);
            added_files = true;
        }
    }

    let mut added_turns = false;
    if !turns.is_empty() {
        const TURNS_HEADER: &str = "\nRecent turns:";
        if body_buf.len().saturating_add(TURNS_HEADER.len()) < max_body_bytes {
            let body_len_before = body_buf.len();
            body_buf.push_str(TURNS_HEADER);
            let mut used_len = body_buf.len();
            let mut kept_reversed: Vec<String> = Vec::with_capacity(turns.len());

            for i in (0..turns.len()).rev() {
                let turn = &turns[i];
                let line_len = 1usize.saturating_add(turn.len());
                let notice_len = if i > 0 {
                    omitted_turns_notice(i).len()
                } else {
                    0
                };
                if used_len.saturating_add(line_len).saturating_add(notice_len) <= max_body_bytes {
                    kept_reversed.push(turn.clone());
                    used_len = used_len.saturating_add(line_len);
                    continue;
                }
                if kept_reversed.is_empty() {
                    let avail = max_body_bytes
                        .saturating_sub(used_len)
                        .saturating_sub(notice_len)
                        .saturating_sub(1);
                    if avail > 32 {
                        kept_reversed.push(truncate_utf8_bytes(turn, avail));
                    }
                }
                break;
            }

            if !kept_reversed.is_empty() {
                let omitted_count = turns.len().saturating_sub(kept_reversed.len());
                if omitted_count > 0 {
                    body_buf.push_str(&omitted_turns_notice(omitted_count));
                }
                for turn in kept_reversed.iter().rev() {
                    body_buf.push('\n');
                    body_buf.push_str(turn);
                }
                added_turns = true;
            } else {
                body_buf.truncate(body_len_before);
            }
        }
    }

    if !added_files && !added_turns {
        return (user_prompt.to_string(), false);
    }

    let truncated = truncate_utf8_bytes(&body_buf, max_body_bytes);
    let body = truncated.trim();
    if body.is_empty() {
        return (user_prompt.to_string(), false);
    }

    (
        format!("{HANDOFF_START_MARKER}\n{body}\n{HANDOFF_END_MARKER}\n\n{user_prompt}"),
        true,
    )
}

fn omitted_turns_notice(omitted_count: usize) -> String {
    format!("\n... ({omitted_count} older turns omitted due to size limit)")
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    end
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    const SUFFIX: &str = "... [truncated]";
    if max_bytes == 0 {
        return String::new();
    }
    if s.len() <= max_bytes {
        return s.to_string();
    }
    if max_bytes <= SUFFIX.len() {
        let end = floor_char_boundary(s, max_bytes);
        return s[..end].to_string();
    }
    let limit = max_bytes.saturating_sub(SUFFIX.len());
    let end = floor_char_boundary(s, limit);
    format!("{}{SUFFIX}", &s[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::antigravity::strip_handoff_context;
    use crate::models::{AgentType, ChatMessage, PromptAttachment};

    #[test]
    fn filter_and_normalize_branch_snapshot_preserves_order_and_negative_steps() {
        let msgs = vec![
            ChatMessage {
                id: "orig-2".to_string(),
                session_id: "src".to_string(),
                step_index: 2,
                role: "assistant".to_string(),
                content: "future turn".to_string(),
                ..Default::default()
            },
            ChatMessage {
                id: "orig-b2".to_string(),
                session_id: "src".to_string(),
                step_index: -1,
                role: "assistant".to_string(),
                content: "inherited 2".to_string(),
                is_branch_context: true,
                ..Default::default()
            },
            ChatMessage {
                id: "orig-0".to_string(),
                session_id: "src".to_string(),
                step_index: 0,
                role: "user".to_string(),
                content: "live 0".to_string(),
                attachments: vec![PromptAttachment {
                    id: "att-1".to_string(),
                    name: "notes.md".to_string(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            ChatMessage {
                id: "orig-b1".to_string(),
                session_id: "src".to_string(),
                step_index: -2,
                role: "user".to_string(),
                content: "inherited 1".to_string(),
                is_branch_context: true,
                ..Default::default()
            },
            ChatMessage {
                id: "orig-1".to_string(),
                session_id: "src".to_string(),
                step_index: 1,
                role: "assistant".to_string(),
                content: "live 1".to_string(),
                agent_type: Some(AgentType::Antigravity),
                model: "gemini-2.5-pro".to_string(),
                created_at_ms: 1_796_815_800_000,
                ..Default::default()
            },
        ];

        let filtered = filter_messages_up_to_step(&msgs, 1);
        let filtered_contents: Vec<&str> = filtered.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(
            filtered_contents,
            vec!["inherited 1", "inherited 2", "live 0", "live 1"]
        );

        let branch_only = filter_messages_up_to_step(&msgs, -1);
        let branch_only_contents: Vec<&str> =
            branch_only.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(branch_only_contents, vec!["inherited 1", "inherited 2"]);

        let normalized = normalize_branch_snapshot("new-sid", &filtered);
        assert_eq!(normalized.len(), 4);
        for (i, msg) in normalized.iter().enumerate() {
            assert_eq!(msg.id, format!("new-sid:branch:{i}"));
            assert_eq!(msg.session_id, "new-sid");
            assert_eq!(msg.step_index, (i as i64) - 4);
            assert!(msg.is_branch_context);
        }
        assert_eq!(normalized[2].attachments.len(), 1);
        assert_eq!(normalized[3].agent_type, Some(AgentType::Antigravity));
        assert_eq!(normalized[3].model, "gemini-2.5-pro");
        assert_eq!(normalized[3].created_at_ms, 1_796_815_800_000);

        assert!(normalize_branch_snapshot("new-sid", &[]).is_empty());
    }

    #[test]
    fn strip_nested_handoff_blocks_removes_leading_inline_and_stray_markers() {
        let input = "[AGENT_MANAGER_HANDOFF_START]\nfirst\n[AGENT_MANAGER_HANDOFF_END]\n\nbefore\n[AGENT_MANAGER_HANDOFF_START]\nmiddle\n[AGENT_MANAGER_HANDOFF_END]\nafter [AGENT_MANAGER_HANDOFF_START] tail";
        assert_eq!(strip_nested_handoff_blocks(input), "before\nafter  tail");
    }

    #[test]
    fn strip_nested_handoff_blocks_removes_truly_nested_blocks_innermost_first() {
        let two_level = "[AGENT_MANAGER_HANDOFF_START]\nouter1\n[AGENT_MANAGER_HANDOFF_START]\ninner\n[AGENT_MANAGER_HANDOFF_END]\nouter2\n[AGENT_MANAGER_HANDOFF_END]\n\nreal";
        assert_eq!(strip_nested_handoff_blocks(two_level), "real");

        let three_level_with_surrounding = "keep before\n[AGENT_MANAGER_HANDOFF_START]\nl1a\n[AGENT_MANAGER_HANDOFF_START]\nl2a\n[AGENT_MANAGER_HANDOFF_START]\nl3\n[AGENT_MANAGER_HANDOFF_END]\nl2b\n[AGENT_MANAGER_HANDOFF_END]\nl1b\n[AGENT_MANAGER_HANDOFF_END]\nkeep after";
        assert_eq!(
            strip_nested_handoff_blocks(three_level_with_surrounding),
            "keep before\nkeep after"
        );

        let orphan_end_then_nested = "[AGENT_MANAGER_HANDOFF_END] real1 [AGENT_MANAGER_HANDOFF_START]\nouter\n[AGENT_MANAGER_HANDOFF_START]\ninner\n[AGENT_MANAGER_HANDOFF_END]\nouter_tail\n[AGENT_MANAGER_HANDOFF_END]\nreal2";
        assert_eq!(
            strip_nested_handoff_blocks(orphan_end_then_nested),
            "real1\nreal2"
        );
    }

    #[test]
    fn build_branch_handoff_prompt_strips_nested_markers_extracts_files_and_caps_utf8_24kb() {
        assert_eq!(MAX_BRANCH_HANDOFF_BYTES, 24_000);
        assert_eq!(MAX_HANDOFF_FILES, 20);

        // 1. Empty / no valid turns or files returns (user_prompt, false).
        let no_context = vec![ChatMessage {
            step_index: 0,
            role: "system".to_string(),
            content: "ignored system note".to_string(),
            ..Default::default()
        }];
        assert_eq!(
            build_branch_handoff_prompt(AgentType::Antigravity, &no_context, "tiếp tục nhé"),
            ("tiếp tục nhé".to_string(), false)
        );
        assert_eq!(
            build_branch_handoff_prompt(AgentType::Antigravity, &[], "tiếp tục nhé"),
            ("tiếp tục nhé".to_string(), false)
        );

        // 2. Strips nested markers, collects at most 20 mutating files, and preserves UTF-8 <= 24KB.
        let mut msgs = Vec::new();
        msgs.push(ChatMessage {
            step_index: 0,
            role: "tool".to_string(),
            tool_name: "read_file".to_string(),
            tool_args: r#"{"Path":"/repo/ignored_read.rs"}"#.to_string(),
            ..Default::default()
        });
        for i in 1..=25 {
            msgs.push(ChatMessage {
                step_index: i,
                role: "assistant".to_string(),
                tool_name: "edit_file".to_string(),
                tool_args: format!(r#"{{"Path":"/repo/file_{i:02}.rs"}}"#),
                ..Default::default()
            });
        }
        msgs.push(ChatMessage {
            step_index: 26,
            role: "user".to_string(),
            agent_type: Some(AgentType::Antigravity),
            content: "[AGENT_MANAGER_HANDOFF_START]\nold nested ctx\n[AGENT_MANAGER_HANDOFF_END]\n\nLượt đầu tiên cũ hơn".to_string(),
            ..Default::default()
        });
        let long_vietnamese_old = "Cũ hơn tiếng Việt ă â ê ô ơ ư đ. ".repeat(700);
        msgs.push(ChatMessage {
            step_index: 27,
            role: "assistant".to_string(),
            agent_type: Some(AgentType::OpenCode),
            content: format!(
                "{long_vietnamese_old}\n[AGENT_MANAGER_HANDOFF_START]inner[AGENT_MANAGER_HANDOFF_END]"
            ),
            ..Default::default()
        });
        let recent_turn = "Lượt gần mốc rẽ nhánh nhất: sửa lỗi tiếng Việt ă â ê ô ơ ư đ";
        msgs.push(ChatMessage {
            step_index: 28,
            role: "user".to_string(),
            agent_type: Some(AgentType::Antigravity),
            content: recent_turn.to_string(),
            ..Default::default()
        });

        let user_prompt = "Hãy thử phương án khác từ bước này";
        let (dispatched, used) =
            build_branch_handoff_prompt(AgentType::Antigravity, &msgs, user_prompt);
        assert!(used);
        assert_eq!(strip_handoff_context(&dispatched), user_prompt);
        assert!(!dispatched.contains("old nested ctx"));
        assert!(!dispatched.contains("ignored_read.rs"));
        assert!(dispatched.contains("/repo/file_01.rs"));
        assert!(dispatched.contains("/repo/file_20.rs"));
        assert!(!dispatched.contains("/repo/file_21.rs"));
        assert!(dispatched.contains(recent_turn));
        assert!(dispatched.contains("older turns omitted due to size limit"));

        // Exactly one outer start/end marker pair.
        assert_eq!(
            dispatched.matches("[AGENT_MANAGER_HANDOFF_START]").count(),
            1
        );
        assert_eq!(dispatched.matches("[AGENT_MANAGER_HANDOFF_END]").count(), 1);

        let end_idx = dispatched
            .find("[AGENT_MANAGER_HANDOFF_END]")
            .expect("end marker");
        let handoff_block_len = end_idx + "[AGENT_MANAGER_HANDOFF_END]".len();
        assert!(
            handoff_block_len <= MAX_BRANCH_HANDOFF_BYTES,
            "handoff block {handoff_block_len} exceeded {MAX_BRANCH_HANDOFF_BYTES}"
        );

        // 3. Single oversized Vietnamese turn exceeding 24KB truncates cleanly on char boundary.
        let giant_turn = vec![ChatMessage {
            step_index: 0,
            role: "assistant".to_string(),
            agent_type: Some(AgentType::Antigravity),
            content: "Tiếng Việt có dấu ă â ê ô ơ ư đ — ".repeat(1_200),
            ..Default::default()
        }];
        let (giant_dispatched, giant_used) =
            build_branch_handoff_prompt(AgentType::Antigravity, &giant_turn, user_prompt);
        assert!(giant_used);
        assert_eq!(strip_handoff_context(&giant_dispatched), user_prompt);
        assert!(giant_dispatched.contains("... [truncated]"));
        let giant_end = giant_dispatched
            .find("[AGENT_MANAGER_HANDOFF_END]")
            .expect("end marker");
        assert!(giant_end + "[AGENT_MANAGER_HANDOFF_END]".len() <= MAX_BRANCH_HANDOFF_BYTES);

        // 4. Oversized file path exceeding files_budget with no turns returns (user_prompt, false).
        let huge_path = "/repo/".to_string() + &"a".repeat(MAX_BRANCH_HANDOFF_BYTES);
        let tool_only_huge_path = vec![ChatMessage {
            step_index: 0,
            role: "assistant".to_string(),
            tool_name: "edit_file".to_string(),
            tool_args: format!(r#"{{"Path":"{huge_path}"}}"#),
            ..Default::default()
        }];
        assert_eq!(
            build_branch_handoff_prompt(AgentType::Antigravity, &tool_only_huge_path, user_prompt),
            (user_prompt.to_string(), false)
        );
    }

    #[test]
    fn prepend_hidden_context_merges_without_nested_sentinels() {
        assert_eq!(
            prepend_hidden_context("   ", "Plain user prompt"),
            "Plain user prompt"
        );

        let wrapped = prepend_hidden_context("Step 1/2 role directive", "Plain user prompt");
        assert_eq!(wrapped.matches(HANDOFF_START_MARKER).count(), 1);
        assert_eq!(wrapped.matches(HANDOFF_END_MARKER).count(), 1);
        assert!(wrapped.contains("Step 1/2 role directive"));
        assert_eq!(strip_handoff_context(&wrapped), "Plain user prompt");

        let branch_msgs = vec![ChatMessage {
            step_index: 0,
            role: "user".to_string(),
            agent_type: Some(AgentType::Antigravity),
            content: "Prior branch turn".to_string(),
            ..Default::default()
        }];
        let (branch_prompt, used) =
            build_branch_handoff_prompt(AgentType::Antigravity, &branch_msgs, "Continue feature");
        assert!(used);

        let merged = prepend_hidden_context(
            &format!("Step 2/2 {HANDOFF_START_MARKER} hidden role {HANDOFF_END_MARKER}"),
            &branch_prompt,
        );
        // Matched [START]...[END] inside hidden_context is stripped; test stray marker and normal merge:
        assert_eq!(merged.matches(HANDOFF_START_MARKER).count(), 1);
        assert_eq!(merged.matches(HANDOFF_END_MARKER).count(), 1);
        assert!(merged.contains("Step 2/2"));
        assert!(!merged.contains("hidden role"));

        let merged_stray = prepend_hidden_context(
            &format!("Step 2/2 {HANDOFF_START_MARKER} hidden role"),
            &branch_prompt,
        );
        assert_eq!(merged_stray.matches(HANDOFF_START_MARKER).count(), 1);
        assert_eq!(merged_stray.matches(HANDOFF_END_MARKER).count(), 1);
        assert!(merged_stray.contains("Prior branch turn"));
        assert!(merged_stray.contains("Step 2/2"));
        assert!(merged_stray.contains("hidden role"));
        assert_eq!(strip_handoff_context(&merged_stray), "Continue feature");
    }

    #[test]
    fn normalize_branch_snapshot_strips_spawned_subagents() {
        let source = vec![ChatMessage {
            id: "src-1".into(),
            session_id: "src".into(),
            step_index: 5,
            role: "assistant".into(),
            content: "Spawning worker".into(),
            spawned_subagents: vec![crate::models::SpawnedSubagentRef {
                id: "sub-from-src".into(),
                name: "Worker".into(),
                role: "research".into(),
            }],
            ..ChatMessage::default()
        }];
        let normalized = normalize_branch_snapshot("branch-1", &source);
        assert_eq!(normalized.len(), 1);
        assert!(normalized[0].is_branch_context);
        assert_eq!(normalized[0].step_index, -1);
        assert!(normalized[0].spawned_subagents.is_empty());
    }
}
