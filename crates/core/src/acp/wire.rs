use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::antigravity::strip_handoff_context;
use crate::attachments::{
    ATTACHMENT_KIND_UPLOAD, ATTACHMENT_KIND_WORKSPACE, EMPTY_ATTACHMENT_PROMPT_FALLBACK,
    MAX_IMAGE_ATTACHMENT_BYTES, MAX_TEXT_ATTACHMENT_BYTES, ResolvedPromptAttachment,
    detect_raster_image_mime, is_supported_raster_image_mime, normalize_mime_base,
};
use crate::models::CoreError;
use crate::questions::{AskQuestionItem, is_ask_tool, parse_ask_question_items};

/// JSON-RPC 2.0 protocol version tag required on all ACP messages.
pub const JSONRPC_VERSION: &str = "2.0";

/// Outgoing JSON-RPC 2.0 request sent from client to ACP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RpcRequest {
    pub jsonrpc: &'static str,
    pub id: u64,
    pub method: String,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub params: Value,
}

impl RpcRequest {
    /// Builds a JSON-RPC 2.0 request with `jsonrpc = "2.0"`.
    pub fn new(id: u64, method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION,
            id,
            method: method.into(),
            params,
        }
    }
}

/// Outgoing JSON-RPC 2.0 notification (no `id` field).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RpcNotification {
    pub jsonrpc: &'static str,
    pub method: String,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub params: Value,
}

impl RpcNotification {
    /// Builds a JSON-RPC 2.0 notification with `jsonrpc = "2.0"`.
    pub fn new(method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION,
            method: method.into(),
            params,
        }
    }
}

/// Outgoing JSON-RPC 2.0 response sent to server-initiated requests (e.g. permissions).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RpcOutgoingResponse {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl RpcOutgoingResponse {
    /// Builds a successful JSON-RPC 2.0 response with `result`.
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION,
            id,
            result: Some(result),
            error: None,
        }
    }

    /// Builds an error JSON-RPC 2.0 response with `code` and `message`.
    pub fn err(id: Value, code: i64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION,
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

/// JSON-RPC 2.0 error payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "acp rpc error {}: {}", self.code, self.message)
    }
}

/// Incoming line-delimited JSON-RPC 2.0 message from the ACP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpcIncoming {
    Response {
        id: Value,
        result: Option<Value>,
        error: Option<RpcError>,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
}

/// Parses one line-delimited JSON-RPC 2.0 message into a response, request, or notification.
pub fn parse_rpc_line(line: &str) -> Result<RpcIncoming, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err("empty JSON-RPC line".to_string());
    }

    let val: Value =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON-RPC line: {e}"))?;
    let obj = val
        .as_object()
        .ok_or_else(|| "JSON-RPC message must be a JSON object".to_string())?;

    let method = match obj.get("method") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err("JSON-RPC method must be a string".to_string()),
    };

    let id = obj.get("id").filter(|v| !v.is_null()).cloned();

    match (method.is_empty(), id) {
        (false, Some(id)) => Ok(RpcIncoming::Request {
            id,
            method,
            params: obj.get("params").cloned().unwrap_or(Value::Null),
        }),
        (false, None) => Ok(RpcIncoming::Notification {
            method,
            params: obj.get("params").cloned().unwrap_or(Value::Null),
        }),
        (true, Some(id)) => {
            let result = obj.get("result").cloned();
            let error = match obj.get("error") {
                None | Some(Value::Null) => None,
                Some(err_val) => Some(
                    serde_json::from_value::<RpcError>(err_val.clone())
                        .map_err(|e| format!("invalid JSON-RPC error object: {e}"))?,
                ),
            };
            Ok(RpcIncoming::Response { id, result, error })
        }
        (true, None) => Err("unrecognized JSON-RPC message: missing method and id".to_string()),
    }
}

/// Classification of an ACP `session/update` notification payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AcpUpdateKind {
    AgentMessageChunk,
    AgentThoughtChunk,
    ToolActivity,
    OtherSummary,
}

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

/// Normalized `session/update` payload extracted from server notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSessionUpdate {
    pub session_id: String,
    pub kind: AcpUpdateKind,
    pub text: String,
    pub tool: Option<AcpToolUpdate>,
}

/// Candidate decision option advertised in `session/request_permission`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpPermissionOption {
    #[serde(default, rename = "optionId")]
    pub option_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String,
}

/// Parsed `session/request_permission` parameters ready for UI display and decision routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPermissionRequest {
    pub session_id: String,
    pub tool_call_id: String,
    pub tool_name: String,
    pub summary: String,
    pub args_json: String,
    pub allow_option_id: String,
    pub deny_option_id: String,
    pub questions: Vec<AskQuestionItem>,
}

/// Public permission metadata tracked by `AcpManager` and displayed in the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPermissionInfo {
    pub id: String,
    pub session_id: String,
    pub tool_name: String,
    pub summary: String,
    pub args_json: String,
    #[serde(rename = "createdAt")]
    pub created_at_ms: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<AskQuestionItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_name: Option<String>,
}

impl PendingPermissionInfo {
    /// Returns the root parent session ID when this permission originated from a subagent,
    /// otherwise returning `self.session_id`.
    pub fn effective_session_id(&self) -> &str {
        self.parent_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.session_id)
    }

    /// Returns `true` when this permission targets `session_id` directly or via `parent_session_id`.
    pub fn belongs_to_session(&self, session_id: &str) -> bool {
        let target = session_id.trim();
        if target.is_empty() {
            return false;
        }
        self.session_id == target
            || self
                .parent_session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some_and(|parent| parent == target)
    }
}

/// Model metadata advertised by an ACP server in `session/new` or `session/load`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentModelInfo {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provider: String,
    #[serde(default, alias = "default")]
    pub is_default: bool,
}

/// Parsed model catalog and active model ID extracted from an ACP session response.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedAcpModels {
    pub models: Vec<AgentModelInfo>,
    pub current_model_id: Option<String>,
}

/// Builds `initialize` params (`protocolVersion: 1`, `clientCapabilities: {}`).
pub fn build_initialize_params() -> Value {
    json!({
        "protocolVersion": 1,
        "clientCapabilities": {},
    })
}

/// Builds `session/new` params (`cwd`, `mcpServers: []`).
pub fn build_session_new_params(cwd: &str) -> Value {
    json!({
        "cwd": cwd,
        "mcpServers": [],
    })
}

/// Builds `session/load` params (`sessionId`, `cwd`, `mcpServers: []`).
pub fn build_session_load_params(session_id: &str, cwd: &str) -> Value {
    json!({
        "sessionId": session_id,
        "cwd": cwd,
        "mcpServers": [],
    })
}

/// Builds `session/prompt` params (`sessionId`, single text block in `prompt`).
pub fn build_session_prompt_params(session_id: &str, prompt: &str) -> Value {
    json!({
        "sessionId": session_id,
        "prompt": [{
            "type": "text",
            "text": prompt,
        }],
    })
}

/// Builds the `text` block content for an ACP `session/prompt` turn.
///
/// Applies [`EMPTY_ATTACHMENT_PROMPT_FALLBACK`] when the prompt is blank but
/// attachments are present, then appends `Attached workspace file(s):` path
/// references for workspace text files not already mentioned in the visible
/// prompt (handoff context blocks are stripped before the dedupe check so a
/// file named only inside branch context still gets referenced).
pub fn build_acp_prompt_text(prompt: &str, attachments: &[ResolvedPromptAttachment]) -> String {
    let text = if prompt.trim().is_empty() && !attachments.is_empty() {
        EMPTY_ATTACHMENT_PROMPT_FALLBACK
    } else {
        prompt
    };
    if attachments.is_empty() {
        return text.to_string();
    }

    let visible_prompt = strip_handoff_context(text);
    let mut missing_refs: Vec<&str> = Vec::new();
    for item in attachments {
        let att = &item.attachment;
        if att.kind != ATTACHMENT_KIND_WORKSPACE || att.is_image {
            continue;
        }
        let trimmed_rel = att.rel_path.trim();
        let rel = if trimmed_rel.is_empty() {
            att.name.trim()
        } else {
            trimmed_rel
        };
        if rel.is_empty() || missing_refs.contains(&rel) || visible_prompt.contains(rel) {
            continue;
        }
        missing_refs.push(rel);
    }
    if missing_refs.is_empty() {
        return text.to_string();
    }

    let mut out = String::with_capacity(text.len() + missing_refs.len() * 48 + 32);
    out.push_str(text.trim_end_matches([' ', '\t', '\r', '\n']));
    out.push_str("\n\nAttached workspace file(s):");
    for rel in missing_refs {
        out.push_str("\n- ");
        out.push_str(rel);
    }
    out
}

