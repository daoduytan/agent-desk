//! Canonical chronological streaming timeline model and pure reducer shared
//! across `agent-desk-core`, `agent-desk-server`, and `agent-desk-app`.

use serde::{Deserialize, Serialize};

use crate::acp::{AcpToolStatus, AcpToolUpdate, AcpUpdateKind};

/// Maximum UTF-8 byte length retained for tool arguments in a live streaming turn.
pub const MAX_STREAMING_TOOL_ARGS_BYTES: usize = 16 * 1024;
/// Maximum UTF-8 byte length retained (tail-preserving) for live tool output.
pub const MAX_STREAMING_TOOL_OUTPUT_BYTES: usize = 32 * 1024;
/// Maximum number of chronological blocks retained in a single streaming turn.
pub const MAX_STREAMING_BLOCKS: usize = 128;

/// One tool call step tracked inside a [`StreamingBlock::ToolGroup`].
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

/// Chronological block rendered inside an active streaming turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum StreamingBlock {
    Thinking {
        id: String,
        text: String,
    },
    AssistantText {
        id: String,
        text: String,
    },
    ToolGroup {
        id: String,
        calls: Vec<StreamingToolCall>,
    },
}

/// Container holding chronological blocks and a monotonic ID sequence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamingTimeline {
    pub blocks: Vec<StreamingBlock>,
    pub next_seq: u64,
}

impl StreamingTimeline {
    /// Applies one streaming update into `self.blocks`.
    pub fn apply_update(&mut self, kind: AcpUpdateKind, text: &str, tool: Option<&AcpToolUpdate>) {
        apply_streaming_update(&mut self.blocks, &mut self.next_seq, kind, text, tool);
    }
}

/// Truncates `input` from the end so its UTF-8 byte length is at most `max_bytes`.
/// Returns `(truncated_string, was_truncated)`.
pub fn truncate_head_utf8(input: &str, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    (input[..end].to_string(), true)
}

/// Keeps the trailing UTF-8 tail of `input` up to `max_bytes` bytes.
/// Returns `(truncated_tail, was_truncated)`.
pub fn truncate_tail_utf8(input: &str, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_string(), false);
    }
    let mut start = input.len().saturating_sub(max_bytes);
    while start < input.len() && !input.is_char_boundary(start) {
        start = start.saturating_add(1);
    }
    (input[start..].to_string(), true)
}

fn next_id(next_seq: &mut u64, prefix: &str) -> String {
    *next_seq = next_seq.saturating_add(1);
    format!("{prefix}-{}", *next_seq)
}

fn push_bounded_block(blocks: &mut Vec<StreamingBlock>, block: StreamingBlock) {
    if blocks.len() >= MAX_STREAMING_BLOCKS {
        blocks.remove(0);
    }
    blocks.push(block);
}

fn finalize_prior_running_tools(blocks: &mut [StreamingBlock]) {
    for block in blocks.iter_mut() {
        if let StreamingBlock::ToolGroup { calls, .. } = block {
            for call in calls.iter_mut() {
                if call.status == AcpToolStatus::Running {
                    call.status = AcpToolStatus::Completed;
                }
            }
        }
    }
}

fn apply_output_to_call(call: &mut StreamingToolCall, output: &str, append: bool) {
    if output.is_empty() {
        return;
    }
    if append {
        call.output.push_str(output);
        if call.output.len() > MAX_STREAMING_TOOL_OUTPUT_BYTES {
            let (tail, truncated) =
                truncate_tail_utf8(&call.output, MAX_STREAMING_TOOL_OUTPUT_BYTES);
            call.output = tail;
            call.output_truncated = call.output_truncated || truncated;
        }
    } else {
        let (tail, truncated) = truncate_tail_utf8(output, MAX_STREAMING_TOOL_OUTPUT_BYTES);
        call.output = tail;
        call.output_truncated = truncated;
    }
}

fn apply_args_to_call(call: &mut StreamingToolCall, args: &str) {
    if args.is_empty() {
        return;
    }
    let (head, _) = truncate_head_utf8(args, MAX_STREAMING_TOOL_ARGS_BYTES);
    call.args = head;
}

