//! Pure conversions between Codex app-server payloads and agent-desk events.

use std::fs;

use serde_json::{Value, json};

use crate::acp::AcpEvent;
use crate::acp::wire::{
    AcpToolStatus, AcpToolUpdate, AcpUpdateKind, PendingPermissionInfo, build_acp_prompt_text,
};
use crate::attachments::{
    ATTACHMENT_KIND_UPLOAD, MAX_IMAGE_ATTACHMENT_BYTES, MAX_TEXT_ATTACHMENT_BYTES,
    ResolvedPromptAttachment,
};
use crate::models::CoreError;
use crate::questions::{AskQuestionAnswer, AskQuestionItem};

/// Validates that `path` is an existing regular file within `max_bytes`.
fn check_attachment_file(path: &std::path::Path, max_bytes: usize) -> Result<(), CoreError> {
    let meta = fs::metadata(path).map_err(|err| {
        CoreError::Acp(format!(
            "failed to read attachment {}: {err}",
            path.display()
        ))
    })?;
    if !meta.is_file() {
        return Err(CoreError::Acp(format!(
            "attachment {} is not a regular file",
            path.display()
        )));
    }
    if meta.len() > max_bytes as u64 {
        return Err(CoreError::Acp(format!(
            "attachment {} exceeds the {} byte limit",
            path.display(),
            max_bytes
        )));
    }
    Ok(())
}

/// Builds `turn/start` input items for Codex (`text` + `localImage`).
pub fn build_turn_input(
    prompt: &str,
    attachments: &[ResolvedPromptAttachment],
) -> Result<Vec<Value>, CoreError> {
    let mut text = build_acp_prompt_text(prompt, attachments);
    let mut image_paths: Vec<String> = Vec::new();

    for item in attachments {
        let att = &item.attachment;
        if att.is_image {
            check_attachment_file(&item.abs_path, MAX_IMAGE_ATTACHMENT_BYTES)?;
            image_paths.push(item.abs_path.to_string_lossy().to_string());
            continue;
        }
        if att.kind.as_str() == ATTACHMENT_KIND_UPLOAD {
            check_attachment_file(&item.abs_path, MAX_TEXT_ATTACHMENT_BYTES)?;
            let bytes = fs::read(&item.abs_path).map_err(|err| {
                CoreError::Acp(format!(
                    "failed to read attachment {}: {err}",
                    item.abs_path.display()
                ))
            })?;
            if bytes.contains(&0x00) {
                return Err(CoreError::Acp(format!(
                    "uploaded attachment {:?} contains NUL bytes",
                    att.name
                )));
            }
            let content = std::str::from_utf8(&bytes).map_err(|_| {
                CoreError::Acp(format!(
                    "uploaded attachment {:?} is not valid UTF-8 text",
                    att.name
                ))
            })?;
            text.push_str("\n\nAttached file: ");
            text.push_str(att.name.trim());
            text.push_str("\n```\n");
            text.push_str(content);
            text.push_str("\n```");
        }
    }

    let mut items = Vec::with_capacity(image_paths.len() + 1);
    if !text.trim().is_empty() {
        items.push(json!({ "type": "text", "text": text }));
    }
    for path in image_paths {
        items.push(json!({ "type": "localImage", "path": path }));
    }
    if items.is_empty() {
        return Err(CoreError::Acp("prompt must not be empty".to_string()));
    }
    Ok(items)
}

fn update_event(session_id: &str, kind: AcpUpdateKind, text: String) -> Option<AcpEvent> {
    let preserve_whitespace = matches!(
        kind,
        AcpUpdateKind::AgentMessageChunk | AcpUpdateKind::AgentThoughtChunk
    );
    let empty = if preserve_whitespace {
        text.is_empty()
    } else {
        text.trim().is_empty()
    };
    if empty {
        None
    } else {
        Some(AcpEvent::Update {
            session_id: session_id.to_string(),
            kind,
            text,
            tool: None,
        })
    }
}

fn tool_update_event(session_id: &str, text: String, tool: AcpToolUpdate) -> Option<AcpEvent> {
    if text.trim().is_empty() && tool.tool_call_id.trim().is_empty() && tool.title.trim().is_empty()
    {
        return None;
    }
    Some(AcpEvent::Update {
        session_id: session_id.to_string(),
        kind: AcpUpdateKind::ToolActivity,
        text,
        tool: Some(tool),
    })
}