/// Reads at most `max_bytes` from a regular file, failing when the file is
/// missing, not a regular file, unreadable, or larger than the bound.
fn read_attachment_bytes_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, CoreError> {
    let file = fs::File::open(path).map_err(|err| {
        CoreError::Acp(format!(
            "failed to read attachment {}: {err}",
            path.display()
        ))
    })?;
    let meta = file.metadata().map_err(|err| {
        CoreError::Acp(format!(
            "failed to stat attachment {}: {err}",
            path.display()
        ))
    })?;
    if !meta.is_file() {
        return Err(CoreError::Acp(format!(
            "attachment {} is not a regular file",
            path.display()
        )));
    }
    let mut buf = Vec::new();
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|err| {
            CoreError::Acp(format!(
                "failed to read attachment {}: {err}",
                path.display()
            ))
        })?;
    if buf.len() > max_bytes {
        return Err(CoreError::Acp(format!(
            "attachment {} exceeds {max_bytes} byte limit",
            path.display()
        )));
    }
    Ok(buf)
}

/// Builds the full ACP `session/prompt` content block array: a leading `text`
/// block followed by `image` (base64 raster uploads) and `resource` (UTF-8
/// text uploads) blocks. Workspace files are referenced by path in the text
/// block only — the agent reads them directly, so no `resource` block is
/// emitted for them.
pub fn build_acp_prompt_blocks(
    prompt: &str,
    attachments: &[ResolvedPromptAttachment],
) -> Result<Vec<Value>, CoreError> {
    let text = build_acp_prompt_text(prompt, attachments);
    let mut blocks = Vec::with_capacity(attachments.len() + 1);
    blocks.push(json!({
        "type": "text",
        "text": text,
    }));

    for item in attachments {
        let att = &item.attachment;
        if att.is_image {
            let bytes = read_attachment_bytes_bounded(&item.abs_path, MAX_IMAGE_ATTACHMENT_BYTES)?;
            let detected = detect_raster_image_mime(&bytes).ok_or_else(|| {
                CoreError::Acp(format!(
                    "attachment {:?} is not a supported raster image",
                    att.name
                ))
            })?;
            let declared = normalize_mime_base(&att.mime_type);
            let mime_type = if is_supported_raster_image_mime(&declared) {
                declared
            } else {
                detected.to_string()
            };
            blocks.push(json!({
                "type": "image",
                "data": BASE64_STANDARD.encode(&bytes),
                "mimeType": mime_type,
            }));
            continue;
        }

        match att.kind.as_str() {
            ATTACHMENT_KIND_UPLOAD => {
                let bytes =
                    read_attachment_bytes_bounded(&item.abs_path, MAX_TEXT_ATTACHMENT_BYTES)?;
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
                blocks.push(json!({
                    "type": "resource",
                    "resource": {
                        "uri": format!("file://{}", item.abs_path.display()),
                        "mimeType": "text/plain; charset=utf-8",
                        "text": content,
                    },
                }));
            }
            ATTACHMENT_KIND_WORKSPACE => {
                // Referenced by path in the text block; no `resource` block.
            }
            other => {
                return Err(CoreError::Acp(format!(
                    "unsupported attachment kind {other:?}"
                )));
            }
        }
    }

    Ok(blocks)
}

/// Builds a single text-only prompt block array for agents that reject image
/// and resource blocks (Cline). Uploaded text files are inlined; workspace
/// files stay path references in the text block.
pub fn build_cline_prompt_blocks(
    prompt: &str,
    attachments: &[ResolvedPromptAttachment],
) -> Result<Vec<Value>, CoreError> {
    if attachments.iter().any(|item| item.attachment.is_image) {
        return Err(CoreError::Acp(format!(
            "{CLINE_IMAGE_UNSUPPORTED_CODE}: Cline chỉ hỗ trợ tệp văn bản, không hỗ trợ ảnh."
        )));
    }
    let mut text = build_acp_prompt_text(prompt, attachments);
    for item in attachments {
        let att = &item.attachment;
        if att.kind != ATTACHMENT_KIND_UPLOAD {
            continue;
        }
        let bytes = read_attachment_bytes_bounded(&item.abs_path, MAX_TEXT_ATTACHMENT_BYTES)?;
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
    Ok(vec![json!({
        "type": "text",
        "text": text,
    })])
}

/// Builds `session/prompt` params from a pre-built content block array.
pub fn build_session_prompt_params_with_blocks(session_id: &str, blocks: Vec<Value>) -> Value {
    json!({
        "sessionId": session_id,
        "prompt": blocks,
    })
}

/// Builds `session/cancel` notification params (`sessionId`).
pub fn build_session_cancel_params(session_id: &str) -> Value {
    json!({
        "sessionId": session_id,
    })
}

/// Builds `session/set_model` params (`sessionId`, `modelId`).
pub fn build_session_set_model_params(session_id: &str, model_id: &str) -> Value {
    json!({
        "sessionId": session_id,
        "modelId": model_id,
    })
}

/// Stable error code returned when an image attachment is sent to an agent
/// that only accepts text (Cline).
pub const CLINE_IMAGE_UNSUPPORTED_CODE: &str = "cline_image_unsupported";

/// Builds `session/set_config_option` params (`sessionId`, `configId`, `value`).
pub fn build_session_set_config_option_params(
    session_id: &str,
    config_id: &str,
    value: Value,
) -> Value {
    json!({
        "sessionId": session_id,
        "configId": config_id,
        "value": value,
    })
}

/// Builds `session/set_mode` params (`sessionId`, `modeId`).
pub fn build_session_set_mode_params(session_id: &str, mode_id: &str) -> Value {
    json!({
        "sessionId": session_id,
        "modeId": mode_id,
    })
}

/// Parses an ACP `session/new` or `session/load` result's `models` catalog.
pub fn parse_acp_models(result: &Value) -> ParsedAcpModels {
    let payload = match result.get("models") {
        Some(Value::Object(obj)) => obj,
        Some(_) => return ParsedAcpModels::default(),
        None => match result.as_object() {
            Some(obj)
                if obj.contains_key("availableModels") || obj.contains_key("currentModelId") =>
            {
                obj
            }
            Some(obj) if obj.contains_key("configOptions") => {
                return parse_config_option_models(result);
            }
            _ => return ParsedAcpModels::default(),
        },
    };

    let current_model_id = payload
        .get("currentModelId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let Some(available) = payload.get("availableModels").and_then(Value::as_array) else {
        return ParsedAcpModels {
            models: Vec::new(),
            current_model_id,
        };
    };

    let mut seen = HashSet::with_capacity(available.len());
    let mut models = Vec::with_capacity(available.len());
    for item in available {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(id) = obj
            .get("modelId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if !seen.insert(id.to_string()) {
            continue;
        }
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_string();
        let is_default = current_model_id.as_deref() == Some(id);
        models.push(AgentModelInfo {
            id: id.to_string(),
            name,
            provider: String::new(),
            is_default,
        });
    }

    ParsedAcpModels {
        models,
        current_model_id,
    }
}

/// Parses model metadata from an ACP `configOptions` array (`category: "model"`
/// preferred over `id`/`configId: "model"`, flattening grouped nested `options`
/// and extracting `provider` from entry metadata or `<provider>/<model>` IDs).
pub fn parse_config_option_models(result: &Value) -> ParsedAcpModels {
    let Some(options) = result.get("configOptions").and_then(Value::as_array) else {
        return ParsedAcpModels::default();
    };
    let model_opt = options
        .iter()
        .filter_map(Value::as_object)
        .find(|obj| {
            obj.get("category")
                .and_then(Value::as_str)
                .is_some_and(|cat| cat.trim().eq_ignore_ascii_case("model"))
        })
        .or_else(|| {
            options.iter().filter_map(Value::as_object).find(|obj| {
                obj.get("id")
                    .or_else(|| obj.get("configId"))
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.trim().eq_ignore_ascii_case("model"))
            })
        });
    let Some(obj) = model_opt else {
        return ParsedAcpModels::default();
    };
    let current_model_id = obj
        .get("currentValue")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut models = Vec::new();
    let mut seen = HashSet::new();
    if let Some(entries) = obj.get("options").and_then(Value::as_array) {
        collect_config_option_choices(entries, current_model_id.as_deref(), &mut seen, &mut models);
    }
    ParsedAcpModels {
        models,
        current_model_id,
    }
}

fn collect_config_option_choices(
    entries: &[Value],
    current_model_id: Option<&str>,
    seen: &mut HashSet<String>,
    out: &mut Vec<AgentModelInfo>,
) {
    for entry in entries {
        let Some(opt) = entry.as_object() else {
            continue;
        };
        if let Some(nested) = opt.get("options").and_then(Value::as_array) {
            collect_config_option_choices(nested, current_model_id, seen, out);
        }
        let Some(id) = opt
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if !seen.insert(id.to_string()) {
            continue;
        }
        let name = opt
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_string();
        let explicit_provider = opt
            .get("provider")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let provider = explicit_provider.unwrap_or_else(|| {
            if let Some((prefix, suffix)) = id.split_once('/')
                && !prefix.is_empty()
                && !suffix.is_empty()
            {
                prefix.to_string()
            } else {
                String::new()
            }
        });
        out.push(AgentModelInfo {
            id: id.to_string(),
            name,
            provider,
            is_default: current_model_id == Some(id),
        });
    }
}

/// Builds a `session/request_permission` response result selecting `option_id`.
pub fn build_permission_selected_result(option_id: &str) -> Value {
    json!({
        "outcome": {
            "outcome": "selected",
            "optionId": option_id,
        },
    })
}

/// Builds a `session/request_permission` response result cancelling the request.
pub fn build_permission_cancelled_result() -> Value {
    json!({
        "outcome": {
            "outcome": "cancelled",
        },
    })
}

