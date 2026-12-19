use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::models::CoreError;

/// Top-level key written by `agent-desk` inside `~/.gemini/config/hooks.json`.
pub const HOOK_ENTRY_KEY: &str = "agent-desk";

/// Default local HTTP port targeted by the `agent-desk hook` CLI runner.
pub const DEFAULT_HOOK_PORT: u16 = 7420;

const MAX_HOOK_RESPONSE_BYTES: usize = 1024 * 1024;
const PER_ADDR_CONNECT_CAP: Duration = Duration::from_secs(3);

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Returns the default Antigravity hooks configuration path under `home_dir`.
pub fn default_antigravity_hooks_path(home_dir: &Path) -> PathBuf {
    home_dir.join(".gemini").join("config").join("hooks.json")
}

/// Tool call metadata attached to Antigravity `PreToolUse` / `PostToolUse` hook payloads.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookToolCall {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub args: Value,
}

/// JSON payload delivered on stdin by Antigravity IDE hook invocations.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookEventPayload {
    #[serde(default)]
    pub conversation_id: String,
    #[serde(default)]
    pub workspace_paths: Vec<String>,
    #[serde(default)]
    pub transcript_path: String,
    #[serde(default)]
    pub artifact_directory_path: String,
    #[serde(default)]
    pub model_name: String,
    #[serde(default)]
    pub last_user_input: String,
    #[serde(default)]
    pub hook_event_name: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub termination_reason: String,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub fully_idle: bool,
    #[serde(default)]
    pub continuation_active: bool,
    #[serde(default)]
    pub step_idx: i64,
    #[serde(default)]
    pub tool_call: Option<HookToolCall>,
}

/// Evaluates whether an optional JSON value represents a truthy boolean flag.
pub fn is_truthy_json_flag(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(true)) => true,
        Some(Value::Number(n)) => n.as_i64() == Some(1) || n.as_u64() == Some(1),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            trimmed.eq_ignore_ascii_case("true") || trimmed == "1"
        }
        _ => false,
    }
}

/// Determines whether a `PreToolUse` hook payload requires remote approval interception.
pub fn should_intercept_pre_tool_use(payload: &HookEventPayload) -> bool {
    let Some(tool_call) = payload.tool_call.as_ref() else {
        return false;
    };
    crate::questions::is_ask_tool(&tool_call.name)
        || (tool_call.name == "run_command"
            && is_truthy_json_flag(tool_call.args.get("BypassSandbox")))
}

/// Returns the safe fallback JSON response when the local server cannot handle a hook event.
pub fn fallback_hook_response(event: &str) -> &'static str {
    match event {
        "PreToolUse" => r#"{"decision":"ask"}"#,
        "Stop" => r#"{"decision":"allow"}"#,
        _ => "{}",
    }
}

/// Returns the HTTP timeout for the given hook lifecycle event.
pub fn hook_timeout_for_event(event: &str) -> Duration {
    match event {
        "PreToolUse" => Duration::from_secs(590),
        _ => Duration::from_secs(10),
    }
}

/// Resolves the local hook server base URL using a custom environment lookup function.
pub fn resolve_hook_node_url_from_lookup(get: impl Fn(&str) -> Option<String>) -> String {
    if let Some(raw_url) = get("AGENT_DESK_NODE_URL") {
        let trimmed = raw_url.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    let port = get("AGENT_DESK_PORT")
        .and_then(|raw| raw.trim().parse::<u16>().ok())
        .filter(|&port| port != 0)
        .unwrap_or(DEFAULT_HOOK_PORT);

    format!("http://127.0.0.1:{port}")
}

/// Resolves the local hook server base URL from process environment variables.
pub fn resolve_hook_node_url() -> String {
    resolve_hook_node_url_from_lookup(|key| std::env::var(key).ok())
}

/// Opt-in atomic installer for the `"agent-desk"` entry in `~/.gemini/config/hooks.json`.
///
/// Preserves every other top-level key (such as `"agent-manager"`). If an existing file
/// contains invalid JSON or a non-object root, returns `CoreError::Parse` without overwriting.
pub fn install_antigravity_hooks(
    hooks_path: &Path,
    exe_path: &Path,
    port: Option<u16>,
) -> Result<(), CoreError> {
    let mut root = read_hooks_object(hooks_path)?.unwrap_or_default();

    let cmd = |event: &str| build_hook_command(exe_path, port, event);
    let entry = json!({
        "enabled": true,
        "SessionStart": [
            {
                "type": "command",
                "command": cmd("SessionStart"),
                "timeout": 5
            }
        ],
        "PreToolUse": [
            {
                "matcher": "run_command|ask_question",
                "hooks": [
                    {
                        "type": "command",
                        "command": cmd("PreToolUse"),
                        "timeout": 600
                    }
                ]
            }
        ],
        "PostToolUse": [
            {
                "matcher": "run_command|ask_question",
                "hooks": [
                    {
                        "type": "command",
                        "command": cmd("PostToolUse"),
                        "timeout": 5
                    }
                ]
            }
        ],
        "PostInvocation": [
            {
                "type": "command",
                "command": cmd("PostInvocation"),
                "timeout": 10
            }
        ],
        "Stop": [
            {
                "type": "command",
                "command": cmd("Stop"),
                "timeout": 10
            }
        ]
    });

    root.insert(HOOK_ENTRY_KEY.to_string(), entry);
    write_json_atomic(hooks_path, &Value::Object(root))
}

/// Read-only inspection result for the `"agent-desk"` entry in `~/.gemini/config/hooks.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityHooksStatus {
    pub installed: bool,
    pub configured_port: Option<u16>,
    pub command_preview: Option<String>,
    pub hooks_path: PathBuf,
}