fn update_existing_call(call: &mut StreamingToolCall, tool: &AcpToolUpdate) {
    let incoming_name = tool.tool_name.trim();
    if !incoming_name.is_empty() {
        call.tool_name = incoming_name.to_string();
    }
    let incoming_title = tool.title.trim();
    let existing_title = call.title.trim();
    let effective_name = if !incoming_name.is_empty() {
        incoming_name
    } else {
        call.tool_name.trim()
    };
    let is_bare_name_downgrade = !existing_title.is_empty()
        && !effective_name.is_empty()
        && incoming_title == effective_name
        && existing_title != effective_name;
    if !incoming_title.is_empty()
        && (!tool.output_append || existing_title.is_empty())
        && !is_bare_name_downgrade
    {
        call.title = incoming_title.to_string();
    }
    match tool.status {
        AcpToolStatus::Completed | AcpToolStatus::Failed => {
            call.status = tool.status;
        }
        AcpToolStatus::Running => {
            if call.status == AcpToolStatus::Running {
                call.status = AcpToolStatus::Running;
            }
        }
    }
    apply_args_to_call(call, &tool.args);
    apply_output_to_call(call, &tool.output, tool.output_append);
}

fn find_upstream_call_mut<'a>(
    blocks: &'a mut [StreamingBlock],
    tool_call_id: &str,
) -> Option<&'a mut StreamingToolCall> {
    for block in blocks.iter_mut().rev() {
        if let StreamingBlock::ToolGroup { calls, .. } = block {
            for call in calls.iter_mut().rev() {
                if call.has_upstream_id && call.id == tool_call_id {
                    return Some(call);
                }
            }
        }
    }
    None
}

fn build_new_call(
    id: String,
    has_upstream_id: bool,
    text: &str,
    tool: Option<&AcpToolUpdate>,
) -> StreamingToolCall {
    let tool_name = tool
        .map(|t| t.tool_name.trim().to_string())
        .unwrap_or_default();
    let title = tool
        .map(|t| t.title.trim())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        })
        .or_else(|| (!tool_name.is_empty()).then_some(tool_name.as_str()))
        .unwrap_or("Tool step")
        .to_string();
    let status = tool.map_or(AcpToolStatus::Running, |t| t.status);
    let mut call = StreamingToolCall {
        id,
        has_upstream_id,
        tool_name,
        title,
        status,
        args: String::new(),
        output: String::new(),
        output_truncated: false,
    };
    if let Some(t) = tool {
        apply_args_to_call(&mut call, &t.args);
        apply_output_to_call(&mut call, &t.output, t.output_append);
    }
    call
}