/// Selects `(allow_option_id, deny_option_id)` matching Go's `selectPermissionOptions` priority rules.
pub fn select_permission_options(options: &[AcpPermissionOption]) -> (String, String) {
    let mut allow_id = String::new();
    let mut deny_id = String::new();

    for opt in options {
        match opt.kind.trim().to_ascii_lowercase().as_str() {
            "allow_once" if allow_id.is_empty() => allow_id = opt.option_id.clone(),
            "reject_once" if deny_id.is_empty() => deny_id = opt.option_id.clone(),
            _ => {}
        }
    }

    for opt in options {
        match opt.kind.trim().to_ascii_lowercase().as_str() {
            "allow_always" if allow_id.is_empty() => allow_id = opt.option_id.clone(),
            "reject_always" if deny_id.is_empty() => deny_id = opt.option_id.clone(),
            _ => {}
        }
    }

    for opt in options {
        let name = opt.name.trim().to_ascii_lowercase();
        if allow_id.is_empty() && matches_allow_name(&name) {
            allow_id = opt.option_id.clone();
        }
        if deny_id.is_empty() && matches_deny_name(&name) {
            deny_id = opt.option_id.clone();
        }
    }

    if allow_id.is_empty()
        && let Some(first) = options.first()
    {
        allow_id = first.option_id.clone();
    }

    if deny_id.is_empty()
        && let Some(last) = options.last()
        && !last.option_id.is_empty()
        && last.option_id != allow_id
        && !is_allow_option(last)
    {
        deny_id = last.option_id.clone();
    }

    (allow_id, deny_id)
}

fn matches_allow_name(lowercase_name: &str) -> bool {
    lowercase_name.contains("allow")
        || lowercase_name.contains("approve")
        || lowercase_name.contains("accept")
        || lowercase_name.starts_with("yes")
}

fn matches_deny_name(lowercase_name: &str) -> bool {
    lowercase_name.contains("reject")
        || lowercase_name.contains("deny")
        || lowercase_name.contains("cancel")
        || lowercase_name.starts_with("no")
}

fn is_allow_option(opt: &AcpPermissionOption) -> bool {
    let kind = opt.kind.trim().to_ascii_lowercase();
    if kind == "allow_once" || kind == "allow_always" {
        return true;
    }
    matches_allow_name(&opt.name.trim().to_ascii_lowercase())
}

#[derive(Debug, Deserialize)]
struct RawContentBlock {
    #[serde(default)]
    text: String,
}

fn extract_content_text(content: Option<&Value>, preserve_whitespace: bool) -> Option<String> {
    let value = content?;
    if let Ok(single) = serde_json::from_value::<RawContentBlock>(value.clone()) {
        if preserve_whitespace {
            if !single.text.is_empty() {
                return Some(single.text);
            }
        } else {
            let txt = single.text.trim();
            if !txt.is_empty() {
                return Some(txt.to_string());
            }
        }
    }
    if let Ok(blocks) = serde_json::from_value::<Vec<RawContentBlock>>(value.clone()) {
        if preserve_whitespace {
            let combined: String = blocks
                .iter()
                .filter(|b| !b.text.is_empty())
                .map(|b| b.text.as_str())
                .collect();
            if !combined.is_empty() {
                return Some(combined);
            }
        } else {
            let parts: Vec<&str> = blocks
                .iter()
                .map(|b| b.text.trim())
                .filter(|t| !t.is_empty())
                .collect();
            if !parts.is_empty() {
                return Some(parts.join(" "));
            }
        }
    }
    None
}

const MAX_WIRE_TOOL_ARGS_BYTES: usize = 16 * 1024;
const MAX_WIRE_DIFF_PREVIEW_BYTES: usize = 4 * 1024;

fn truncate_utf8_prefix(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    input[..end].to_string()
}

fn parse_tool_status(raw: Option<&str>) -> AcpToolStatus {
    match raw.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "completed" | "done" | "succeeded" | "success" => AcpToolStatus::Completed,
        "failed" | "error" | "cancelled" | "canceled" | "rejected" | "denied" => {
            AcpToolStatus::Failed
        }
        _ => AcpToolStatus::Running,
    }
}

fn format_tool_args_value(value: Option<&Value>) -> String {
    let Some(val) = value else {
        return String::new();
    };
    let raw = match val {
        Value::Null => return String::new(),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return String::new();
            }
            trimmed.to_string()
        }
        Value::Object(map) if map.is_empty() => return String::new(),
        Value::Array(arr) if arr.is_empty() => return String::new(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    };
    truncate_utf8_prefix(&raw, MAX_WIRE_TOOL_ARGS_BYTES)
}

fn derive_tool_title_from_input(tool_name: &str, raw_input: Option<&Value>) -> Option<String> {
    let map = raw_input?.as_object()?;
    let prefix = if tool_name.is_empty() {
        "tool"
    } else {
        tool_name
    };
    for key in ["command", "CommandLine", "path", "Path", "query"] {
        if let Some(val) = extract_non_empty_arg(map, key) {
            let one_line = val.split_whitespace().collect::<Vec<_>>().join(" ");
            if !one_line.is_empty() {
                return Some(format!("{prefix}: {one_line}"));
            }
        }
    }
    None
}