/// Inspects `hooks_path` read-only and reports whether the `"agent-desk"` entry is installed
/// and which local HTTP port its commands target.
pub fn inspect_antigravity_hooks(hooks_path: &Path) -> Result<AntigravityHooksStatus, CoreError> {
    let hooks_path_buf = hooks_path.to_path_buf();
    let Some(root) = read_hooks_object(hooks_path)? else {
        return Ok(AntigravityHooksStatus {
            installed: false,
            configured_port: None,
            command_preview: None,
            hooks_path: hooks_path_buf,
        });
    };

    let Some(entry) = root.get(HOOK_ENTRY_KEY) else {
        return Ok(AntigravityHooksStatus {
            installed: false,
            configured_port: None,
            command_preview: None,
            hooks_path: hooks_path_buf,
        });
    };

    let command_preview = entry
        .get("PreToolUse")
        .and_then(|v| v.get(0))
        .and_then(|v| v.get("hooks"))
        .and_then(|v| v.get(0))
        .and_then(|v| v.get("command"))
        .and_then(Value::as_str)
        .or_else(|| {
            entry
                .get("SessionStart")
                .and_then(|v| v.get(0))
                .and_then(|v| v.get("command"))
                .and_then(Value::as_str)
        })
        .map(ToString::to_string);

    let configured_port = command_preview.as_deref().map(|cmd| {
        if let Some(rest) = cmd.strip_prefix("AGENT_DESK_PORT=")
            && let Some(port_str) = rest.split_whitespace().next()
            && let Ok(port) = port_str.parse::<u16>()
            && port > 0
        {
            port
        } else {
            DEFAULT_HOOK_PORT
        }
    });

    Ok(AntigravityHooksStatus {
        installed: true,
        configured_port,
        command_preview,
        hooks_path: hooks_path_buf,
    })
}

/// Removes only the `"agent-desk"` entry from `~/.gemini/config/hooks.json`.
///
/// Returns `Ok(false)` as a clean no-op when `hooks_path` does not exist or does not
/// contain an `"agent-desk"` entry.
pub fn uninstall_antigravity_hooks(hooks_path: &Path) -> Result<bool, CoreError> {
    let Some(mut root) = read_hooks_object(hooks_path)? else {
        return Ok(false);
    };
    if root.remove(HOOK_ENTRY_KEY).is_none() {
        return Ok(false);
    }
    write_json_atomic(hooks_path, &Value::Object(root))?;
    Ok(true)
}

/// Posts a hook event payload over HTTP/1.1 using pure `std::net::TcpStream` and returns
/// the server response body or a safe fallback response on any failure.
pub fn run_hook_cli(event: &str, stdin_body: &[u8], node_url: &str, timeout: Duration) -> String {
    post_hook_http(event, stdin_body, node_url, timeout)
        .unwrap_or_else(|| fallback_hook_response(event).to_string())
}

fn quote_shell_double(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().saturating_add(2));
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' | '"' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn build_hook_command(exe_path: &Path, port: Option<u16>, event: &str) -> String {
    let quoted_exe = quote_shell_double(&exe_path.to_string_lossy());
    match port.filter(|&p| p != 0 && p != DEFAULT_HOOK_PORT) {
        Some(custom_port) => format!("AGENT_DESK_PORT={custom_port} {quoted_exe} hook {event}"),
        None => format!("{quoted_exe} hook {event}"),
    }
}

fn read_hooks_object(hooks_path: &Path) -> Result<Option<Map<String, Value>>, CoreError> {
    let raw = match fs::read_to_string(hooks_path) {
        Ok(content) => content,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(CoreError::Io(err)),
    };

    if raw.trim().is_empty() {
        return Ok(Some(Map::new()));
    }

    let parsed: Value = serde_json::from_str(&raw)
        .map_err(|err| CoreError::Parse(format!("invalid existing hooks.json: {err}")))?;

    match parsed {
        Value::Object(map) => Ok(Some(map)),
        _ => Err(CoreError::Parse(
            "existing hooks.json root must be a JSON object".to_string(),
        )),
    }
}