fn extract_codex_item_id(params: &Value, item: Option<&Value>) -> String {
    item.and_then(|v| v.get("id"))
        .or_else(|| params.get("itemId"))
        .or_else(|| params.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

fn format_codex_tool_item(
    item: &Value,
    exit_code: Option<i64>,
) -> Option<(String, String, String, String)> {
    let item_type = item.get("type").and_then(Value::as_str)?;
    match item_type {
        "commandExecution" => {
            let command = item
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if command.is_empty() {
                return None;
            }
            let exit_suffix = exit_code
                .filter(|&code| code != 0)
                .map(|code| format!(" (exit {code})"))
                .unwrap_or_default();
            let text = format!("Running command: {command}");
            let title = format!("run_command: {command}{exit_suffix}");
            let args = serde_json::to_string(&json!({ "command": command })).unwrap_or_default();
            Some((text, "run_command".to_string(), title, args))
        }
        "fileChange" => {
            let paths: Vec<&str> = item
                .get("changes")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| c.get("path").and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let (text, title) = if paths.is_empty() {
                ("Editing file".to_string(), "file_change".to_string())
            } else {
                let joined = paths.join(", ");
                (
                    format!("Editing files: {joined}"),
                    format!("file_change: {joined}"),
                )
            };
            let args = if paths.is_empty() {
                String::new()
            } else {
                serde_json::to_string(&json!({ "paths": paths })).unwrap_or_default()
            };
            Some((text, "file_change".to_string(), title, args))
        }
        "mcpToolCall" => {
            let server = item
                .get("server")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let tool = item
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let tool_name = match (server.is_empty(), tool.is_empty()) {
                (true, true) => return None,
                (false, true) => server.to_string(),
                (true, false) => tool.to_string(),
                (false, false) => format!("{server}.{tool}"),
            };
            let text = format!("Calling {tool_name}");
            let args = item
                .get("arguments")
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::to_string_pretty(v).ok())
                .unwrap_or_default();
            Some((text, tool_name.clone(), tool_name, args))
        }
        "webSearch" => {
            let query = item
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if query.is_empty() {
                return None;
            }
            let text = format!("Web search: {query}");
            let title = format!("web_search: {query}");
            let args = serde_json::to_string(&json!({ "query": query })).unwrap_or_default();
            Some((text, "web_search".to_string(), title, args))
        }
        "plan" => Some((
            "Planning".to_string(),
            "plan".to_string(),
            "plan".to_string(),
            String::new(),
        )),
        _ => None,
    }
}

fn extract_codex_item_output(item: &Value) -> String {
    for key in ["aggregatedOutput", "output", "result"] {
        if let Some(val) = item.get(key) {
            match val {
                Value::String(s) if !s.is_empty() => return s.clone(),
                Value::Null | Value::String(_) => {}
                other => {
                    if let Ok(s) = serde_json::to_string_pretty(other)
                        && !s.trim().is_empty()
                    {
                        return s;
                    }
                }
            }
        }
    }
    if let Some(err_msg) = item
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return err_msg.to_string();
    }
    String::new()
}