fn format_diff_content_item(obj: &Map<String, Value>) -> Option<String> {
    let path = obj
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("file");
    let new_text = obj
        .get("newText")
        .or_else(|| obj.get("new_text"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if new_text.trim().is_empty() {
        return Some(format!("Diff: {path}"));
    }
    let snippet = truncate_utf8_prefix(new_text, MAX_WIRE_DIFF_PREVIEW_BYTES);
    Some(format!("Diff: {path}\n{snippet}"))
}

fn extract_tool_content_item(val: &Value) -> Option<String> {
    let obj = val.as_object()?;
    let item_type = obj
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if item_type == "diff" {
        return format_diff_content_item(obj);
    }
    if let Some(text) = obj.get("text").and_then(Value::as_str)
        && !text.is_empty()
    {
        return Some(text.to_string());
    }
    if let Some(nested) = obj.get("content")
        && let Some(nested_text) = extract_tool_content_output(Some(nested))
    {
        return Some(nested_text);
    }
    None
}

fn extract_tool_content_output(content: Option<&Value>) -> Option<String> {
    let val = content?;
    match val {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Object(_) => extract_tool_content_item(val),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().filter_map(extract_tool_content_item).collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        _ => None,
    }
}

fn extract_raw_output(val: Option<&Value>) -> Option<String> {
    let v = val?;
    match v {
        Value::Null => None,
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::String(_) => None,
        Value::Object(m) if m.is_empty() => None,
        Value::Array(a) if a.is_empty() => None,
        other => serde_json::to_string_pretty(other)
            .ok()
            .filter(|s| !s.trim().is_empty()),
    }
}

/// Parses an ACP `session/update` notification parameter object into a [`ParsedSessionUpdate`].
pub fn parse_session_update(params: &Value) -> Option<ParsedSessionUpdate> {
    let obj = params.as_object()?;
    let session_id = obj
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();

    let update = obj.get("update")?.as_object()?;
    let session_update = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let title = update
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    let is_message_chunk =
        session_update == "agent_message_chunk" || session_update.contains("message");
    let is_thought_chunk = !is_message_chunk
        && (session_update == "agent_thought_chunk"
            || session_update.contains("thought")
            || session_update.contains("thinking"));
    let preserve_whitespace = is_message_chunk || is_thought_chunk;

    let content_text = extract_content_text(update.get("content"), preserve_whitespace);
    let has_content_text = content_text.is_some();

    let kind = if is_message_chunk {
        AcpUpdateKind::AgentMessageChunk
    } else if is_thought_chunk {
        AcpUpdateKind::AgentThoughtChunk
    } else if session_update == "tool_call"
        || session_update == "tool_call_update"
        || session_update.contains("tool")
        || (session_update.is_empty() && !has_content_text && !title.is_empty())
    {
        AcpUpdateKind::ToolActivity
    } else {
        AcpUpdateKind::OtherSummary
    };

    if kind != AcpUpdateKind::ToolActivity {
        let text = content_text.or_else(|| (!title.is_empty()).then(|| title.to_string()))?;
        return Some(ParsedSessionUpdate {
            session_id,
            kind,
            text,
            tool: None,
        });
    }

    let tool_call_id = update
        .get("toolCallId")
        .or_else(|| update.get("callId"))
        .or_else(|| update.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let raw_tool_name = update
        .get("toolName")
        .or_else(|| update.get("name"))
        .or_else(|| update.get("kind"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let tool_name = if raw_tool_name.eq_ignore_ascii_case("other") {
        String::new()
    } else {
        raw_tool_name.to_string()
    };
    let status = parse_tool_status(update.get("status").and_then(Value::as_str));
    let raw_input = update
        .get("rawInput")
        .or_else(|| update.get("arguments"))
        .or_else(|| update.get("input"));
    let args = format_tool_args_value(raw_input);

    let is_tool_update = session_update == "tool_call_update";
    let derived_title = if !title.is_empty() {
        title.to_string()
    } else if let Some(from_input) = derive_tool_title_from_input(&tool_name, raw_input) {
        from_input
    } else if !tool_name.is_empty() && (!is_tool_update || tool_call_id.is_empty()) {
        tool_name.clone()
    } else {
        String::new()
    };

    let delta_output = update
        .get("delta")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let (mut output, output_append) = if let Some(delta) = delta_output {
        (delta, true)
    } else if let Some(raw_out) = extract_raw_output(update.get("rawOutput")) {
        (raw_out, false)
    } else if let Some(content_out) = extract_tool_content_output(update.get("content")) {
        (content_out, false)
    } else {
        (String::new(), false)
    };

    let used_content_as_fallback_text =
        derived_title.is_empty() && tool_call_id.is_empty() && has_content_text;
    if used_content_as_fallback_text {
        output.clear();
    }

    let text = if !derived_title.is_empty() {
        derived_title.clone()
    } else if used_content_as_fallback_text {
        content_text.unwrap_or_default()
    } else if !tool_call_id.is_empty() {
        String::new()
    } else {
        return None;
    };

    let tool_title = if !derived_title.is_empty() {
        derived_title
    } else if used_content_as_fallback_text {
        text.clone()
    } else {
        String::new()
    };

    Some(ParsedSessionUpdate {
        session_id,
        kind,
        text,
        tool: Some(AcpToolUpdate {
            tool_call_id,
            tool_name,
            title: tool_title,
            status,
            args,
            output,
            output_append,
        }),
    })
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawToolCall {
    #[serde(default)]
    tool_call_id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    raw_input: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRequestPermissionParams {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    tool_call: RawToolCall,
    #[serde(default)]
    options: Vec<AcpPermissionOption>,
}

fn extract_non_empty_arg(args: &Map<String, Value>, key: &str) -> Option<String> {
    let val = args.get(key)?;
    let raw = match val {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null | Value::Array(_) | Value::Object(_) => return None,
    };
    let cleaned = raw.trim().trim_matches('"').trim();
    (!cleaned.is_empty()).then(|| cleaned.to_string())
}

fn path_base_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
}

/// Parses an ACP `session/request_permission` parameter object into a [`ParsedPermissionRequest`].
pub fn parse_permission_request(params: &Value) -> Result<ParsedPermissionRequest, String> {
    let parsed: RawRequestPermissionParams = serde_json::from_value(params.clone())
        .map_err(|e| format!("invalid session/request_permission params: {e}"))?;

    let (allow_option_id, deny_option_id) = select_permission_options(&parsed.options);

    let kind_trimmed = parsed.tool_call.kind.trim();
    let title_trimmed = parsed.tool_call.title.trim();

    let tool_name = if !kind_trimmed.is_empty() {
        kind_trimmed.to_string()
    } else if !title_trimmed.is_empty() {
        title_trimmed.to_string()
    } else {
        "acp_tool".to_string()
    };

    let mut summary = if !title_trimmed.is_empty() {
        title_trimmed.to_string()
    } else {
        tool_name.clone()
    };

    let raw_input_val = parsed.tool_call.raw_input.filter(|v| !v.is_null());
    let args_json = match &raw_input_val {
        Some(val) => serde_json::to_string(val).unwrap_or_else(|_| "{}".to_string()),
        None => "{}".to_string(),
    };

    let questions = if is_ask_tool(&tool_name)
        || raw_input_val
            .as_ref()
            .and_then(Value::as_object)
            .is_some_and(|obj| obj.contains_key("questions"))
    {
        raw_input_val
            .as_ref()
            .map(parse_ask_question_items)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    if let Some(first_question) = questions.first()
        && (summary.is_empty()
            || summary.eq_ignore_ascii_case(&tool_name)
            || is_ask_tool(&tool_name)
            || summary.eq_ignore_ascii_case("Ask Question"))
    {
        summary = first_question.question.clone();
    } else if (summary.is_empty() || summary.eq_ignore_ascii_case(&tool_name))
        && let Some(raw_args) = raw_input_val.as_ref().and_then(Value::as_object)
    {
        if let Some(cmd) = extract_non_empty_arg(raw_args, "CommandLine")
            .or_else(|| extract_non_empty_arg(raw_args, "command"))
        {
            summary = cmd;
        } else if let Some(path) = extract_non_empty_arg(raw_args, "Path")
            .or_else(|| extract_non_empty_arg(raw_args, "path"))
        {
            summary = format!("{tool_name} {}", path_base_name(&path));
        }
    }

    if summary.is_empty() {
        summary = tool_name.clone();
    }

    Ok(ParsedPermissionRequest {
        session_id: parsed.session_id.trim().to_string(),
        tool_call_id: parsed.tool_call.tool_call_id.trim().to_string(),
        tool_name,
        summary,
        args_json,
        allow_option_id,
        deny_option_id,
        questions,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn parse_rpc_line_distinguishes_response_request_and_notification() {
        let resp = parse_rpc_line(r#"{"jsonrpc":"2.0","id":1,"result":{"sessionId":"s-1"}}"#)
            .expect("response line should parse");
        assert_eq!(
            resp,
            RpcIncoming::Response {
                id: json!(1),
                result: Some(json!({"sessionId": "s-1"})),
                error: None,
            }
        );

        let err_resp = parse_rpc_line(
            r#"{"jsonrpc":"2.0","id":"req-2","error":{"code":-32601,"message":"not found"}}"#,
        )
        .expect("error response line should parse");
        assert_eq!(
            err_resp,
            RpcIncoming::Response {
                id: json!("req-2"),
                result: None,
                error: Some(RpcError {
                    code: -32601,
                    message: "not found".to_string(),
                }),
            }
        );

        let req = parse_rpc_line(
            r#"{"jsonrpc":"2.0","id":7,"method":"session/request_permission","params":{"sessionId":"s-1"}}"#,
        )
        .expect("request line should parse");
        assert_eq!(
            req,
            RpcIncoming::Request {
                id: json!(7),
                method: "session/request_permission".to_string(),
                params: json!({"sessionId": "s-1"}),
            }
        );

        let notif = parse_rpc_line(
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s-1"}}"#,
        )
        .expect("notification line should parse");
        assert_eq!(
            notif,
            RpcIncoming::Notification {
                method: "session/update".to_string(),
                params: json!({"sessionId": "s-1"}),
            }
        );

        let null_id_notif = parse_rpc_line(
            r#"{"jsonrpc":"2.0","id":null,"method":"session/update","params":{"sessionId":"s-1"}}"#,
        )
        .expect("notification with null id should parse as notification");
        assert_eq!(
            null_id_notif,
            RpcIncoming::Notification {
                method: "session/update".to_string(),
                params: json!({"sessionId": "s-1"}),
            }
        );

        assert!(parse_rpc_line("").is_err());
        assert!(parse_rpc_line("not json").is_err());
        assert!(parse_rpc_line(r#"{"jsonrpc":"2.0"}"#).is_err());
    }

    #[test]
    fn select_permission_options_follows_go_priority_rules() {
        // 1. allow_once > allow_always; reject_once > reject_always
        let options = vec![
            AcpPermissionOption {
                option_id: "allow-always".to_string(),
                name: "Allow always".to_string(),
                kind: "allow_always".to_string(),
            },
            AcpPermissionOption {
                option_id: "allow-once".to_string(),
                name: "Allow once".to_string(),
                kind: "allow_once".to_string(),
            },
            AcpPermissionOption {
                option_id: "reject-always".to_string(),
                name: "Reject always".to_string(),
                kind: "reject_always".to_string(),
            },
            AcpPermissionOption {
                option_id: "reject-once".to_string(),
                name: "Reject once".to_string(),
                kind: "reject_once".to_string(),
            },
        ];
        assert_eq!(
            select_permission_options(&options),
            ("allow-once".to_string(), "reject-once".to_string())
        );

        // 2. allow_always & reject_always fallback when *_once absent
        let always_only = vec![
            AcpPermissionOption {
                option_id: "a-always".to_string(),
                name: "Something".to_string(),
                kind: "allow_always".to_string(),
            },
            AcpPermissionOption {
                option_id: "r-always".to_string(),
                name: "Else".to_string(),
                kind: "reject_always".to_string(),
            },
        ];
        assert_eq!(
            select_permission_options(&always_only),
            ("a-always".to_string(), "r-always".to_string())
        );

        // 3. Name heuristics when kind is empty
        let name_only = vec![
            AcpPermissionOption {
                option_id: "opt-1".to_string(),
                name: "Approve once".to_string(),
                kind: String::new(),
            },
            AcpPermissionOption {
                option_id: "opt-2".to_string(),
                name: "Deny now".to_string(),
                kind: String::new(),
            },
        ];
        assert_eq!(
            select_permission_options(&name_only),
            ("opt-1".to_string(), "opt-2".to_string())
        );

        // 4. First / last distinct non-allow fallback
        let opaque = vec![
            AcpPermissionOption {
                option_id: "first-opt".to_string(),
                name: "Proceed".to_string(),
                kind: String::new(),
            },
            AcpPermissionOption {
                option_id: "last-opt".to_string(),
                name: "Abort".to_string(),
                kind: String::new(),
            },
        ];
        assert_eq!(
            select_permission_options(&opaque),
            ("first-opt".to_string(), "last-opt".to_string())
        );

        // 5. Allow-only options must leave deny_option_id empty
        let allow_only = vec![
            AcpPermissionOption {
                option_id: "opt-once".to_string(),
                name: "Allow once".to_string(),
                kind: "allow_once".to_string(),
            },
            AcpPermissionOption {
                option_id: "opt-always".to_string(),
                name: "Allow always".to_string(),
                kind: "allow_always".to_string(),
            },
        ];
        assert_eq!(
            select_permission_options(&allow_only),
            ("opt-once".to_string(), String::new())
        );
    }

    #[test]
    fn parse_session_update_classifies_message_thought_tool_and_array_content() {
        let msg = parse_session_update(&json!({
            "sessionId": "sess-1",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "Hello world" }
            }
        }))
        .expect("message update should parse");
        assert_eq!(
            msg,
            ParsedSessionUpdate {
                session_id: "sess-1".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Hello world".to_string(),
                tool: None,
            }
        );

        let thought = parse_session_update(&json!({
            "sessionId": "sess-1",
            "update": {
                "sessionUpdate": "agent_thought_chunk",
                "content": { "type": "text", "text": "Analyzing files..." }
            }
        }))
        .expect("thought update should parse");
        assert_eq!(
            thought,
            ParsedSessionUpdate {
                session_id: "sess-1".to_string(),
                kind: AcpUpdateKind::AgentThoughtChunk,
                text: "Analyzing files...".to_string(),
                tool: None,
            }
        );

        let tool = parse_session_update(&json!({
            "sessionId": "sess-1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "title": "Running cargo test"
            }
        }))
        .expect("tool update should parse");
        assert_eq!(
            tool,
            ParsedSessionUpdate {
                session_id: "sess-1".to_string(),
                kind: AcpUpdateKind::ToolActivity,
                text: "Running cargo test".to_string(),
                tool: Some(AcpToolUpdate {
                    title: "Running cargo test".to_string(),
                    status: AcpToolStatus::Running,
                    ..AcpToolUpdate::default()
                }),
            }
        );

        let title_only = parse_session_update(&json!({
            "sessionId": "sess-1",
            "update": {
                "title": "Reading Cargo.toml"
            }
        }))
        .expect("title-only update should parse as ToolActivity");
        assert_eq!(
            title_only,
            ParsedSessionUpdate {
                session_id: "sess-1".to_string(),
                kind: AcpUpdateKind::ToolActivity,
                text: "Reading Cargo.toml".to_string(),
                tool: Some(AcpToolUpdate {
                    title: "Reading Cargo.toml".to_string(),
                    status: AcpToolStatus::Running,
                    ..AcpToolUpdate::default()
                }),
            }
        );

        let array_other = parse_session_update(&json!({
            "sessionId": "sess-1",
            "update": {
                "sessionUpdate": "status_summary",
                "content": [
                    { "type": "text", "text": "Step 1" },
                    { "type": "text", "text": "  " },
                    { "type": "text", "text": "Step 2" }
                ]
            }
        }))
        .expect("array content update should parse");
        assert_eq!(
            array_other,
            ParsedSessionUpdate {
                session_id: "sess-1".to_string(),
                kind: AcpUpdateKind::OtherSummary,
                text: "Step 1 Step 2".to_string(),
                tool: None,
            }
        );

        assert!(
            parse_session_update(&json!({
                "sessionId": "   ",
                "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "ignored" } }
            }))
            .is_none()
        );
        assert!(
            parse_session_update(&json!({
                "sessionId": "sess-1",
                "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "" } }
            }))
            .is_none()
        );
        assert!(
            parse_session_update(&json!({
                "sessionId": "sess-1",
                "update": { "sessionUpdate": "status_summary", "content": { "type": "text", "text": "   " } }
            }))
            .is_none()
        );
    }

    #[test]
    fn parse_session_update_extracts_structured_acp_tool_call_and_updates() {
        let start = parse_session_update(&json!({
            "sessionId": "sess-1",
            "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": "tc-1",
                "title": "Read Cargo.toml",
                "kind": "read",
                "status": "in_progress",
                "rawInput": { "path": "Cargo.toml" }
            }
        }))
        .expect("structured tool_call should parse");
        assert_eq!(start.kind, AcpUpdateKind::ToolActivity);
        assert_eq!(start.text, "Read Cargo.toml");
        let start_tool = start.tool.expect("tool metadata should be present");
        assert_eq!(start_tool.tool_call_id, "tc-1");
        assert_eq!(start_tool.tool_name, "read");
        assert_eq!(start_tool.title, "Read Cargo.toml");
        assert_eq!(start_tool.status, AcpToolStatus::Running);
        assert!(start_tool.args.contains("Cargo.toml"));
        assert!(start_tool.output.is_empty());
        assert!(!start_tool.output_append);

        let completed = parse_session_update(&json!({
            "sessionId": "sess-1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc-1",
                "status": "completed",
                "content": [
                    {
                        "type": "content",
                        "content": { "type": "text", "text": "[workspace]" }
                    }
                ]
            }
        }))
        .expect("completed tool_call_update should parse");
        let completed_tool = completed.tool.expect("completed tool metadata");
        assert_eq!(completed_tool.tool_call_id, "tc-1");
        assert_eq!(completed_tool.status, AcpToolStatus::Completed);
        assert_eq!(completed_tool.output, "[workspace]");
        assert!(!completed_tool.output_append);

        let status_only = parse_session_update(&json!({
            "sessionId": "sess-1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc-2",
                "status": "completed"
            }
        }))
        .expect("status-only tool_call_update should parse");
        assert_eq!(status_only.kind, AcpUpdateKind::ToolActivity);
        assert_eq!(status_only.text, "");
        let status_tool = status_only.tool.expect("status-only tool metadata");
        assert_eq!(status_tool.tool_call_id, "tc-2");
        assert_eq!(status_tool.status, AcpToolStatus::Completed);

        let failed_diff = parse_session_update(&json!({
            "sessionId": "sess-1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc-3",
                "status": "failed",
                "content": [
                    {
                        "type": "diff",
                        "path": "src/main.rs",
                        "oldText": "a",
                        "newText": "b"
                    }
                ]
            }
        }))
        .expect("failed diff update should parse");
        let diff_tool = failed_diff.tool.expect("diff tool metadata");
        assert_eq!(diff_tool.status, AcpToolStatus::Failed);
        assert!(diff_tool.output.contains("src/main.rs"));

        let msg = parse_session_update(&json!({
            "sessionId": "sess-1",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "ok" }
            }
        }))
        .expect("msg");
        assert!(msg.tool.is_none());

        // Regression (Review Important #1 & #2):
        // 1) tool_call_update with toolCallId + kind (no title) must NOT emit bare tool_name as title/text.
        let bare_kind_update = parse_session_update(&json!({
            "sessionId": "sess-1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc-1",
                "kind": "read",
                "status": "completed",
                "rawOutput": "file contents"
            }
        }))
        .expect("bare-kind update should parse");
        assert_eq!(bare_kind_update.text, "");
        let bare_tool = bare_kind_update.tool.expect("tool metadata");
        assert_eq!(bare_tool.title, "");
        assert_eq!(bare_tool.tool_name, "read");
        assert_eq!(bare_tool.status, AcpToolStatus::Completed);
        assert_eq!(bare_tool.output, "file contents");

        // 2) tool_call_update with toolCallId + flat text content (no title) must keep output
        // strictly in tool.output and NOT leak multi-line output into text/activity.
        let flat_content_update = parse_session_update(&json!({
            "sessionId": "sess-1",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "tc-1",
                "status": "completed",
                "content": [
                    { "type": "text", "text": "line 1\nline 2 of huge output" }
                ]
            }
        }))
        .expect("flat content update should parse");
        assert_eq!(flat_content_update.text, "");
        let flat_tool = flat_content_update.tool.expect("flat tool metadata");
        assert_eq!(flat_tool.title, "");
        assert_eq!(flat_tool.output, "line 1\nline 2 of huge output");
    }

    #[test]
    fn parse_session_update_preserves_whitespace_and_newlines_for_stream_chunks_only() {
        // Message stream deltas must preserve leading/trailing spaces, indentation, and newline-only chunks.
        let message_deltas = ["Hello", " world", "\n\n", "  code"];
        let mut combined_message = String::new();
        for chunk in message_deltas {
            let parsed = parse_session_update(&json!({
                "sessionId": "sess-stream",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": chunk }
                }
            }))
            .unwrap_or_else(|| panic!("expected message chunk {chunk:?} to parse"));
            assert_eq!(parsed.kind, AcpUpdateKind::AgentMessageChunk);
            assert_eq!(parsed.text, chunk);
            combined_message.push_str(&parsed.text);
        }
        assert_eq!(combined_message, "Hello world\n\n  code");

        // Whitespace-only single space delta must also be preserved for message chunks.
        let space_only = parse_session_update(&json!({
            "sessionId": "sess-stream",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "   " }
            }
        }))
        .expect("whitespace-only message chunk must be preserved");
        assert_eq!(space_only.kind, AcpUpdateKind::AgentMessageChunk);
        assert_eq!(space_only.text, "   ");

        // Thought stream deltas must also preserve whitespace and newlines verbatim.
        let thought_deltas = ["Thinking", " hard", "\n", "  step 2"];
        let mut combined_thought = String::new();
        for chunk in thought_deltas {
            let parsed = parse_session_update(&json!({
                "sessionId": "sess-stream",
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": { "type": "text", "text": chunk }
                }
            }))
            .unwrap_or_else(|| panic!("expected thought chunk {chunk:?} to parse"));
            assert_eq!(parsed.kind, AcpUpdateKind::AgentThoughtChunk);
            assert_eq!(parsed.text, chunk);
            combined_thought.push_str(&parsed.text);
        }
        assert_eq!(combined_thought, "Thinking hard\n  step 2");

        // Array content in stream chunks concatenates non-empty blocks verbatim without trimming or extra spaces.
        let array_msg = parse_session_update(&json!({
            "sessionId": "sess-stream",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": [
                    { "type": "text", "text": "  fn " },
                    { "type": "text", "text": "" },
                    { "type": "text", "text": "main()\n" }
                ]
            }
        }))
        .expect("array message chunk should parse verbatim");
        assert_eq!(array_msg.kind, AcpUpdateKind::AgentMessageChunk);
        assert_eq!(array_msg.text, "  fn main()\n");

        // Stream chunk with empty content still falls back to trimmed title.
        let fallback_title = parse_session_update(&json!({
            "sessionId": "sess-stream",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "" },
                "title": "  Fallback summary  "
            }
        }))
        .expect("empty content should fall back to trimmed title");
        assert_eq!(fallback_title.kind, AcpUpdateKind::AgentMessageChunk);
        assert_eq!(fallback_title.text, "Fallback summary");

        // Non-stream summaries (ToolActivity / OtherSummary) continue to trim and reject whitespace-only content.
        let tool_trimmed = parse_session_update(&json!({
            "sessionId": "sess-stream",
            "update": {
                "sessionUpdate": "tool_call_update",
                "content": { "type": "text", "text": "  cargo clippy  " }
            }
        }))
        .expect("tool activity content should trim");
        assert_eq!(tool_trimmed.kind, AcpUpdateKind::ToolActivity);
        assert_eq!(tool_trimmed.text, "cargo clippy");

        let tool_ws_fallback = parse_session_update(&json!({
            "sessionId": "sess-stream",
            "update": {
                "sessionUpdate": "tool_call_update",
                "content": { "type": "text", "text": "   \n  " },
                "title": "  Running tests  "
            }
        }))
        .expect("whitespace-only tool content should fall back to trimmed title");
        assert_eq!(tool_ws_fallback.kind, AcpUpdateKind::ToolActivity);
        assert_eq!(tool_ws_fallback.text, "Running tests");
    }

    #[test]
    fn parse_permission_request_extracts_tool_summary_from_raw_input_fallbacks() {
        let cmd_req = parse_permission_request(&json!({
            "sessionId": "sess-1",
            "toolCall": {
                "toolCallId": "tc-1",
                "kind": "run_command",
                "title": "",
                "rawInput": { "CommandLine": "cargo test -p agent-desk-core" }
            },
            "options": [
                { "optionId": "allow-1", "name": "Allow once", "kind": "allow_once" },
                { "optionId": "deny-1", "name": "Reject once", "kind": "reject_once" }
            ]
        }))
        .expect("CommandLine fallback should parse");
        assert_eq!(cmd_req.session_id, "sess-1");
        assert_eq!(cmd_req.tool_call_id, "tc-1");
        assert_eq!(cmd_req.tool_name, "run_command");
        assert_eq!(cmd_req.summary, "cargo test -p agent-desk-core");
        assert_eq!(cmd_req.allow_option_id, "allow-1");
        assert_eq!(cmd_req.deny_option_id, "deny-1");
        let parsed_args: Value =
            serde_json::from_str(&cmd_req.args_json).expect("args_json should be valid JSON");
        assert_eq!(
            parsed_args,
            json!({ "CommandLine": "cargo test -p agent-desk-core" })
        );

        let lowercase_cmd_req = parse_permission_request(&json!({
            "sessionId": "sess-1b",
            "toolCall": {
                "toolCallId": "tc-1b",
                "kind": "execute",
                "title": "execute",
                "rawInput": { "command": "go test ./..." }
            },
            "options": []
        }))
        .expect("lowercase command fallback should parse");
        assert_eq!(lowercase_cmd_req.summary, "go test ./...");

        let path_req = parse_permission_request(&json!({
            "sessionId": "sess-2",
            "toolCall": {
                "toolCallId": "tc-2",
                "kind": "write_file",
                "title": "write_file",
                "rawInput": { "Path": "/Users/dev/repo/crates/core/src/lib.rs" }
            },
            "options": [
                { "optionId": "allow-2", "name": "Allow", "kind": "allow_once" }
            ]
        }))
        .expect("Path fallback should parse");
        assert_eq!(path_req.tool_name, "write_file");
        assert_eq!(path_req.summary, "write_file lib.rs");
        assert_eq!(path_req.allow_option_id, "allow-2");
        assert_eq!(path_req.deny_option_id, "");

        let empty_raw_req = parse_permission_request(&json!({
            "sessionId": "sess-3",
            "toolCall": {
                "toolCallId": "tc-3",
                "title": "Check status"
            },
            "options": []
        }))
        .expect("empty rawInput should parse");
        assert_eq!(empty_raw_req.tool_name, "Check status");
        assert_eq!(empty_raw_req.summary, "Check status");
        assert_eq!(empty_raw_req.args_json, "{}");
        assert!(empty_raw_req.questions.is_empty());
    }

    #[test]
    fn parse_permission_request_extracts_questions_and_prefers_first_question_summary() {
        let ask_req = parse_permission_request(&json!({
            "sessionId": "sess-q1",
            "toolCall": {
                "toolCallId": "tc-q1",
                "kind": "ask_question",
                "title": "Ask Question",
                "rawInput": {
                    "questions": [
                        {
                            "question": "Which storage engine?",
                            "options": ["(Recommended) SQLite", "Postgres"],
                            "isMultiSelect": false
                        },
                        {
                            "question": "Enable extensions?",
                            "options": ["FTS5", "JSON1"],
                            "is_multi_select": true
                        }
                    ]
                }
            },
            "options": [
                { "optionId": "allow-q", "name": "Allow once", "kind": "allow_once" },
                { "optionId": "deny-q", "name": "Reject once", "kind": "reject_once" }
            ]
        }))
        .expect("ask_question permission request should parse");

        assert_eq!(ask_req.tool_name, "ask_question");
        assert_eq!(ask_req.summary, "Which storage engine?");
        assert_eq!(ask_req.questions.len(), 2);
        assert_eq!(ask_req.questions[0].question, "Which storage engine?");
        assert_eq!(
            ask_req.questions[0].options,
            vec!["(Recommended) SQLite", "Postgres"]
        );
        assert!(!ask_req.questions[0].is_multi_select);
        assert_eq!(ask_req.questions[1].question, "Enable extensions?");
        assert!(ask_req.questions[1].is_multi_select);

        // Even when kind is generic and title is "Ask Question", rawInput.questions extracts items
        // and promotes questions[0].question as the summary.
        let generic_ask = parse_permission_request(&json!({
            "sessionId": "sess-q2",
            "toolCall": {
                "toolCallId": "tc-q2",
                "kind": "other",
                "title": "Ask Question",
                "rawInput": {
                    "questions": [
                        {
                            "question": "Proceed with migration?",
                            "options": ["Yes", "No"]
                        }
                    ]
                }
            },
            "options": []
        }))
        .expect("generic Ask Question request should parse");
        assert_eq!(generic_ask.summary, "Proceed with migration?");
        assert_eq!(generic_ask.questions.len(), 1);

        // When tool is ask_question/user_question with a custom title, first question still wins.
        let user_q = parse_permission_request(&json!({
            "sessionId": "sess-q3",
            "toolCall": {
                "toolCallId": "tc-q3",
                "kind": "user_question",
                "title": "Waiting on user",
                "rawInput": {
                    "questions": r#"[{"question":"Pick branch?","options":["main","dev"]}]"#
                }
            },
            "options": []
        }))
        .expect("user_question request should parse");
        assert_eq!(user_q.summary, "Pick branch?");
        assert_eq!(user_q.questions.len(), 1);
    }

    #[test]
    fn pending_permission_info_skips_serializing_empty_questions() {
        let empty = PendingPermissionInfo {
            id: "perm-empty".to_string(),
            session_id: "sess-1".to_string(),
            tool_name: "run_command".to_string(),
            summary: "cargo test".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 100,
            questions: Vec::new(),
            parent_session_id: None,
            subagent_name: None,
        };
        let empty_json = serde_json::to_value(&empty).expect("serialize empty questions");
        assert!(empty_json.get("questions").is_none());

        let with_q = PendingPermissionInfo {
            id: "perm-q".to_string(),
            session_id: "sess-1".to_string(),
            tool_name: "ask_question".to_string(),
            summary: "Pick DB?".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 200,
            questions: vec![AskQuestionItem {
                question: "Pick DB?".to_string(),
                options: vec!["SQLite".to_string()],
                is_multi_select: true,
            }],
            parent_session_id: None,
            subagent_name: None,
        };
        let q_json = serde_json::to_value(&with_q).expect("serialize with questions");
        assert_eq!(
            q_json["questions"],
            json!([{
                "question": "Pick DB?",
                "options": ["SQLite"],
                "isMultiSelect": true
            }])
        );
    }

    #[test]
    fn builders_and_outgoing_structs_emit_expected_acp_wire_payloads() {
        assert_eq!(
            build_initialize_params(),
            json!({ "protocolVersion": 1, "clientCapabilities": {} })
        );
        assert_eq!(
            build_session_new_params("/repo"),
            json!({ "cwd": "/repo", "mcpServers": [] })
        );
        assert_eq!(
            build_session_load_params("s-1", "/repo"),
            json!({ "sessionId": "s-1", "cwd": "/repo", "mcpServers": [] })
        );
        assert_eq!(
            build_session_prompt_params("s-1", "hi"),
            json!({ "sessionId": "s-1", "prompt": [{ "type": "text", "text": "hi" }] })
        );
        assert_eq!(
            build_session_cancel_params("s-1"),
            json!({ "sessionId": "s-1" })
        );
        assert_eq!(
            build_permission_selected_result("opt-1"),
            json!({ "outcome": { "outcome": "selected", "optionId": "opt-1" } })
        );
        assert_eq!(
            build_permission_cancelled_result(),
            json!({ "outcome": { "outcome": "cancelled" } })
        );

        let req_val =
            serde_json::to_value(RpcRequest::new(1, "initialize", build_initialize_params()))
                .expect("RpcRequest should serialize");
        assert_eq!(
            req_val,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": 1, "clientCapabilities": {} }
            })
        );

        let notif_val = serde_json::to_value(RpcNotification::new(
            "session/cancel",
            build_session_cancel_params("s-1"),
        ))
        .expect("RpcNotification should serialize");
        assert_eq!(
            notif_val,
            json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": { "sessionId": "s-1" }
            })
        );

        let ok_resp = serde_json::to_value(RpcOutgoingResponse::ok(
            json!(7),
            build_permission_selected_result("opt-1"),
        ))
        .expect("ok RpcOutgoingResponse should serialize");
        assert!(ok_resp.get("error").is_none());
        assert_eq!(
            ok_resp,
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "result": { "outcome": { "outcome": "selected", "optionId": "opt-1" } }
            })
        );

        let err_resp = serde_json::to_value(RpcOutgoingResponse::err(
            json!(9),
            -32601,
            "unsupported client method",
        ))
        .expect("err RpcOutgoingResponse should serialize");
        assert!(err_resp.get("result").is_none());
        assert_eq!(
            err_resp,
            json!({
                "jsonrpc": "2.0",
                "id": 9,
                "error": { "code": -32601, "message": "unsupported client method" }
            })
        );
    }

    #[test]
    fn parse_acp_models_dedupes_sets_default_and_builds_set_model_params() {
        let parsed = parse_acp_models(&json!({
            "sessionId": "sess-1",
            "models": {
                "currentModelId": "  claude-sonnet-4  ",
                "availableModels": [
                    { "modelId": "   ", "name": "Ignored Blank" },
                    { "modelId": "claude-sonnet-4", "name": "  Claude Sonnet 4  " },
                    { "modelId": "claude-sonnet-4", "name": "Duplicate Should Skip" },
                    { "modelId": "gemini-2.5-pro", "name": "   " },
                    { "modelId": "gpt-5" }
                ]
            }
        }));
        assert_eq!(
            parsed,
            ParsedAcpModels {
                current_model_id: Some("claude-sonnet-4".to_string()),
                models: vec![
                    AgentModelInfo {
                        id: "claude-sonnet-4".to_string(),
                        name: "Claude Sonnet 4".to_string(),
                        provider: String::new(),
                        is_default: true,
                    },
                    AgentModelInfo {
                        id: "gemini-2.5-pro".to_string(),
                        name: "gemini-2.5-pro".to_string(),
                        provider: String::new(),
                        is_default: false,
                    },
                    AgentModelInfo {
                        id: "gpt-5".to_string(),
                        name: "gpt-5".to_string(),
                        provider: String::new(),
                        is_default: false,
                    },
                ],
            }
        );

        // Missing or null models object yields empty default.
        assert_eq!(
            parse_acp_models(&json!({ "sessionId": "sess-1" })),
            ParsedAcpModels {
                models: Vec::new(),
                current_model_id: None,
            }
        );
        assert_eq!(
            parse_acp_models(&json!({ "sessionId": "sess-1", "models": null })),
            ParsedAcpModels {
                models: Vec::new(),
                current_model_id: None,
            }
        );

        // currentModelId without availableModels still preserves current_model_id.
        assert_eq!(
            parse_acp_models(&json!({
                "models": {
                    "currentModelId": "claude-sonnet-4",
                    "availableModels": []
                }
            })),
            ParsedAcpModels {
                models: Vec::new(),
                current_model_id: Some("claude-sonnet-4".to_string()),
            }
        );

        assert_eq!(
            build_session_set_model_params("sess-1", "gemini-2.5-pro"),
            json!({
                "sessionId": "sess-1",
                "modelId": "gemini-2.5-pro"
            })
        );
    }

    #[test]
    fn parse_config_option_models_prefers_category_flattens_groups_and_extracts_provider() {
        let parsed = parse_config_option_models(&json!({
            "configOptions": [
                {
                    "id": "model",
                    "currentValue": "wrong-id",
                    "options": [{ "value": "wrong-id", "name": "Wrong" }]
                },
                {
                    "id": "primary_llm",
                    "category": "MODEL",
                    "currentValue": "anthropic/claude-opus-4",
                    "options": [
                        {
                            "group": "Anthropic",
                            "options": [
                                { "value": "anthropic/claude-opus-4", "name": "Claude Opus 4" },
                                { "value": "anthropic/claude-opus-4", "name": "Dup" }
                            ]
                        },
                        {
                            "value": "openai/gpt-5",
                            "name": "GPT-5",
                            "provider": "openai-direct"
                        },
                        {
                            "value": "plain-model",
                            "name": "Plain"
                        }
                    ]
                }
            ]
        }));
        assert_eq!(
            parsed.current_model_id.as_deref(),
            Some("anthropic/claude-opus-4")
        );
        assert_eq!(
            parsed.models,
            vec![
                AgentModelInfo {
                    id: "anthropic/claude-opus-4".to_string(),
                    name: "Claude Opus 4".to_string(),
                    provider: "anthropic".to_string(),
                    is_default: true,
                },
                AgentModelInfo {
                    id: "openai/gpt-5".to_string(),
                    name: "GPT-5".to_string(),
                    provider: "openai-direct".to_string(),
                    is_default: false,
                },
                AgentModelInfo {
                    id: "plain-model".to_string(),
                    name: "Plain".to_string(),
                    provider: String::new(),
                    is_default: false,
                },
            ]
        );
    }

    #[test]
    fn agent_model_info_round_trips_provider_and_default_alias() {
        let plain = AgentModelInfo {
            id: "m1".to_string(),
            name: "Model 1".to_string(),
            provider: String::new(),
            is_default: true,
        };
        let plain_json = serde_json::to_value(&plain).expect("serialize plain");
        assert_eq!(
            plain_json,
            json!({ "id": "m1", "name": "Model 1", "isDefault": true })
        );

        let with_provider = AgentModelInfo {
            id: "openai/gpt-5".to_string(),
            name: "GPT-5".to_string(),
            provider: "openai".to_string(),
            is_default: false,
        };
        let with_json = serde_json::to_value(&with_provider).expect("serialize provider");
        assert_eq!(
            with_json,
            json!({
                "id": "openai/gpt-5",
                "name": "GPT-5",
                "provider": "openai",
                "isDefault": false
            })
        );

        let decoded: AgentModelInfo = serde_json::from_value(json!({
            "id": "gpt-5",
            "name": "GPT-5",
            "provider": "openai",
            "default": true
        }))
        .expect("deserialize Go default alias");
        assert!(decoded.is_default);
        assert_eq!(decoded.provider, "openai");
    }

    #[test]
    fn pending_permission_info_routes_effective_session_and_ownership() {
        let direct = PendingPermissionInfo {
            id: "perm-direct".to_string(),
            session_id: "sub".to_string(),
            tool_name: "run_command".to_string(),
            summary: "cargo test".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 100,
            questions: Vec::new(),
            parent_session_id: None,
            subagent_name: None,
        };
        let direct_json = serde_json::to_value(&direct).expect("serialize direct perm");
        assert!(direct_json.get("parentSessionId").is_none());
        assert!(direct_json.get("subagentName").is_none());
        assert_eq!(direct.effective_session_id(), "sub");
        assert!(direct.belongs_to_session("sub"));
        assert!(!direct.belongs_to_session("root"));

        let subagent_perm = PendingPermissionInfo {
            id: "perm-sub".to_string(),
            session_id: "sub".to_string(),
            tool_name: "run_command".to_string(),
            summary: "ls".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 200,
            questions: Vec::new(),
            parent_session_id: Some("root".to_string()),
            subagent_name: Some("Codebase Researcher".to_string()),
        };
        let sub_json = serde_json::to_value(&subagent_perm).expect("serialize sub perm");
        assert_eq!(sub_json["parentSessionId"], "root");
        assert_eq!(sub_json["subagentName"], "Codebase Researcher");
        assert_eq!(subagent_perm.effective_session_id(), "root");
        assert!(subagent_perm.belongs_to_session("sub"));
        assert!(subagent_perm.belongs_to_session("root"));
        assert!(!subagent_perm.belongs_to_session("other"));

        let blank_parent = PendingPermissionInfo {
            parent_session_id: Some("   ".to_string()),
            ..subagent_perm
        };
        assert_eq!(blank_parent.effective_session_id(), "sub");
    }

    fn resolved_test_attachment(
        kind: &str,
        name: &str,
        rel_path: &str,
        is_image: bool,
        abs_path: &Path,
    ) -> ResolvedPromptAttachment {
        ResolvedPromptAttachment {
            attachment: crate::models::PromptAttachment {
                id: format!("att-{name}"),
                kind: kind.to_string(),
                name: name.to_string(),
                rel_path: rel_path.to_string(),
                mime_type: "text/plain; charset=utf-8".to_string(),
                size_bytes: 0,
                is_image,
            },
            abs_path: abs_path.to_path_buf(),
        }
    }

    #[test]
    fn build_acp_prompt_text_strips_handoff_before_deduping_workspace_refs() {
        use crate::antigravity::{HANDOFF_END_MARKER, HANDOFF_START_MARKER};

        let ws_att = resolved_test_attachment(
            ATTACHMENT_KIND_WORKSPACE,
            "main.rs",
            "src/main.rs",
            false,
            Path::new("/ws/src/main.rs"),
        );

        // Handoff context mentions src/main.rs but the visible prompt does not:
        // the workspace ref must still be appended.
        let dispatched = format!(
            "{HANDOFF_START_MARKER}\nEarlier context heavily edited src/main.rs\n{HANDOFF_END_MARKER}\n\nPlease continue the refactor"
        );
        let text = build_acp_prompt_text(&dispatched, std::slice::from_ref(&ws_att));
        assert!(
            text.contains("\n\nAttached workspace file(s):\n- src/main.rs"),
            "expected workspace ref appended, got: {text:?}"
        );
        assert!(text.contains("Please continue the refactor"));
        // The handoff block itself is preserved in the dispatched text.
        assert!(text.contains(HANDOFF_START_MARKER));

        // Visible prompt already references the file -> no duplicate ref line.
        let mentioned = build_acp_prompt_text(
            "Please review src/main.rs now",
            std::slice::from_ref(&ws_att),
        );
        assert!(!mentioned.contains("Attached workspace file(s):"));

        // Duplicate workspace attachments collapse to a single ref.
        let dup = resolved_test_attachment(
            ATTACHMENT_KIND_WORKSPACE,
            "main.rs",
            "src/main.rs",
            false,
            Path::new("/ws/src/main.rs"),
        );
        let deduped = build_acp_prompt_text("go", &[ws_att.clone(), dup]);
        assert_eq!(deduped.matches("- src/main.rs").count(), 1);

        // Empty prompt with attachments falls back to the placeholder text.
        let fallback = build_acp_prompt_text("   \n ", std::slice::from_ref(&ws_att));
        assert!(fallback.starts_with(EMPTY_ATTACHMENT_PROMPT_FALLBACK));
        assert!(fallback.contains("- src/main.rs"));

        // No attachments -> prompt returned verbatim.
        assert_eq!(build_acp_prompt_text("  raw  ", &[]), "  raw  ");
    }

    #[test]
    fn build_acp_prompt_blocks_encodes_image_upload_resource_and_workspace_text_without_duplication()
     {
        let dir = std::env::temp_dir().join(format!(
            "agent_desk_wire_blocks_{}_{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        let png_path = dir.join("pixel.png");
        let png_bytes: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x01, 0x02, 0x03,
        ];
        fs::write(&png_path, png_bytes).expect("write png");
        let txt_path = dir.join("notes.txt");
        fs::write(&txt_path, "hello notes\n").expect("write txt");

        let image_att = ResolvedPromptAttachment {
            attachment: crate::models::PromptAttachment {
                mime_type: "image/png".to_string(),
                is_image: true,
                ..resolved_test_attachment(ATTACHMENT_KIND_UPLOAD, "pixel.png", "", true, &png_path)
                    .attachment
            },
            abs_path: png_path.clone(),
        };
        let text_att =
            resolved_test_attachment(ATTACHMENT_KIND_UPLOAD, "notes.txt", "", false, &txt_path);
        let ws_att = resolved_test_attachment(
            ATTACHMENT_KIND_WORKSPACE,
            "main.rs",
            "src/main.rs",
            false,
            Path::new("/ws/src/main.rs"),
        );

        let attachments = vec![image_att, text_att, ws_att];
        let blocks =
            build_acp_prompt_blocks("check these", &attachments).expect("blocks should build");

        // text + image + resource; workspace file contributes no extra block.
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0]["type"], "text");
        let text = blocks[0]["text"].as_str().expect("text block");
        assert!(text.contains("check these"));
        assert!(text.contains("\n- src/main.rs"));

        assert_eq!(
            blocks[1],
            json!({
                "type": "image",
                "data": BASE64_STANDARD.encode(png_bytes),
                "mimeType": "image/png",
            })
        );
        assert_eq!(
            blocks[2],
            json!({
                "type": "resource",
                "resource": {
                    "uri": format!("file://{}", txt_path.display()),
                    "mimeType": "text/plain; charset=utf-8",
                    "text": "hello notes\n",
                },
            })
        );

        // Missing file fails fast with Err.
        let missing = resolved_test_attachment(
            ATTACHMENT_KIND_UPLOAD,
            "gone.txt",
            "",
            false,
            &dir.join("does-not-exist.txt"),
        );
        assert!(build_acp_prompt_blocks("hi", &[missing]).is_err());

        // params wrapper embeds the blocks array.
        let params = build_session_prompt_params_with_blocks("sess-1", blocks);
        assert_eq!(params["sessionId"], "sess-1");
        assert_eq!(params["prompt"].as_array().map(Vec::len), Some(3));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_session_set_config_option_params_has_expected_shape() {
        assert_eq!(
            build_session_set_config_option_params("s1", "auto_approve", json!(false)),
            json!({
                "sessionId": "s1",
                "configId": "auto_approve",
                "value": false,
            })
        );
        assert_eq!(
            build_session_set_config_option_params("s1", "model", json!("claude")),
            json!({
                "sessionId": "s1",
                "configId": "model",
                "value": "claude",
            })
        );
    }

    #[test]
    fn build_session_set_mode_params_has_expected_shape() {
        assert_eq!(
            build_session_set_mode_params("s1", "accept-edits"),
            json!({
                "sessionId": "s1",
                "modeId": "accept-edits",
            })
        );
    }

    #[test]
    fn parse_acp_models_reads_cline_config_options_fallback() {
        let parsed = parse_acp_models(&json!({
            "sessionId": "s1",
            "configOptions": [
                { "id": "mode", "currentValue": "act", "options": [] },
                {
                    "id": "model",
                    "currentValue": "m2",
                    "options": [
                        { "value": "m1", "name": "Model One" },
                        { "value": "m2", "name": "Model Two" }
                    ]
                }
            ]
        }));
        assert_eq!(parsed.current_model_id.as_deref(), Some("m2"));
        assert_eq!(parsed.models.len(), 2);
        assert_eq!(parsed.models[0].id, "m1");
        assert_eq!(parsed.models[1].name, "Model Two");
        assert!(parsed.models[1].is_default);
    }

    #[test]
    fn build_cline_prompt_blocks_inlines_text_upload_and_rejects_images() {
        let dir = std::env::temp_dir().join(format!(
            "agent_desk_wire_cline_{}_{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        let txt_path = dir.join("notes.txt");
        fs::write(&txt_path, "hello cline\n").expect("write txt");

        let text_att =
            resolved_test_attachment(ATTACHMENT_KIND_UPLOAD, "notes.txt", "", false, &txt_path);
        let ws_att = resolved_test_attachment(
            ATTACHMENT_KIND_WORKSPACE,
            "main.rs",
            "src/main.rs",
            false,
            Path::new("/ws/src/main.rs"),
        );
        let blocks = build_cline_prompt_blocks("check", &[text_att, ws_att]).expect("cline blocks");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0]["type"], "text");
        let text = blocks[0]["text"].as_str().expect("text");
        assert!(text.contains("check"));
        assert!(text.contains("\n- src/main.rs"));
        assert!(text.contains("Attached file: notes.txt"));
        assert!(text.contains("hello cline"));

        let img_att = resolved_test_attachment(
            ATTACHMENT_KIND_UPLOAD,
            "pixel.png",
            "",
            true,
            &dir.join("pixel.png"),
        );
        let err = build_cline_prompt_blocks("look", &[img_att]).expect_err("image rejected");
        assert!(err.to_string().contains(CLINE_IMAGE_UNSUPPORTED_CODE));
        assert!(err.to_string().contains("Cline chỉ hỗ trợ tệp văn bản"));

        let _ = fs::remove_dir_all(&dir);
    }
}