fn write_json_atomic(path: &Path, value: &Value) -> Result<(), CoreError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let mut serialized = serde_json::to_string_pretty(value)
        .map_err(|err| CoreError::Parse(format!("failed to serialize hooks.json: {err}")))?;
    serialized.push('\n');

    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("hooks.json");
    let tmp_name = format!("{file_name}.tmp.{}.{seq}", std::process::id());
    let tmp_path = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    };

    if let Err(err) = fs::write(&tmp_path, serialized) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::Io(err));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(CoreError::Io(err));
    }

    Ok(())
}

struct ParsedHttpTarget {
    host: String,
    port: u16,
    host_header: String,
    request_path: String,
}

fn is_safe_event_segment(event: &str) -> bool {
    !event.is_empty()
        && !event
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7f || matches!(b, b'/' | b'?' | b'#' | b'\\'))
}

fn parse_http_target(node_url: &str, event: &str) -> Option<ParsedHttpTarget> {
    if !is_safe_event_segment(event) {
        return None;
    }

    let trimmed = node_url.trim();
    if trimmed.len() < 7 || !trimmed.is_char_boundary(7) {
        return None;
    }
    if !trimmed[..7].eq_ignore_ascii_case("http://") {
        return None;
    }
    let rest = &trimmed[7..];
    if rest.is_empty() || rest.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return None;
    }

    let (authority, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };

    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('?')
        || authority.contains('#')
    {
        return None;
    }

    let (host, port, host_header) = if let Some(after_open) = authority.strip_prefix('[') {
        let close_idx = after_open.find(']')?;
        let ipv6_host = &after_open[..close_idx];
        if ipv6_host.is_empty() || ipv6_host.contains('[') {
            return None;
        }
        let remainder = &after_open[close_idx.checked_add(1)?..];
        let port = if remainder.is_empty() {
            80
        } else {
            let port_str = remainder.strip_prefix(':')?;
            let parsed = port_str.parse::<u16>().ok()?;
            if parsed == 0 {
                return None;
            }
            parsed
        };
        let host_header = if port == 80 {
            format!("[{ipv6_host}]")
        } else {
            format!("[{ipv6_host}]:{port}")
        };
        (ipv6_host.to_string(), port, host_header)
    } else {
        if authority.contains('[') || authority.contains(']') {
            return None;
        }
        let (host, port) = match authority.split_once(':') {
            Some((h, port_str)) => {
                if h.is_empty() || port_str.contains(':') {
                    return None;
                }
                let parsed = port_str.parse::<u16>().ok()?;
                if parsed == 0 {
                    return None;
                }
                (h, parsed)
            }
            None => (authority, 80),
        };
        if host.is_empty() {
            return None;
        }
        let host_header = if port == 80 {
            host.to_string()
        } else {
            format!("{host}:{port}")
        };
        (host.to_string(), port, host_header)
    };

    let clean_base = raw_path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/');
    let request_path = if clean_base.is_empty() {
        format!("/hook/{event}")
    } else {
        format!("{clean_base}/hook/{event}")
    };

    Some(ParsedHttpTarget {
        host,
        port,
        host_header,
        request_path,
    })
}

fn post_hook_http(
    event: &str,
    stdin_body: &[u8],
    node_url: &str,
    timeout: Duration,
) -> Option<String> {
    let target = parse_http_target(node_url, event)?;
    let effective_timeout = if timeout.is_zero() {
        hook_timeout_for_event(event)
    } else {
        timeout
    };

    let addrs: Vec<SocketAddr> = (target.host.as_str(), target.port)
        .to_socket_addrs()
        .ok()?
        .collect();
    if addrs.is_empty() {
        return None;
    }

    let deadline = Instant::now().checked_add(effective_timeout)?;
    let mut stream = connect_any_addr(&addrs, deadline)?;

    let io_timeout = deadline.saturating_duration_since(Instant::now());
    if io_timeout.is_zero() {
        return None;
    }
    let _ = stream.set_write_timeout(Some(io_timeout));
    let _ = stream.set_read_timeout(Some(io_timeout));

    let request_head = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        target.request_path,
        target.host_header,
        stdin_body.len()
    );
    stream.write_all(request_head.as_bytes()).ok()?;
    if !stdin_body.is_empty() {
        stream.write_all(stdin_body).ok()?;
    }
    stream.flush().ok()?;

    let raw_response = read_bounded_response(&mut stream, deadline)?;
    parse_http_response_body(&raw_response)
}

fn connect_any_addr(addrs: &[SocketAddr], deadline: Instant) -> Option<TcpStream> {
    let cap_each = addrs.len() > 1;
    for &addr in addrs {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let step_timeout = if cap_each {
            remaining.min(PER_ADDR_CONNECT_CAP)
        } else {
            remaining
        };
        if let Ok(stream) = TcpStream::connect_timeout(&addr, step_timeout) {
            return Some(stream);
        }
    }
    None
}