/// Maps a Codex streaming notification to an [`AcpEvent::Update`].
pub fn map_update_notification(session_id: &str, method: &str, params: &Value) -> Option<AcpEvent> {
    let delta = || {
        params
            .get("delta")
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    match method {
        "item/agentMessage/delta" => {
            update_event(session_id, AcpUpdateKind::AgentMessageChunk, delta()?)
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            update_event(session_id, AcpUpdateKind::AgentThoughtChunk, delta()?)
        }
        "item/commandExecution/outputDelta" | "item/fileChange/outputDelta" => {
            let raw_delta = delta()?;
            if raw_delta.is_empty() {
                return None;
            }
            let item_id = extract_codex_item_id(params, None);
            let trimmed = raw_delta
                .lines()
                .rev()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or("")
                .to_string();
            if item_id.is_empty() && trimmed.is_empty() {
                return None;
            }
            let tool_name = if method == "item/fileChange/outputDelta" {
                "file_change"
            } else {
                "run_command"
            };
            let title = if item_id.is_empty() {
                trimmed.clone()
            } else {
                String::new()
            };
            tool_update_event(
                session_id,
                trimmed,
                AcpToolUpdate {
                    tool_call_id: item_id,
                    tool_name: tool_name.to_string(),
                    title,
                    status: AcpToolStatus::Running,
                    args: String::new(),
                    output: raw_delta,
                    output_append: true,
                },
            )
        }
        "item/started" => {
            let item = params.get("item")?;
            let (text, tool_name, title, args) = format_codex_tool_item(item, None)?;
            let item_id = extract_codex_item_id(params, Some(item));
            tool_update_event(
                session_id,
                text,
                AcpToolUpdate {
                    tool_call_id: item_id,
                    tool_name,
                    title,
                    status: AcpToolStatus::Running,
                    args,
                    output: String::new(),
                    output_append: false,
                },
            )
        }
        "item/completed" => {
            let item = params.get("item")?;
            let item_type = item.get("type").and_then(Value::as_str)?;
            let fallback_tool_name = match item_type {
                "commandExecution" => Some("run_command"),
                "fileChange" => Some("file_change"),
                "mcpToolCall" => Some(""),
                "webSearch" => Some("web_search"),
                "plan" => Some("plan"),
                _ => None,
            }?;
            let exit_code = item
                .get("exitCode")
                .or_else(|| item.get("exit_code"))
                .and_then(Value::as_i64);
            let item_id = extract_codex_item_id(params, Some(item));
            let (tool_name, title, args) =
                if let Some((_, name, title, args)) = format_codex_tool_item(item, exit_code) {
                    (name, title, args)
                } else if !item_id.is_empty() {
                    (fallback_tool_name.to_string(), String::new(), String::new())
                } else {
                    return None;
                };
            let raw_status = item
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let is_failed = matches!(
                raw_status.as_str(),
                "failed" | "declined" | "error" | "cancelled" | "canceled" | "interrupted"
            ) || (item_type == "commandExecution"
                && exit_code.is_some_and(|code| code != 0));
            let status = if is_failed {
                AcpToolStatus::Failed
            } else {
                AcpToolStatus::Completed
            };
            let output = extract_codex_item_output(item);
            tool_update_event(
                session_id,
                String::new(),
                AcpToolUpdate {
                    tool_call_id: item_id,
                    tool_name,
                    title,
                    status,
                    args,
                    output,
                    output_append: false,
                },
            )
        }
        _ => None,
    }
}

/// Extracts `threadId` from a Codex notification or request payload.
pub fn thread_id_from_params(params: &Value) -> Option<String> {
    params
        .get("threadId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Parsed outcome of a `turn/completed` notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnCompletedInfo {
    pub cancelled: bool,
    pub error: Option<String>,
}

/// Parses a Codex `thread/tokenUsage/updated` notification payload into an
/// exact [`SessionContextUsage`] snapshot using `tokenUsage.total`.
pub fn parse_token_usage_notification(
    params: &Value,
    model: &str,
) -> Option<crate::context_usage::SessionContextUsage> {
    use crate::context_usage::{
        ContextUsageSource, SessionContextUsage, lookup_model_context_window,
    };

    let token_usage = params.get("tokenUsage")?;
    let total = token_usage.get("total")?;

    let read_u64 = |obj: &Value, key: &str| -> u64 {
        obj.get(key)
            .and_then(Value::as_i64)
            .filter(|&v| v >= 0)
            .map(|v| v as u64)
            .unwrap_or(0)
    };

    let input_tokens = read_u64(total, "inputTokens");
    let output_tokens = read_u64(total, "outputTokens");
    let reasoning_tokens = read_u64(total, "reasoningOutputTokens");
    let cache_read_tokens = read_u64(total, "cachedInputTokens");
    let reported_total = read_u64(total, "totalTokens");
    let total_tokens = if reported_total > 0 {
        reported_total
    } else {
        input_tokens
            .saturating_add(output_tokens)
            .saturating_add(reasoning_tokens)
    };

    let model_trimmed = model.trim();
    let model_opt = (!model_trimmed.is_empty()).then(|| model_trimmed.to_string());
    let context_window_limit = token_usage
        .get("modelContextWindow")
        .and_then(Value::as_i64)
        .filter(|&v| v > 0)
        .map(|v| v as u64)
        .or_else(|| model_opt.as_deref().and_then(lookup_model_context_window));

    Some(SessionContextUsage {
        source: ContextUsageSource::Exact,
        input_tokens,
        output_tokens,
        reasoning_tokens,
        cache_read_tokens,
        total_tokens,
        context_window_limit,
        model: model_opt,
        updated_at_ms: None,
    })
}

/// Parses `turn/completed` params.
pub fn parse_turn_completed(params: &Value) -> TurnCompletedInfo {
    let turn = params.get("turn");
    let status = turn
        .and_then(|t| t.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let cancelled = status == "interrupted";
    let error = if status == "failed" {
        let message = turn
            .and_then(|t| t.get("error"))
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Codex turn failed");
        Some(message.to_string())
    } else {
        None
    };
    TurnCompletedInfo { cancelled, error }
}

/// Kind of Codex interactive server request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalKind {
    Command,
    FileChange,
    Permissions,
    UserInput { question_ids: Vec<String> },
}

/// Parsed Codex approval request ready to register as a pending permission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApproval {
    pub info: PendingPermissionInfo,
    pub kind: ApprovalKind,
    pub raw_permissions: Value,
}

/// Parses one of the four Codex approval server requests into a permission.
pub fn parse_approval_request(
    method: &str,
    params: &Value,
    perm_id: &str,
    app_session_id: &str,
    now_ms: i64,
) -> Option<PendingApproval> {
    thread_id_from_params(params)?;
    let text = |key: &str| {
        params
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };

    let (tool_name, summary, args, kind, raw_permissions, questions) = match method {
        "item/commandExecution/requestApproval" => {
            let command = text("command");
            let cwd = text("cwd");
            let reason = text("reason");
            let summary = command
                .clone()
                .or_else(|| reason.clone())
                .unwrap_or_else(|| "Allow command execution".to_string());
            (
                "run_command".to_string(),
                summary,
                json!({ "command": command, "cwd": cwd, "reason": reason }),
                ApprovalKind::Command,
                json!({}),
                Vec::new(),
            )
        }
        "item/fileChange/requestApproval" => {
            let grant_root = text("grantRoot");
            let reason = text("reason");
            let summary = reason
                .clone()
                .or_else(|| grant_root.clone())
                .unwrap_or_else(|| "Allow file edits".to_string());
            (
                "file_change".to_string(),
                summary,
                json!({ "grantRoot": grant_root, "reason": reason }),
                ApprovalKind::FileChange,
                json!({}),
                Vec::new(),
            )
        }
        "item/permissions/requestApproval" => {
            let cwd = text("cwd");
            let reason = text("reason");
            let raw_permissions = params
                .get("permissions")
                .cloned()
                .filter(|v| !v.is_null())
                .unwrap_or_else(|| json!({}));
            let summary = reason
                .clone()
                .unwrap_or_else(|| "Grant additional permissions".to_string());
            (
                "request_permissions".to_string(),
                summary,
                json!({ "cwd": cwd, "reason": reason }),
                ApprovalKind::Permissions,
                raw_permissions,
                Vec::new(),
            )
        }
        "item/tool/requestUserInput" => {
            let raw_questions = params.get("questions").and_then(Value::as_array)?;
            let mut questions = Vec::new();
            let mut question_ids = Vec::new();
            for q in raw_questions {
                let id = q
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let question_text = q
                    .get("question")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        q.get("header")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or("")
                    .to_string();
                let options: Vec<String> = q
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|o| {
                                o.get("label")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if id.is_empty() && question_text.is_empty() {
                    continue;
                }
                question_ids.push(id);
                questions.push(AskQuestionItem {
                    question: question_text,
                    options,
                    is_multi_select: false,
                });
            }
            if questions.is_empty() {
                return None;
            }
            let summary = questions[0].question.clone();
            (
                "ask_question".to_string(),
                summary,
                json!({ "questions": raw_questions }),
                ApprovalKind::UserInput { question_ids },
                json!({}),
                questions,
            )
        }
        _ => return None,
    };

    let args_json = serde_json::to_string(&args).unwrap_or_else(|_| "{}".to_string());
    Some(PendingApproval {
        info: PendingPermissionInfo {
            id: perm_id.to_string(),
            session_id: app_session_id.to_string(),
            tool_name,
            summary,
            args_json,
            created_at_ms: now_ms,
            questions,
            parent_session_id: None,
            subagent_name: None,
        },
        kind,
        raw_permissions,
    })
}

/// Builds the Codex response payload for an approval request.
pub fn build_approval_response(
    kind: &ApprovalKind,
    raw_permissions: &Value,
    questions: &[AskQuestionItem],
    allow: bool,
    auto_answers: Option<&[AskQuestionAnswer]>,
) -> Value {
    match kind {
        ApprovalKind::Command | ApprovalKind::FileChange => {
            if allow {
                json!({ "decision": "accept" })
            } else {
                json!({ "decision": "decline" })
            }
        }
        ApprovalKind::Permissions => {
            if allow {
                json!({ "permissions": raw_permissions, "scope": "turn" })
            } else {
                json!({ "permissions": {}, "scope": "turn" })
            }
        }
        ApprovalKind::UserInput { question_ids } => {
            if !allow {
                return json!({ "answers": {} });
            }
            let mut answers = serde_json::Map::new();
            for (idx, qid) in question_ids.iter().enumerate() {
                let label = auto_answers
                    .and_then(|items| items.get(idx))
                    .and_then(|ans| ans.selected_options.first())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        questions
                            .get(idx)
                            .and_then(|q| q.options.first())
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                    });
                let labels: Vec<String> = label.into_iter().collect();
                answers.insert(qid.clone(), json!({ "answers": labels }));
            }
            json!({ "answers": Value::Object(answers) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::PromptAttachment;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "agent_desk_codex_convert_{label}_{}_{unique}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn resolved_attachment(
        path: PathBuf,
        kind: &str,
        name: &str,
        is_image: bool,
    ) -> ResolvedPromptAttachment {
        ResolvedPromptAttachment {
            attachment: PromptAttachment {
                id: format!("att-{name}"),
                kind: kind.to_string(),
                name: name.to_string(),
                rel_path: String::new(),
                mime_type: "text/plain".to_string(),
                size_bytes: 0,
                is_image,
            },
            abs_path: path,
        }
    }

    #[test]
    fn build_turn_input_maps_images_to_local_image_and_embeds_text_files() {
        let temp = TempDir::new("input");
        let image_path = temp.path().join("shot.png");
        let text_path = temp.path().join("notes.md");
        fs::write(&image_path, b"fake-png").unwrap();
        fs::write(&text_path, b"# Notes\nhello").unwrap();

        let attachments = vec![
            resolved_attachment(image_path.clone(), "upload", "shot.png", true),
            resolved_attachment(text_path, "upload", "notes.md", false),
        ];
        let items = build_turn_input("hello", &attachments).expect("build input");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["type"], "text");
        let text = items[0]["text"].as_str().expect("text string");
        assert!(text.contains("hello"), "{text}");
        assert!(text.contains("notes.md"), "{text}");
        assert!(text.contains("# Notes"), "{text}");
        assert_eq!(items[1]["type"], "localImage");
        assert_eq!(items[1]["path"], image_path.display().to_string());
    }

    #[test]
    fn build_turn_input_errors_on_missing_attachment_file() {
        let temp = TempDir::new("missing");
        let missing = temp.path().join("missing.md");
        let attachments = vec![resolved_attachment(missing, "upload", "missing.md", false)];
        let err = build_turn_input("hello", &attachments).expect_err("missing file");
        assert!(err.to_string().contains("attachment"), "{err}");

        let missing_image = temp.path().join("missing.png");
        let images = vec![resolved_attachment(
            missing_image,
            "upload",
            "missing.png",
            true,
        )];
        let err = build_turn_input("hello", &images).expect_err("missing image");
        assert!(err.to_string().contains("attachment"), "{err}");
    }

    #[test]
    fn map_update_notification_handles_message_reasoning_and_tool_updates() {
        let msg = map_update_notification(
            "codex-th-1",
            "item/agentMessage/delta",
            &json!({ "threadId": "th-1", "delta": "Xin " }),
        )
        .expect("message update");
        assert_eq!(
            msg,
            AcpEvent::Update {
                session_id: "codex-th-1".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Xin ".to_string(),
                tool: None,
            }
        );

        for method in [
            "item/reasoning/summaryTextDelta",
            "item/reasoning/textDelta",
        ] {
            let update = map_update_notification(
                "codex-th-1",
                method,
                &json!({ "threadId": "th-1", "delta": "suy nghĩ" }),
            )
            .expect("reasoning update");
            assert!(matches!(
                update,
                AcpEvent::Update {
                    kind: AcpUpdateKind::AgentThoughtChunk,
                    ..
                }
            ));
        }

        let cmd = map_update_notification(
            "codex-th-1",
            "item/started",
            &json!({ "item": { "id": "i1", "type": "commandExecution", "command": "cargo test" } }),
        )
        .expect("command update");
        match cmd {
            AcpEvent::Update {
                kind: AcpUpdateKind::ToolActivity,
                text,
                ..
            } => {
                assert_eq!(text, "Running command: cargo test");
            }
            other => panic!("unexpected {other:?}"),
        }

        let file = map_update_notification(
            "codex-th-1",
            "item/started",
            &json!({ "item": { "type": "fileChange", "changes": [
                { "path": "src/a.rs" }, { "path": "src/b.rs" }
            ] } }),
        )
        .expect("file update");
        match file {
            AcpEvent::Update {
                kind: AcpUpdateKind::ToolActivity,
                text,
                ..
            } => {
                assert_eq!(text, "Editing files: src/a.rs, src/b.rs");
            }
            other => panic!("unexpected {other:?}"),
        }

        let mcp = map_update_notification(
            "codex-th-1",
            "item/started",
            &json!({ "item": { "type": "mcpToolCall", "server": "fs", "tool": "read" } }),
        )
        .expect("mcp update");
        match mcp {
            AcpEvent::Update { text, .. } => assert_eq!(text, "Calling fs.read"),
            other => panic!("unexpected {other:?}"),
        }

        let search = map_update_notification(
            "codex-th-1",
            "item/started",
            &json!({ "item": { "type": "webSearch", "query": "rust 2024" } }),
        )
        .expect("web search update");
        match search {
            AcpEvent::Update { text, .. } => assert_eq!(text, "Web search: rust 2024"),
            other => panic!("unexpected {other:?}"),
        }

        let out = map_update_notification(
            "codex-th-1",
            "item/commandExecution/outputDelta",
            &json!({ "delta": "line 1\n  done  \n" }),
        )
        .expect("output delta");
        match out {
            AcpEvent::Update {
                kind: AcpUpdateKind::ToolActivity,
                text,
                ..
            } => {
                assert_eq!(text, "done");
            }
            other => panic!("unexpected {other:?}"),
        }

        assert!(map_update_notification("codex-th-1", "turn/started", &json!({})).is_none());
    }

    #[test]
    fn map_update_notification_extracts_structured_codex_tools_and_item_completed() {
        let started = map_update_notification(
            "codex-th-1",
            "item/started",
            &json!({
                "item": { "id": "cmd-1", "type": "commandExecution", "command": "cargo test" }
            }),
        )
        .expect("started command");
        match started {
            AcpEvent::Update {
                kind: AcpUpdateKind::ToolActivity,
                text,
                tool: Some(tool),
                ..
            } => {
                assert_eq!(text, "Running command: cargo test");
                assert_eq!(tool.tool_call_id, "cmd-1");
                assert_eq!(tool.tool_name, "run_command");
                assert_eq!(tool.title, "run_command: cargo test");
                assert_eq!(tool.status, crate::acp::AcpToolStatus::Running);
                assert!(tool.args.contains("cargo test"));
            }
            other => panic!("unexpected {other:?}"),
        }

        let delta = map_update_notification(
            "codex-th-1",
            "item/commandExecution/outputDelta",
            &json!({ "itemId": "cmd-1", "delta": "line 1\nline 2\n" }),
        )
        .expect("output delta");
        match delta {
            AcpEvent::Update {
                kind: AcpUpdateKind::ToolActivity,
                text,
                tool: Some(tool),
                ..
            } => {
                assert_eq!(text, "line 2");
                assert_eq!(tool.tool_call_id, "cmd-1");
                assert_eq!(tool.tool_name, "run_command");
                assert_eq!(tool.title, "");
                assert_eq!(tool.output, "line 1\nline 2\n");
                assert!(tool.output_append);
            }
            other => panic!("unexpected {other:?}"),
        }

        let newline_delta = map_update_notification(
            "codex-th-1",
            "item/commandExecution/outputDelta",
            &json!({ "itemId": "cmd-1", "delta": "\n" }),
        )
        .expect("newline output delta with itemId should be preserved");
        match newline_delta {
            AcpEvent::Update {
                text,
                tool: Some(tool),
                ..
            } => {
                assert_eq!(text, "");
                assert_eq!(tool.output, "\n");
                assert!(tool.output_append);
            }
            other => panic!("unexpected {other:?}"),
        }

        let completed_ok = map_update_notification(
            "codex-th-1",
            "item/completed",
            &json!({
                "item": {
                    "id": "cmd-1",
                    "type": "commandExecution",
                    "command": "cargo test",
                    "status": "completed",
                    "exitCode": 0,
                    "aggregatedOutput": "ok"
                }
            }),
        )
        .expect("completed ok");
        match completed_ok {
            AcpEvent::Update {
                kind: AcpUpdateKind::ToolActivity,
                text,
                tool: Some(tool),
                ..
            } => {
                assert_eq!(text, "");
                assert_eq!(tool.tool_call_id, "cmd-1");
                assert_eq!(tool.status, crate::acp::AcpToolStatus::Completed);
                assert_eq!(tool.output, "ok");
                assert!(!tool.output_append);
            }
            other => panic!("unexpected {other:?}"),
        }

        let completed_fail = map_update_notification(
            "codex-th-1",
            "item/completed",
            &json!({
                "item": {
                    "id": "cmd-2",
                    "type": "commandExecution",
                    "command": "cargo test",
                    "status": "completed",
                    "exitCode": 101
                }
            }),
        )
        .expect("completed fail");
        match completed_fail {
            AcpEvent::Update {
                tool: Some(tool), ..
            } => {
                assert_eq!(tool.status, crate::acp::AcpToolStatus::Failed);
                assert_eq!(tool.title, "run_command: cargo test (exit 101)");
            }
            other => panic!("unexpected {other:?}"),
        }

        for non_tool in ["agentMessage", "reasoning", "userMessage"] {
            assert!(
                map_update_notification(
                    "codex-th-1",
                    "item/completed",
                    &json!({ "item": { "id": "x", "type": non_tool } }),
                )
                .is_none()
            );
        }

        // Regression (Review Important #3): minimal item/completed omitting command/query/server
        // must still emit completion/failure when item.id is present.
        let minimal_cmd_fail = map_update_notification(
            "codex-th-1",
            "item/completed",
            &json!({
                "item": {
                    "id": "cmd-min",
                    "type": "commandExecution",
                    "status": "failed",
                    "exitCode": 1,
                    "aggregatedOutput": "permission denied"
                }
            }),
        )
        .expect("minimal failed commandExecution item/completed must emit");
        match minimal_cmd_fail {
            AcpEvent::Update {
                kind: AcpUpdateKind::ToolActivity,
                text,
                tool: Some(tool),
                ..
            } => {
                assert_eq!(text, "");
                assert_eq!(tool.tool_call_id, "cmd-min");
                assert_eq!(tool.tool_name, "run_command");
                assert_eq!(tool.title, "");
                assert_eq!(tool.status, crate::acp::AcpToolStatus::Failed);
                assert_eq!(tool.output, "permission denied");
            }
            other => panic!("unexpected {other:?}"),
        }

        let minimal_search_ok = map_update_notification(
            "codex-th-1",
            "item/completed",
            &json!({ "item": { "id": "ws-1", "type": "webSearch", "status": "completed" } }),
        )
        .expect("minimal webSearch item/completed must emit");
        match minimal_search_ok {
            AcpEvent::Update {
                tool: Some(tool), ..
            } => {
                assert_eq!(tool.tool_call_id, "ws-1");
                assert_eq!(tool.tool_name, "web_search");
                assert_eq!(tool.status, crate::acp::AcpToolStatus::Completed);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn map_update_notification_preserves_whitespace_only_message_and_thought_deltas() {
        for delta in [" ", "\n", "\n\n", "  "] {
            let msg = map_update_notification(
                "codex-th-1",
                "item/agentMessage/delta",
                &json!({ "threadId": "th-1", "delta": delta }),
            )
            .expect("whitespace message delta must be preserved");
            assert_eq!(
                msg,
                AcpEvent::Update {
                    session_id: "codex-th-1".to_string(),
                    kind: AcpUpdateKind::AgentMessageChunk,
                    text: delta.to_string(),
                    tool: None,
                }
            );

            let thought = map_update_notification(
                "codex-th-1",
                "item/reasoning/textDelta",
                &json!({ "threadId": "th-1", "delta": delta }),
            )
            .expect("whitespace thought delta must be preserved");
            assert_eq!(
                thought,
                AcpEvent::Update {
                    session_id: "codex-th-1".to_string(),
                    kind: AcpUpdateKind::AgentThoughtChunk,
                    text: delta.to_string(),
                    tool: None,
                }
            );
        }

        assert!(
            map_update_notification(
                "codex-th-1",
                "item/agentMessage/delta",
                &json!({ "threadId": "th-1", "delta": "" }),
            )
            .is_none()
        );
        assert!(
            map_update_notification(
                "codex-th-1",
                "item/commandExecution/outputDelta",
                &json!({ "delta": "   \n\t  " }),
            )
            .is_none()
        );
    }

    #[test]
    fn parse_turn_completed_maps_interrupted_and_failed_status() {
        assert_eq!(
            parse_turn_completed(&json!({ "turn": { "status": "interrupted" } })),
            TurnCompletedInfo {
                cancelled: true,
                error: None
            }
        );
        assert_eq!(
            parse_turn_completed(&json!({
                "turn": { "status": "failed", "error": { "message": "boom" } }
            })),
            TurnCompletedInfo {
                cancelled: false,
                error: Some("boom".to_string())
            }
        );
        assert_eq!(
            parse_turn_completed(&json!({ "turn": { "status": "completed" } })),
            TurnCompletedInfo {
                cancelled: false,
                error: None
            }
        );
    }

    #[test]
    fn parse_approval_request_maps_all_four_server_requests() {
        let command = parse_approval_request(
            "item/commandExecution/requestApproval",
            &json!({ "threadId": "th-1", "command": "rm -rf tmp", "cwd": "/tmp", "reason": "clean" }),
            "perm-codex-1",
            "codex-th-1",
            1000,
        )
        .expect("command approval");
        assert_eq!(command.info.tool_name, "run_command");
        assert_eq!(command.info.summary, "rm -rf tmp");
        assert_eq!(command.info.session_id, "codex-th-1");
        assert_eq!(command.info.created_at_ms, 1000);
        let args: Value = serde_json::from_str(&command.info.args_json).unwrap();
        assert_eq!(args["cwd"], "/tmp");
        assert_eq!(args["reason"], "clean");
        assert_eq!(command.kind, ApprovalKind::Command);

        let file = parse_approval_request(
            "item/fileChange/requestApproval",
            &json!({ "threadId": "th-1", "grantRoot": "/tmp/repo", "reason": "write" }),
            "perm-codex-2",
            "codex-th-1",
            1000,
        )
        .expect("file approval");
        assert_eq!(file.info.tool_name, "file_change");
        assert_eq!(file.info.summary, "write");
        assert_eq!(file.kind, ApprovalKind::FileChange);

        let perms = parse_approval_request(
            "item/permissions/requestApproval",
            &json!({ "threadId": "th-1", "cwd": "/tmp/repo", "permissions": { "network": true } }),
            "perm-codex-3",
            "codex-th-1",
            1000,
        )
        .expect("permissions approval");
        assert_eq!(perms.info.tool_name, "request_permissions");
        assert_eq!(perms.info.summary, "Grant additional permissions");
        assert_eq!(perms.raw_permissions, json!({ "network": true }));
        assert_eq!(perms.kind, ApprovalKind::Permissions);

        let ask = parse_approval_request(
            "item/tool/requestUserInput",
            &json!({
                "threadId": "th-1",
                "questions": [
                    { "id": "q1", "header": "DB", "question": "Which DB?", "options": [
                        { "label": "SQLite", "description": "local" },
                        { "label": "Postgres", "description": "remote" }
                    ] },
                    { "id": "q2", "header": "Ext", "question": "Enable ext?", "options": [] }
                ]
            }),
            "perm-codex-4",
            "codex-th-1",
            1000,
        )
        .expect("ask approval");
        assert_eq!(ask.info.tool_name, "ask_question");
        assert_eq!(ask.info.summary, "Which DB?");
        assert_eq!(ask.info.questions.len(), 2);
        assert_eq!(ask.info.questions[0].options, vec!["SQLite", "Postgres"]);
        assert_eq!(
            ask.kind,
            ApprovalKind::UserInput {
                question_ids: vec!["q1".to_string(), "q2".to_string()]
            }
        );

        assert!(
            parse_approval_request(
                "item/commandExecution/requestApproval",
                &json!({ "command": "ls" }),
                "perm-codex-5",
                "codex-th-1",
                1000,
            )
            .is_none()
        );
        assert!(
            parse_approval_request(
                "unknown/method",
                &json!({ "threadId": "th-1" }),
                "p",
                "codex-th-1",
                0
            )
            .is_none()
        );
    }

    #[test]
    fn build_approval_response_matches_codex_payloads() {
        assert_eq!(
            build_approval_response(&ApprovalKind::Command, &json!({}), &[], true, None),
            json!({ "decision": "accept" })
        );
        assert_eq!(
            build_approval_response(&ApprovalKind::FileChange, &json!({}), &[], false, None),
            json!({ "decision": "decline" })
        );
        assert_eq!(
            build_approval_response(
                &ApprovalKind::Permissions,
                &json!({ "network": true }),
                &[],
                true,
                None
            ),
            json!({ "permissions": { "network": true }, "scope": "turn" })
        );
        assert_eq!(
            build_approval_response(&ApprovalKind::Permissions, &json!({}), &[], false, None),
            json!({ "permissions": {}, "scope": "turn" })
        );

        let kind = ApprovalKind::UserInput {
            question_ids: vec!["q1".to_string(), "q2".to_string()],
        };
        let questions = vec![
            AskQuestionItem {
                question: "Which DB?".to_string(),
                options: vec!["SQLite".to_string(), "Postgres".to_string()],
                is_multi_select: false,
            },
            AskQuestionItem {
                question: "Enable?".to_string(),
                options: vec!["Yes".to_string()],
                is_multi_select: false,
            },
        ];
        assert_eq!(
            build_approval_response(&kind, &json!({}), &questions, false, None),
            json!({ "answers": {} })
        );
        assert_eq!(
            build_approval_response(&kind, &json!({}), &questions, true, None),
            json!({ "answers": {
                "q1": { "answers": ["SQLite"] },
                "q2": { "answers": ["Yes"] }
            } })
        );
        let auto = vec![
            AskQuestionAnswer {
                question: "Which DB?".to_string(),
                selected_options: vec!["Postgres".to_string()],
                ..Default::default()
            },
            AskQuestionAnswer {
                question: "Enable?".to_string(),
                selected_options: vec![],
                ..Default::default()
            },
        ];
        assert_eq!(
            build_approval_response(&kind, &json!({}), &questions, true, Some(&auto)),
            json!({ "answers": {
                "q1": { "answers": ["Postgres"] },
                "q2": { "answers": ["Yes"] }
            } })
        );
    }

    #[test]
    fn parses_codex_thread_token_usage_updated_notification() {
        use crate::context_usage::ContextUsageSource;

        let params = json!({
            "threadId": "th-1",
            "turnId": "turn-2",
            "tokenUsage": {
                "modelContextWindow": 258400,
                "total": {
                    "inputTokens": 12000,
                    "outputTokens": 1500,
                    "reasoningOutputTokens": 400,
                    "cachedInputTokens": 8000,
                    "cacheWriteInputTokens": 0,
                    "totalTokens": 13900
                },
                "last": {
                    "inputTokens": 3000,
                    "outputTokens": 500,
                    "reasoningOutputTokens": 100,
                    "cachedInputTokens": 2000,
                    "totalTokens": 3600
                }
            }
        });

        let usage =
            parse_token_usage_notification(&params, "gpt-5-codex").expect("expected parsed usage");
        assert_eq!(usage.source, ContextUsageSource::Exact);
        assert_eq!(usage.input_tokens, 12_000);
        assert_eq!(usage.output_tokens, 1_500);
        assert_eq!(usage.reasoning_tokens, 400);
        assert_eq!(usage.cache_read_tokens, 8_000);
        assert_eq!(usage.total_tokens, 13_900);
        assert_eq!(usage.context_window_limit, Some(258_400));
        assert_eq!(usage.model.as_deref(), Some("gpt-5-codex"));

        assert!(parse_token_usage_notification(&json!({}), "gpt-5-codex").is_none());
    }
}