/// Applies one streaming update event to a chronological block list.
pub fn apply_streaming_update(
    blocks: &mut Vec<StreamingBlock>,
    next_seq: &mut u64,
    kind: AcpUpdateKind,
    text: &str,
    tool: Option<&AcpToolUpdate>,
) {
    match kind {
        AcpUpdateKind::AgentThoughtChunk => {
            if text.is_empty() {
                return;
            }
            if let Some(StreamingBlock::Thinking { text: buf, .. }) = blocks.last_mut() {
                buf.push_str(text);
                return;
            }
            finalize_prior_running_tools(blocks);
            let id = next_id(next_seq, "think");
            push_bounded_block(
                blocks,
                StreamingBlock::Thinking {
                    id,
                    text: text.to_string(),
                },
            );
        }
        AcpUpdateKind::AgentMessageChunk => {
            if text.is_empty() {
                return;
            }
            if let Some(StreamingBlock::AssistantText { text: buf, .. }) = blocks.last_mut() {
                buf.push_str(text);
                return;
            }
            finalize_prior_running_tools(blocks);
            let id = next_id(next_seq, "text");
            push_bounded_block(
                blocks,
                StreamingBlock::AssistantText {
                    id,
                    text: text.to_string(),
                },
            );
        }
        AcpUpdateKind::ToolActivity => {
            if let Some(tool_update) = tool {
                let upstream_id = tool_update.tool_call_id.trim();
                if !upstream_id.is_empty() {
                    if let Some(existing) = find_upstream_call_mut(blocks, upstream_id) {
                        update_existing_call(existing, tool_update);
                        return;
                    }
                    let call =
                        build_new_call(upstream_id.to_string(), true, text, Some(tool_update));
                    if let Some(StreamingBlock::ToolGroup { calls, .. }) = blocks.last_mut() {
                        calls.push(call);
                    } else {
                        let id = next_id(next_seq, "tools");
                        push_bounded_block(
                            blocks,
                            StreamingBlock::ToolGroup {
                                id,
                                calls: vec![call],
                            },
                        );
                    }
                    return;
                }
            }

            let label = tool
                .map(|t| t.title.trim())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let trimmed = text.trim();
                    (!trimmed.is_empty()).then_some(trimmed)
                })
                .unwrap_or("");
            if label.is_empty() {
                return;
            }

            if let Some(StreamingBlock::ToolGroup { calls, .. }) = blocks.last_mut() {
                if let Some(last_call) = calls.last_mut()
                    && !last_call.has_upstream_id
                {
                    if last_call.title == label {
                        if let Some(t) = tool {
                            update_existing_call(last_call, t);
                        }
                        return;
                    }
                    if last_call.status == AcpToolStatus::Running {
                        last_call.status = AcpToolStatus::Completed;
                    }
                }
                let id = next_id(next_seq, "anon");
                calls.push(build_new_call(id, false, label, tool));
            } else {
                let call_id = next_id(next_seq, "anon");
                let group_id = next_id(next_seq, "tools");
                push_bounded_block(
                    blocks,
                    StreamingBlock::ToolGroup {
                        id: group_id,
                        calls: vec![build_new_call(call_id, false, label, tool)],
                    },
                );
            }
        }
        AcpUpdateKind::OtherSummary => {}
    }
}