fn read_bounded_response(stream: &mut TcpStream, deadline: Instant) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let _ = stream.set_read_timeout(Some(remaining));

        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if out.len().saturating_add(n) > MAX_HOOK_RESPONSE_BYTES {
                    return None;
                }
                out.extend_from_slice(&buf[..n]);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }

    Some(out)
}

fn parse_http_response_body(raw: &[u8]) -> Option<String> {
    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let body_start = header_end.checked_add(4)?;
    let header_str = std::str::from_utf8(&raw[..header_end]).ok()?;
    let raw_body = &raw[body_start..];

    let mut lines = header_str.split("\r\n");
    let status_line = lines.next()?;
    let mut status_parts = status_line.split_ascii_whitespace();
    let http_version = status_parts.next()?;
    if !http_version.starts_with("HTTP/") {
        return None;
    }
    let status_code = status_parts.next()?.parse::<u16>().ok()?;
    if status_code != 200 {
        return None;
    }

    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("transfer-encoding") {
            if value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("chunked"))
            {
                is_chunked = true;
            }
        } else if name.trim().eq_ignore_ascii_case("content-length") {
            let parsed = value.trim().parse::<usize>().ok()?;
            if let Some(prev) = content_length
                && prev != parsed
            {
                return None;
            }
            content_length = Some(parsed);
        }
    }

    let decoded_bytes = if is_chunked {
        decode_chunked_body(raw_body)?
    } else if let Some(expected_len) = content_length {
        if raw_body.len() < expected_len {
            return None;
        }
        raw_body[..expected_len].to_vec()
    } else {
        raw_body.to_vec()
    };

    let body_text = std::str::from_utf8(&decoded_bytes).ok()?.trim();
    if body_text.is_empty() {
        return None;
    }
    Some(body_text.to_string())
}

fn decode_chunked_body(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = 0usize;

    loop {
        let rel_crlf = input.get(pos..)?.windows(2).position(|w| w == b"\r\n")?;
        let size_line_end = pos.checked_add(rel_crlf)?;
        let size_line = std::str::from_utf8(input.get(pos..size_line_end)?).ok()?;
        let size_hex = size_line.split(';').next()?.trim();
        if size_hex.is_empty() {
            return None;
        }
        let chunk_size = usize::from_str_radix(size_hex, 16).ok()?;
        pos = size_line_end.checked_add(2)?;

        if chunk_size == 0 {
            // Require either final CRLF or trailers ending with CRLFCRLF.
            let tail = input.get(pos..)?;
            if tail.starts_with(b"\r\n") || tail.windows(4).any(|w| w == b"\r\n\r\n") {
                return Some(out);
            }
            return None;
        }

        let chunk_end = pos.checked_add(chunk_size)?;
        let chunk = input.get(pos..chunk_end)?;
        if out.len().saturating_add(chunk.len()) > MAX_HOOK_RESPONSE_BYTES {
            return None;
        }
        out.extend_from_slice(chunk);

        let crlf_end = chunk_end.checked_add(2)?;
        if input.get(chunk_end..crlf_end) != Some(b"\r\n") {
            return None;
        }
        pos = crlf_end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-hooks-test-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            Self { path: dir }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn default_hooks_path_joins_gemini_config_hooks_json() {
        assert_eq!(
            default_antigravity_hooks_path(Path::new("/Users/dev")),
            PathBuf::from("/Users/dev/.gemini/config/hooks.json")
        );
    }

    #[test]
    fn payload_deserializes_camel_case_and_defaults_missing_fields() {
        let raw = r#"{
            "conversationId": "conv-1",
            "workspacePaths": ["/repo/a"],
            "hookEventName": "PreToolUse",
            "stepIdx": 7,
            "fullyIdle": true,
            "toolCall": {
                "name": "run_command",
                "args": { "BypassSandbox": true, "CommandLine": "git push" }
            },
            "futureExtraField": 42
        }"#;
        let payload: HookEventPayload = serde_json::from_str(raw).unwrap();
        assert_eq!(payload.conversation_id, "conv-1");
        assert_eq!(payload.workspace_paths, vec!["/repo/a"]);
        assert_eq!(payload.hook_event_name, "PreToolUse");
        assert_eq!(payload.step_idx, 7);
        assert!(payload.fully_idle);
        assert!(!payload.continuation_active);
        let tc = payload.tool_call.as_ref().unwrap();
        assert_eq!(tc.name, "run_command");
        assert_eq!(tc.args.get("BypassSandbox"), Some(&serde_json::json!(true)));
    }

    #[test]
    fn truthy_json_flag_accepts_expected_forms_only() {
        assert!(is_truthy_json_flag(Some(&serde_json::json!(true))));
        assert!(is_truthy_json_flag(Some(&serde_json::json!(1))));
        assert!(is_truthy_json_flag(Some(&serde_json::json!("true"))));
        assert!(is_truthy_json_flag(Some(&serde_json::json!(" TRUE "))));
        assert!(is_truthy_json_flag(Some(&serde_json::json!("1"))));
        assert!(is_truthy_json_flag(Some(&serde_json::json!(" 1 "))));

        assert!(!is_truthy_json_flag(None));
        assert!(!is_truthy_json_flag(Some(&serde_json::json!(false))));
        assert!(!is_truthy_json_flag(Some(&serde_json::json!(0))));
        assert!(!is_truthy_json_flag(Some(&serde_json::json!(2))));
        assert!(!is_truthy_json_flag(Some(&serde_json::json!(-1))));
        assert!(!is_truthy_json_flag(Some(&serde_json::json!(1.0))));
        assert!(!is_truthy_json_flag(Some(&serde_json::json!("false"))));
        assert!(!is_truthy_json_flag(Some(&serde_json::json!("0"))));
        assert!(!is_truthy_json_flag(Some(&serde_json::json!("yes"))));
        assert!(!is_truthy_json_flag(Some(&serde_json::Value::Null)));
    }

    #[test]
    fn should_intercept_pre_tool_use_checks_ask_question_and_bypass_sandbox() {
        let ask = HookEventPayload {
            tool_call: Some(HookToolCall {
                name: "ask_question".to_string(),
                args: serde_json::json!({}),
            }),
            ..Default::default()
        };
        assert!(should_intercept_pre_tool_use(&ask));

        let user_question = HookEventPayload {
            tool_call: Some(HookToolCall {
                name: "user_question".to_string(),
                args: serde_json::json!({}),
            }),
            ..Default::default()
        };
        assert!(should_intercept_pre_tool_use(&user_question));

        let ask_upper = HookEventPayload {
            tool_call: Some(HookToolCall {
                name: " USER_QUESTION ".to_string(),
                args: serde_json::json!({}),
            }),
            ..Default::default()
        };
        assert!(should_intercept_pre_tool_use(&ask_upper));

        let run_bypass_bool = HookEventPayload {
            tool_call: Some(HookToolCall {
                name: "run_command".to_string(),
                args: serde_json::json!({"BypassSandbox": true}),
            }),
            ..Default::default()
        };
        assert!(should_intercept_pre_tool_use(&run_bypass_bool));

        let run_bypass_str = HookEventPayload {
            tool_call: Some(HookToolCall {
                name: "run_command".to_string(),
                args: serde_json::json!({"BypassSandbox": "1"}),
            }),
            ..Default::default()
        };
        assert!(should_intercept_pre_tool_use(&run_bypass_str));

        let run_sandboxed = HookEventPayload {
            tool_call: Some(HookToolCall {
                name: "run_command".to_string(),
                args: serde_json::json!({"BypassSandbox": false}),
            }),
            ..Default::default()
        };
        assert!(!should_intercept_pre_tool_use(&run_sandboxed));

        let other_tool = HookEventPayload {
            tool_call: Some(HookToolCall {
                name: "read_file".to_string(),
                args: serde_json::json!({"BypassSandbox": true}),
            }),
            ..Default::default()
        };
        assert!(!should_intercept_pre_tool_use(&other_tool));

        assert!(!should_intercept_pre_tool_use(&HookEventPayload::default()));
    }

    #[test]
    fn fallback_response_and_timeout_match_event_rules() {
        assert_eq!(
            fallback_hook_response("PreToolUse"),
            r#"{"decision":"ask"}"#
        );
        assert_eq!(fallback_hook_response("Stop"), r#"{"decision":"allow"}"#);
        assert_eq!(fallback_hook_response("PostToolUse"), "{}");
        assert_eq!(fallback_hook_response("SessionStart"), "{}");

        assert_eq!(
            hook_timeout_for_event("PreToolUse"),
            Duration::from_secs(590)
        );
        assert_eq!(hook_timeout_for_event("Stop"), Duration::from_secs(10));
        assert_eq!(
            hook_timeout_for_event("PostInvocation"),
            Duration::from_secs(10)
        );
    }

    #[test]
    fn resolve_hook_node_url_prefers_explicit_url_then_port_then_default() {
        let explicit = resolve_hook_node_url_from_lookup(|k| match k {
            "AGENT_DESK_NODE_URL" => Some("  http://127.0.0.1:9999///  ".to_string()),
            "AGENT_DESK_PORT" => Some("8080".to_string()),
            _ => None,
        });
        assert_eq!(explicit, "http://127.0.0.1:9999");

        let custom_port = resolve_hook_node_url_from_lookup(|k| match k {
            "AGENT_DESK_NODE_URL" => Some("   ".to_string()),
            "AGENT_DESK_PORT" => Some(" 7421 ".to_string()),
            _ => None,
        });
        assert_eq!(custom_port, "http://127.0.0.1:7421");

        let invalid_port = resolve_hook_node_url_from_lookup(|k| match k {
            "AGENT_DESK_PORT" => Some("0".to_string()),
            _ => None,
        });
        assert_eq!(invalid_port, "http://127.0.0.1:7420");

        let fallback = resolve_hook_node_url_from_lookup(|_| None);
        assert_eq!(fallback, "http://127.0.0.1:7420");
    }

    #[test]
    fn install_preserves_agent_manager_quotes_spaces_and_handles_custom_port() {
        let dir = TempDir::new("install-preserve");
        let hooks_path = dir.path().join("config").join("hooks.json");
        std::fs::create_dir_all(hooks_path.parent().unwrap()).unwrap();
        std::fs::write(
            &hooks_path,
            r#"{
  "agent-manager": {
    "enabled": true,
    "Stop": [{"type": "command", "command": "/usr/local/bin/agent-manager hook Stop", "timeout": 10}]
  }
}"#,
        )
        .unwrap();

        let exe = Path::new(r#"/Applications/Agent Desk/bin/agent-desk"#);
        install_antigravity_hooks(&hooks_path, exe, Some(7421)).unwrap();

        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&hooks_path).unwrap()).unwrap();

        // Preserves existing "agent-manager" entry untouched.
        assert_eq!(written["agent-manager"]["enabled"], serde_json::json!(true));
        assert_eq!(
            written["agent-manager"]["Stop"][0]["command"],
            serde_json::json!("/usr/local/bin/agent-manager hook Stop")
        );

        let desk = &written[HOOK_ENTRY_KEY];
        assert_eq!(desk["enabled"], serde_json::json!(true));
        assert_eq!(
            desk["SessionStart"][0]["command"],
            serde_json::json!(
                r#"AGENT_DESK_PORT=7421 "/Applications/Agent Desk/bin/agent-desk" hook SessionStart"#
            )
        );
        assert_eq!(desk["SessionStart"][0]["timeout"], serde_json::json!(5));
        assert_eq!(
            desk["PreToolUse"][0]["matcher"],
            serde_json::json!("run_command|ask_question")
        );
        assert_eq!(
            desk["PreToolUse"][0]["hooks"][0]["command"],
            serde_json::json!(
                r#"AGENT_DESK_PORT=7421 "/Applications/Agent Desk/bin/agent-desk" hook PreToolUse"#
            )
        );
        assert_eq!(
            desk["PreToolUse"][0]["hooks"][0]["timeout"],
            serde_json::json!(600)
        );
        assert_eq!(
            desk["PostToolUse"][0]["matcher"],
            serde_json::json!("run_command|ask_question")
        );
        assert_eq!(
            desk["PostToolUse"][0]["hooks"][0]["timeout"],
            serde_json::json!(5)
        );
        assert_eq!(desk["PostInvocation"][0]["timeout"], serde_json::json!(10));
        assert_eq!(desk["Stop"][0]["timeout"], serde_json::json!(10));

        // Re-installing with default port omits AGENT_DESK_PORT prefix and escapes quotes/backslashes.
        let special_exe = Path::new(r#"/tmp/a\"b/agent-desk"#);
        install_antigravity_hooks(&hooks_path, special_exe, Some(DEFAULT_HOOK_PORT)).unwrap();
        let written2: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&hooks_path).unwrap()).unwrap();
        assert_eq!(
            written2[HOOK_ENTRY_KEY]["Stop"][0]["command"],
            serde_json::json!(r#""/tmp/a\\\"b/agent-desk" hook Stop"#)
        );
    }

    #[test]
    fn install_rejects_corrupt_or_non_object_json_without_overwriting() {
        let dir = TempDir::new("install-invalid");
        let hooks_path = dir.path().join("hooks.json");
        std::fs::create_dir_all(dir.path()).unwrap();

        let corrupt = "{ not valid json";
        std::fs::write(&hooks_path, corrupt).unwrap();
        let err =
            install_antigravity_hooks(&hooks_path, Path::new("/bin/agent-desk"), None).unwrap_err();
        assert!(matches!(err, CoreError::Parse(_)));
        assert_eq!(std::fs::read_to_string(&hooks_path).unwrap(), corrupt);

        let array_json = "[1, 2, 3]";
        std::fs::write(&hooks_path, array_json).unwrap();
        let err =
            install_antigravity_hooks(&hooks_path, Path::new("/bin/agent-desk"), None).unwrap_err();
        assert!(matches!(err, CoreError::Parse(_)));
        assert_eq!(std::fs::read_to_string(&hooks_path).unwrap(), array_json);

        // Empty/whitespace file is accepted and initialized as {}.
        std::fs::write(&hooks_path, "   \n  ").unwrap();
        install_antigravity_hooks(&hooks_path, Path::new("/bin/agent-desk"), None).unwrap();
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&hooks_path).unwrap()).unwrap();
        assert_eq!(written[HOOK_ENTRY_KEY]["enabled"], serde_json::json!(true));
    }

    #[test]
    fn uninstall_is_noop_when_missing_and_removes_only_agent_desk_key() {
        let dir = TempDir::new("uninstall");
        let hooks_path = dir.path().join("hooks.json");

        // Missing file -> Ok(false), file still absent.
        assert!(!uninstall_antigravity_hooks(&hooks_path).unwrap());
        assert!(!hooks_path.exists());

        // File without agent-desk key -> Ok(false).
        std::fs::create_dir_all(dir.path()).unwrap();
        std::fs::write(
            &hooks_path,
            r#"{"agent-manager":{"enabled":true},"other":{"x":1}}"#,
        )
        .unwrap();
        assert!(!uninstall_antigravity_hooks(&hooks_path).unwrap());

        install_antigravity_hooks(&hooks_path, Path::new("/bin/agent-desk"), None).unwrap();
        assert!(uninstall_antigravity_hooks(&hooks_path).unwrap());

        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&hooks_path).unwrap()).unwrap();
        assert!(after.get(HOOK_ENTRY_KEY).is_none());
        assert_eq!(after["agent-manager"]["enabled"], serde_json::json!(true));
        assert_eq!(after["other"]["x"], serde_json::json!(1));

        // Second uninstall is a clean no-op.
        assert!(!uninstall_antigravity_hooks(&hooks_path).unwrap());
    }

    #[test]
    fn parse_http_target_supports_ipv4_ipv6_localhost_base_path_and_rejects_unsafe_inputs() {
        let v4 = parse_http_target("http://127.0.0.1:7420", "PreToolUse").unwrap();
        assert_eq!(v4.host, "127.0.0.1");
        assert_eq!(v4.port, 7420);
        assert_eq!(v4.host_header, "127.0.0.1:7420");
        assert_eq!(v4.request_path, "/hook/PreToolUse");

        let v6 = parse_http_target("http://[::1]:7421/prefix/", "Stop").unwrap();
        assert_eq!(v6.host, "::1");
        assert_eq!(v6.port, 7421);
        assert_eq!(v6.host_header, "[::1]:7421");
        assert_eq!(v6.request_path, "/prefix/hook/Stop");

        let default_port = parse_http_target("http://localhost", "SessionStart").unwrap();
        assert_eq!(default_port.host, "localhost");
        assert_eq!(default_port.port, 80);
        assert_eq!(default_port.host_header, "localhost");
        assert_eq!(default_port.request_path, "/hook/SessionStart");

        assert!(parse_http_target("https://127.0.0.1:7420", "PreToolUse").is_none());
        assert!(parse_http_target("http://127.0.0.1:0", "PreToolUse").is_none());
        assert!(parse_http_target("http://127.0.0.1:7420", "Bad\r\nHeader").is_none());
        assert!(parse_http_target("http://127.0.0.1:7420", "").is_none());
    }

    fn accept_with_timeout(
        listener: &TcpListener,
        timeout: Duration,
    ) -> std::io::Result<std::net::TcpStream> {
        listener.set_nonblocking(true)?;
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false)?;
                    return Ok(stream);
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "timed out waiting for client connection",
                        ));
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(err) => return Err(err),
            }
        }
    }

    fn spawn_single_response_server(
        raw_response: &'static str,
    ) -> (String, thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut stream = accept_with_timeout(&listener, Duration::from_secs(5))
                .expect("accept hook CLI client within 5s");
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut req_buf = Vec::new();
            let mut tmp = [0u8; 1024];
            loop {
                match stream.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => {
                        req_buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let headers = String::from_utf8_lossy(&req_buf[..pos]);
                            let content_len = headers
                                .lines()
                                .find_map(|line| {
                                    let (k, v) = line.split_once(':')?;
                                    if k.eq_ignore_ascii_case("content-length") {
                                        v.trim().parse::<usize>().ok()
                                    } else {
                                        None
                                    }
                                })
                                .unwrap_or(0);
                            if req_buf.len() >= pos + 4 + content_len {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = stream.write_all(raw_response.as_bytes());
            let _ = stream.flush();
            String::from_utf8_lossy(&req_buf).to_string()
        });
        (format!("http://127.0.0.1:{}", addr.port()), handle)
    }

    #[test]
    fn run_hook_cli_handles_200_ok_and_sends_expected_http_request() {
        let (url, handle) = spawn_single_response_server(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 20\r\nConnection: close\r\n\r\n{\"decision\":\"allow\"}",
        );

        let body = br#"{"conversationId":"c1"}"#;
        let out = run_hook_cli("PreToolUse", body, &url, Duration::from_secs(5));
        assert_eq!(out, r#"{"decision":"allow"}"#);

        let received = handle.join().unwrap();
        assert!(received.starts_with("POST /hook/PreToolUse HTTP/1.1\r\n"));
        assert!(received.contains("Content-Type: application/json\r\n"));
        assert!(received.ends_with(r#"{"conversationId":"c1"}"#));
    }

    #[test]
    fn run_hook_cli_connects_to_ipv4_listener_via_localhost_dual_stack() {
        let (v4_url, handle) = spawn_single_response_server(
            "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
        );
        let port = v4_url.rsplit(':').next().unwrap();
        let localhost_url = format!("http://localhost:{port}");

        let out = run_hook_cli("PostToolUse", b"{}", &localhost_url, Duration::from_secs(5));
        assert_eq!(out, r#"{"ok":true}"#);
        let received = handle.join().unwrap();
        assert!(received.starts_with("POST /hook/PostToolUse HTTP/1.1\r\n"));
    }

    #[test]
    fn run_hook_cli_decodes_chunked_response() {
        let chunked = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Transfer-Encoding: chunked\r\n",
            "Connection: close\r\n",
            "\r\n",
            "b\r\n",
            "{\"decision\"\r\n",
            "8\r\n",
            ":\"deny\"}\r\n",
            "0\r\n",
            "\r\n"
        );
        let (url, handle) = spawn_single_response_server(chunked);

        let out = run_hook_cli("PreToolUse", b"{}", &url, Duration::from_secs(5));
        assert_eq!(out, r#"{"decision":"deny"}"#);
        let _ = handle.join().unwrap();
    }

    #[test]
    fn run_hook_cli_returns_fallback_on_500_empty_body_and_connection_refused() {
        let (url_500, h1) = spawn_single_response_server(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nboom",
        );
        assert_eq!(
            run_hook_cli("PreToolUse", b"{}", &url_500, Duration::from_secs(5)),
            r#"{"decision":"ask"}"#
        );
        let _ = h1.join().unwrap();

        let (url_empty, h2) = spawn_single_response_server(
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n   ",
        );
        assert_eq!(
            run_hook_cli("Stop", b"{}", &url_empty, Duration::from_secs(5)),
            r#"{"decision":"allow"}"#
        );
        let _ = h2.join().unwrap();

        // Bind then drop an ephemeral listener to guarantee connection refused.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = listener.local_addr().unwrap().port();
        drop(listener);
        let closed_url = format!("http://127.0.0.1:{closed_port}");
        assert_eq!(
            run_hook_cli("PostToolUse", b"{}", &closed_url, Duration::from_secs(2)),
            "{}"
        );

        // Non-http scheme and unsafe event names fail cleanly to fallback.
        assert_eq!(
            run_hook_cli(
                "PreToolUse",
                b"{}",
                "https://127.0.0.1:7420",
                Duration::from_secs(2)
            ),
            r#"{"decision":"ask"}"#
        );
        assert_eq!(
            run_hook_cli(
                "PreToolUse\r\nX-Inject: 1",
                b"{}",
                &closed_url,
                Duration::from_secs(2)
            ),
            "{}"
        );
    }

    #[test]
    fn inspect_antigravity_hooks_reports_absent_other_key_default_custom_and_uninstalled() {
        let dir = TempDir::new("inspect-hooks");
        let hooks_path = dir.path().join("config").join("hooks.json");

        // Missing file -> not installed.
        let missing = inspect_antigravity_hooks(&hooks_path).unwrap();
        assert!(!missing.installed);
        assert_eq!(missing.configured_port, None);
        assert_eq!(missing.command_preview, None);
        assert_eq!(missing.hooks_path, hooks_path);

        // File with only another entry -> not installed.
        std::fs::create_dir_all(hooks_path.parent().unwrap()).unwrap();
        std::fs::write(&hooks_path, r#"{"agent-manager":{"enabled":true}}"#).unwrap();
        let other_only = inspect_antigravity_hooks(&hooks_path).unwrap();
        assert!(!other_only.installed);
        assert_eq!(other_only.configured_port, None);

        // Install default port (7420).
        let exe = Path::new("/Applications/Agent Desk.app/Contents/MacOS/agent-desk");
        install_antigravity_hooks(&hooks_path, exe, None).unwrap();
        let installed_default = inspect_antigravity_hooks(&hooks_path).unwrap();
        assert!(installed_default.installed);
        assert_eq!(installed_default.configured_port, Some(DEFAULT_HOOK_PORT));
        assert!(
            installed_default
                .command_preview
                .as_deref()
                .is_some_and(|cmd| cmd.contains("hook PreToolUse"))
        );

        // Update to custom port (8123).
        install_antigravity_hooks(&hooks_path, exe, Some(8123)).unwrap();
        let installed_custom = inspect_antigravity_hooks(&hooks_path).unwrap();
        assert!(installed_custom.installed);
        assert_eq!(installed_custom.configured_port, Some(8123));

        // Uninstall removes agent-desk while preserving agent-manager.
        assert!(uninstall_antigravity_hooks(&hooks_path).unwrap());
        let after_uninstall = inspect_antigravity_hooks(&hooks_path).unwrap();
        assert!(!after_uninstall.installed);
        assert_eq!(after_uninstall.configured_port, None);
        let raw = std::fs::read_to_string(&hooks_path).unwrap();
        assert!(raw.contains("agent-manager"));
    }
}