/// Computes up to 4 `(tool_name, count)` summary badges for a streaming tool group,
/// preserving first-seen order.
pub fn streaming_tool_group_badges(calls: &[StreamingToolCall]) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    for call in calls {
        let label = if call.tool_name.trim().is_empty() {
            "tool"
        } else {
            call.tool_name.trim()
        };
        if let Some((_, count)) = out.iter_mut().find(|(name, _)| name == label) {
            *count = count.saturating_add(1);
        } else {
            out.push((label.to_string(), 1));
        }
    }
    out.truncate(4);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::{AcpToolStatus, AcpToolUpdate, AcpUpdateKind};
    use serde_json::json;

    #[test]
    fn interleaved_thinking_text_tools_preserves_chronological_order_and_auto_completes() {
        let mut blocks = Vec::new();
        let mut seq = 0u64;

        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::AgentThoughtChunk,
            "step 1",
            None,
        );
        let t1 = AcpToolUpdate {
            tool_call_id: "t1".to_string(),
            tool_name: "run_command".to_string(),
            title: "run_command: cargo test".to_string(),
            status: AcpToolStatus::Running,
            args: "{\"command\":\"cargo test\"}".to_string(),
            output: String::new(),
            output_append: false,
        };
        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::ToolActivity,
            "run_command: cargo test",
            Some(&t1),
        );
        let t2 = AcpToolUpdate {
            tool_call_id: "t2".to_string(),
            tool_name: "read_file".to_string(),
            title: "read_file: Cargo.toml".to_string(),
            status: AcpToolStatus::Running,
            ..AcpToolUpdate::default()
        };
        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::ToolActivity,
            "read_file: Cargo.toml",
            Some(&t2),
        );
        let t1_delta = AcpToolUpdate {
            tool_call_id: "t1".to_string(),
            tool_name: "run_command".to_string(),
            title: String::new(),
            status: AcpToolStatus::Running,
            args: String::new(),
            output: "ok\n".to_string(),
            output_append: true,
        };
        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::ToolActivity,
            "ok",
            Some(&t1_delta),
        );
        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::AgentMessageChunk,
            "Found it.",
            None,
        );
        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::AgentThoughtChunk,
            "step 2",
            None,
        );

        assert_eq!(blocks.len(), 4);
        match &blocks[0] {
            StreamingBlock::Thinking { text, .. } => assert_eq!(text, "step 1"),
            other => panic!("expected Thinking, got {other:?}"),
        }
        match &blocks[1] {
            StreamingBlock::ToolGroup { calls, .. } => {
                assert_eq!(calls.len(), 2);
                assert_eq!(calls[0].id, "t1");
                assert_eq!(calls[0].status, AcpToolStatus::Completed);
                assert_eq!(calls[0].output, "ok\n");
                assert_eq!(calls[1].id, "t2");
                assert_eq!(calls[1].status, AcpToolStatus::Completed);
            }
            other => panic!("expected ToolGroup, got {other:?}"),
        }
        match &blocks[2] {
            StreamingBlock::AssistantText { text, .. } => assert_eq!(text, "Found it."),
            other => panic!("expected AssistantText, got {other:?}"),
        }
        match &blocks[3] {
            StreamingBlock::Thinking { text, .. } => assert_eq!(text, "step 2"),
            other => panic!("expected Thinking, got {other:?}"),
        }
    }

    #[test]
    fn late_failed_update_overrides_auto_completed_tool_by_id() {
        let mut blocks = Vec::new();
        let mut seq = 0u64;

        let t1 = AcpToolUpdate {
            tool_call_id: "t1".to_string(),
            tool_name: "run_command".to_string(),
            title: "run_command: false".to_string(),
            status: AcpToolStatus::Running,
            ..AcpToolUpdate::default()
        };
        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::ToolActivity,
            "run_command: false",
            Some(&t1),
        );
        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::AgentMessageChunk,
            "Checking failure...",
            None,
        );
        let late_fail = AcpToolUpdate {
            tool_call_id: "t1".to_string(),
            status: AcpToolStatus::Failed,
            output: "exit 1".to_string(),
            output_append: false,
            ..AcpToolUpdate::default()
        };
        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::ToolActivity,
            "",
            Some(&late_fail),
        );

        assert_eq!(blocks.len(), 2);
        match &blocks[0] {
            StreamingBlock::ToolGroup { calls, .. } => {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].status, AcpToolStatus::Failed);
                assert_eq!(calls[0].output, "exit 1");
            }
            other => panic!("expected ToolGroup, got {other:?}"),
        }
    }

    #[test]
    fn output_append_does_not_clobber_rich_title_and_truncates_utf8_tail_safely() {
        let mut blocks = Vec::new();
        let mut seq = 0u64;

        let start = AcpToolUpdate {
            tool_call_id: "cmd-1".to_string(),
            tool_name: "run_command".to_string(),
            title: "run_command: cargo test".to_string(),
            status: AcpToolStatus::Running,
            ..AcpToolUpdate::default()
        };
        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::ToolActivity,
            "Đang chạy lệnh: cargo test",
            Some(&start),
        );

        let chunk = "Tiếng Việt 🚀\n".repeat(3000);
        assert!(chunk.len() > MAX_STREAMING_TOOL_OUTPUT_BYTES);
        let delta = AcpToolUpdate {
            tool_call_id: "cmd-1".to_string(),
            tool_name: "run_command".to_string(),
            title: String::new(),
            status: AcpToolStatus::Running,
            output: chunk,
            output_append: true,
            ..AcpToolUpdate::default()
        };
        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::ToolActivity,
            "Tiếng Việt 🚀",
            Some(&delta),
        );

        match &blocks[0] {
            StreamingBlock::ToolGroup { calls, .. } => {
                assert_eq!(calls[0].title, "run_command: cargo test");
                assert!(calls[0].output.len() <= MAX_STREAMING_TOOL_OUTPUT_BYTES);
                assert!(calls[0].output_truncated);
                assert!(calls[0].output.ends_with("Tiếng Việt 🚀\n"));
                assert!(std::str::from_utf8(calls[0].output.as_bytes()).is_ok());
            }
            other => panic!("expected ToolGroup, got {other:?}"),
        }
    }

    #[test]
    fn anonymous_tool_fallback_dedupes_same_title_and_completes_previous_spinner() {
        let mut blocks = Vec::new();
        let mut seq = 0u64;

        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::ToolActivity,
            "Read a.rs",
            None,
        );
        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::ToolActivity,
            "Read a.rs",
            None,
        );
        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::ToolActivity,
            "Read b.rs",
            None,
        );

        assert_eq!(blocks.len(), 1);
        match &blocks[0] {
            StreamingBlock::ToolGroup { calls, .. } => {
                assert_eq!(calls.len(), 2);
                assert_eq!(calls[0].title, "Read a.rs");
                assert!(!calls[0].has_upstream_id);
                assert_eq!(calls[0].status, AcpToolStatus::Completed);
                assert_eq!(calls[1].title, "Read b.rs");
                assert!(!calls[1].has_upstream_id);
                assert_eq!(calls[1].status, AcpToolStatus::Running);
            }
            other => panic!("expected ToolGroup, got {other:?}"),
        }
    }

    #[test]
    fn other_summary_does_not_create_block_and_max_blocks_is_bounded() {
        let mut blocks = Vec::new();
        let mut seq = 0u64;

        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::OtherSummary,
            "Working...",
            None,
        );
        assert!(blocks.is_empty());

        for i in 0..(MAX_STREAMING_BLOCKS + 10) {
            let kind = if i % 2 == 0 {
                AcpUpdateKind::AgentThoughtChunk
            } else {
                AcpUpdateKind::AgentMessageChunk
            };
            apply_streaming_update(&mut blocks, &mut seq, kind, &format!("b{i}"), None);
        }
        assert!(blocks.len() <= MAX_STREAMING_BLOCKS);
    }

    #[test]
    fn streaming_block_serializes_with_camel_case_kind_tag() {
        let thinking = serde_json::to_value(StreamingBlock::Thinking {
            id: "think-1".to_string(),
            text: "hmm".to_string(),
        })
        .unwrap();
        assert_eq!(
            thinking,
            json!({ "kind": "thinking", "id": "think-1", "text": "hmm" })
        );

        let text = serde_json::to_value(StreamingBlock::AssistantText {
            id: "text-2".to_string(),
            text: "hello".to_string(),
        })
        .unwrap();
        assert_eq!(
            text,
            json!({ "kind": "assistantText", "id": "text-2", "text": "hello" })
        );

        let group = serde_json::to_value(StreamingBlock::ToolGroup {
            id: "tools-3".to_string(),
            calls: vec![StreamingToolCall {
                id: "tc-1".to_string(),
                has_upstream_id: true,
                tool_name: "run_command".to_string(),
                title: "run_command: ls".to_string(),
                status: AcpToolStatus::Running,
                args: String::new(),
                output: String::new(),
                output_truncated: false,
            }],
        })
        .unwrap();
        assert_eq!(
            group,
            json!({
                "kind": "toolGroup",
                "id": "tools-3",
                "calls": [{
                    "id": "tc-1",
                    "hasUpstreamId": true,
                    "toolName": "run_command",
                    "title": "run_command: ls",
                    "status": "running",
                }]
            })
        );
    }

    #[test]
    fn completion_update_with_bare_tool_name_does_not_clobber_rich_existing_title() {
        let mut blocks = Vec::new();
        let mut seq = 0u64;

        let start = AcpToolUpdate {
            tool_call_id: "tc-1".to_string(),
            tool_name: "read".to_string(),
            title: "Read Cargo.toml".to_string(),
            status: AcpToolStatus::Running,
            ..AcpToolUpdate::default()
        };
        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::ToolActivity,
            "Read Cargo.toml",
            Some(&start),
        );

        let complete_bare = AcpToolUpdate {
            tool_call_id: "tc-1".to_string(),
            tool_name: "read".to_string(),
            title: "read".to_string(),
            status: AcpToolStatus::Completed,
            output: "[workspace]".to_string(),
            output_append: false,
            ..AcpToolUpdate::default()
        };
        apply_streaming_update(
            &mut blocks,
            &mut seq,
            AcpUpdateKind::ToolActivity,
            "",
            Some(&complete_bare),
        );

        match &blocks[0] {
            StreamingBlock::ToolGroup { calls, .. } => {
                assert_eq!(calls[0].title, "Read Cargo.toml");
                assert_eq!(calls[0].status, AcpToolStatus::Completed);
                assert_eq!(calls[0].output, "[workspace]");
            }
            other => panic!("expected ToolGroup, got {other:?}"),
        }
    }
}
