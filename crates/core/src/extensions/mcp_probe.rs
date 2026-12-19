use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::extensions::models::{
    MCPServerRecord, MCPTestResult, MCPToolInfo, MCPTransport, now_epoch_ms,
};

pub const DEFAULT_MCP_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_MCP_PROBE_RESPONSE_BYTES: usize = 256 * 1024;
pub const MAX_MCP_PROBE_STDERR_BYTES: usize = 2048;
pub const MCP_PROBE_PROTOCOL_VERSION: &str = "2025-03-26";
pub const MCP_PROBE_CLIENT_NAME: &str = "agent-desk";
pub const MCP_PROBE_CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Outgoing HTTP request for Streamable HTTP MCP probing.
#[derive(Debug, Clone)]
pub struct McpHttpRequest {
    pub method: String,
    pub url: String,
    pub headers: HashMap<String, String>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
}

/// Incoming HTTP response returned by an [`McpHttpTransport`].
#[derive(Debug, Clone)]
pub struct McpHttpResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

/// Injectable HTTP transport so `agent-desk-core` never depends on `reqwest` or `tokio`.
pub trait McpHttpTransport: Send + Sync {
    fn send(&self, request: McpHttpRequest) -> Result<McpHttpResponse, String>;
}

/// Default fallback transport when no HTTP client is configured.
pub struct UnavailableMcpHttpTransport;

impl McpHttpTransport for UnavailableMcpHttpTransport {
    fn send(&self, _request: McpHttpRequest) -> Result<McpHttpResponse, String> {
        Err("HTTP transport is unavailable in this context".to_string())
    }
}

#[derive(Debug, Serialize)]
struct JsonRpcRequest<'a> {
    jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<i64>,
    method: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    params: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct JsonRpcError {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    message: String,
}

#[derive(Debug, Deserialize)]
struct JsonRpcResponse {
    #[serde(default)]
    jsonrpc: String,
    #[serde(default)]
    id: Option<Value>,
    #[serde(default)]
    method: String,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<JsonRpcError>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct McpInitializeResult {
    #[serde(default)]
    protocol_version: String,
    #[serde(default)]
    server_info: McpServerInfo,
}

#[derive(Debug, Deserialize, Default)]
struct McpServerInfo {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
}

/// Runs an on-demand MCP handshake (`initialize` -> `notifications/initialized` -> `tools/list`).
pub fn probe_mcp_server(
    srv: &MCPServerRecord,
    http: &dyn McpHttpTransport,
    timeout: Duration,
) -> MCPTestResult {
    let start = Instant::now();
    let effective_timeout = if timeout.is_zero() || timeout > DEFAULT_MCP_PROBE_TIMEOUT {
        DEFAULT_MCP_PROBE_TIMEOUT
    } else {
        timeout
    };
    let deadline = start + effective_timeout;

    let mut result = match srv.transport {
        MCPTransport::Stdio => probe_stdio(srv, deadline),
        MCPTransport::Http => probe_http(srv, http, deadline),
    };
    result.duration_ms = start.elapsed().as_millis() as i64;
    result.tested_at = now_epoch_ms();
    result
}

struct ChildProcessGuard(Option<Child>);

impl Drop for ChildProcessGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            #[cfg(unix)]
            {
                let pid = child.id() as libc::pid_t;
                if pid > 0 {
                    unsafe {
                        let _ = libc::killpg(pid, libc::SIGKILL);
                    }
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn probe_stdio(srv: &MCPServerRecord, deadline: Instant) -> MCPTestResult {
    if srv.command.trim().is_empty() {
        return MCPTestResult {
            ok: false,
            error: "stdio MCP server requires a command".to_string(),
            ..Default::default()
        };
    }

    let mut cmd = Command::new(srv.command.trim());
    cmd.args(&srv.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in &srv.env {
        cmd.env(k, v);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                let _ = libc::setpgid(0, 0);
                Ok(())
            });
        }
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(err) => {
            return MCPTestResult {
                ok: false,
                error: format!("failed to spawn MCP command: {err}"),
                ..Default::default()
            };
        }
    };

    let Some(mut stdin) = child.stdin.take() else {
        let _guard = ChildProcessGuard(Some(child));
        return MCPTestResult {
            ok: false,
            error: "failed to open MCP stdin".to_string(),
            ..Default::default()
        };
    };
    let Some(stdout) = child.stdout.take() else {
        let _guard = ChildProcessGuard(Some(child));
        return MCPTestResult {
            ok: false,
            error: "failed to open MCP stdout".to_string(),
            ..Default::default()
        };
    };
    let stderr_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    if let Some(mut stderr) = child.stderr.take() {
        let buf_clone = Arc::clone(&stderr_buf);
        thread::spawn(move || {
            let mut chunk = [0u8; 512];
            while let Ok(n) = stderr.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                if let Ok(mut guard) = buf_clone.lock() {
                    let remain = MAX_MCP_PROBE_STDERR_BYTES.saturating_sub(guard.len());
                    if remain == 0 {
                        break;
                    }
                    guard.extend_from_slice(&chunk[..n.min(remain)]);
                }
            }
        });
    }

    let _guard = ChildProcessGuard(Some(child));
    let (tx, rx) = mpsc::channel::<Result<JsonRpcResponse, String>>();
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut total_bytes = 0usize;
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(n) => {
                    total_bytes = total_bytes.saturating_add(n);
                    if total_bytes > MAX_MCP_PROBE_RESPONSE_BYTES {
                        let _ = tx.send(Err("MCP stdout exceeded 256 KiB limit".to_string()));
                        break;
                    }
                    let trimmed = line.trim();
                    if let Some(resp) = parse_valid_jsonrpc_response(trimmed.as_bytes())
                        && tx.send(Ok(resp)).is_err()
                    {
                        break;
                    }
                }
                Err(err) => {
                    let _ = tx.send(Err(format!("read MCP stdout: {err}")));
                    break;
                }
            }
        }
    });

    let get_stderr = || {
        stderr_buf
            .lock()
            .ok()
            .map(|b| String::from_utf8_lossy(&b).trim().to_string())
            .unwrap_or_default()
    };

    let init_req = init_request(1);
    if let Err(err) = write_stdio_jsonrpc(&mut stdin, &init_req) {
        return MCPTestResult {
            ok: false,
            error: format!("failed to send initialize: {err}"),
            stderr: get_stderr(),
            ..Default::default()
        };
    }

    let init_resp = match wait_for_response(&rx, 1, deadline) {
        Ok(r) => r,
        Err(err) => {
            return MCPTestResult {
                ok: false,
                error: err,
                stderr: get_stderr(),
                ..Default::default()
            };
        }
    };
    let init = match parse_initialize_response(&init_resp) {
        Ok(i) => i,
        Err(err) => {
            return MCPTestResult {
                ok: false,
                error: err,
                stderr: get_stderr(),
                ..Default::default()
            };
        }
    };

    let _ = write_stdio_jsonrpc(&mut stdin, &initialized_notification());
    let tools_req = tools_list_request(2);
    if let Err(err) = write_stdio_jsonrpc(&mut stdin, &tools_req) {
        return MCPTestResult {
            ok: false,
            protocol_version: init.protocol_version,
            server_name: init.server_info.name,
            server_version: init.server_info.version,
            error: format!("failed to send tools/list: {err}"),
            stderr: get_stderr(),
            ..Default::default()
        };
    }

    let tools_resp = match wait_for_response(&rx, 2, deadline) {
        Ok(r) => r,
        Err(err) => {
            return MCPTestResult {
                ok: false,
                protocol_version: init.protocol_version,
                server_name: init.server_info.name,
                server_version: init.server_info.version,
                error: err,
                stderr: get_stderr(),
                ..Default::default()
            };
        }
    };
    let tools = match parse_tools_list_response(&tools_resp) {
        Ok(t) => t,
        Err(err) => {
            return MCPTestResult {
                ok: false,
                protocol_version: init.protocol_version,
                server_name: init.server_info.name,
                server_version: init.server_info.version,
                error: err,
                stderr: get_stderr(),
                ..Default::default()
            };
        }
    };

    MCPTestResult {
        ok: true,
        protocol_version: init.protocol_version,
        server_name: init.server_info.name,
        server_version: init.server_info.version,
        tools,
        stderr: get_stderr(),
        ..Default::default()
    }
}

fn wait_for_response(
    rx: &mpsc::Receiver<Result<JsonRpcResponse, String>>,
    expected_id: i64,
    deadline: Instant,
) -> Result<JsonRpcResponse, String> {
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err("MCP probe timed out".to_string());
        }
        let remain = deadline.saturating_duration_since(now);
        match rx.recv_timeout(remain) {
            Ok(Ok(resp)) => {
                if resp.method.is_empty() && jsonrpc_id_matches(resp.id.as_ref(), expected_id) {
                    return Ok(resp);
                }
            }
            Ok(Err(err)) => return Err(err),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err("MCP probe timed out".to_string());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("MCP server closed stdout before responding".to_string());
            }
        }
    }
}

fn write_stdio_jsonrpc(stdin: &mut impl Write, req: &JsonRpcRequest<'_>) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(req).map_err(|err| err.to_string())?;
    bytes.push(b'\n');
    stdin.write_all(&bytes).map_err(|err| err.to_string())?;
    stdin.flush().map_err(|err| err.to_string())
}

fn probe_http(
    srv: &MCPServerRecord,
    http: &dyn McpHttpTransport,
    deadline: Instant,
) -> MCPTestResult {
    let url = srv.url.trim();
    match Url::parse(url) {
        Ok(u) if matches!(u.scheme(), "http" | "https") && u.host_str().is_some() => {}
        _ => {
            return MCPTestResult {
                ok: false,
                error: "HTTP MCP server requires a valid http:// or https:// URL".to_string(),
                ..Default::default()
            };
        }
    }

    let (init_resp, session_id) = match do_http_jsonrpc(
        http,
        url,
        &srv.headers,
        "",
        &init_request(1),
        Some(1),
        deadline,
    ) {
        Ok(v) => v,
        Err(err) => {
            return MCPTestResult {
                ok: false,
                error: err,
                ..Default::default()
            };
        }
    };
    let Some(init_rpc) = init_resp else {
        return MCPTestResult {
            ok: false,
            error: "empty initialize response from MCP server".to_string(),
            ..Default::default()
        };
    };
    let init = match parse_initialize_response(&init_rpc) {
        Ok(i) => i,
        Err(err) => {
            return MCPTestResult {
                ok: false,
                error: err,
                ..Default::default()
            };
        }
    };

    let _ = do_http_jsonrpc(
        http,
        url,
        &srv.headers,
        &session_id,
        &initialized_notification(),
        None,
        deadline,
    );

    let (tools_resp_opt, _) = match do_http_jsonrpc(
        http,
        url,
        &srv.headers,
        &session_id,
        &tools_list_request(2),
        Some(2),
        deadline,
    ) {
        Ok(v) => v,
        Err(err) => {
            return MCPTestResult {
                ok: false,
                protocol_version: init.protocol_version,
                server_name: init.server_info.name,
                server_version: init.server_info.version,
                error: err,
                ..Default::default()
            };
        }
    };
    let Some(tools_rpc) = tools_resp_opt else {
        return MCPTestResult {
            ok: false,
            protocol_version: init.protocol_version,
            server_name: init.server_info.name,
            server_version: init.server_info.version,
            error: "empty tools/list response from MCP server".to_string(),
            ..Default::default()
        };
    };
    let tools = match parse_tools_list_response(&tools_rpc) {
        Ok(t) => t,
        Err(err) => {
            return MCPTestResult {
                ok: false,
                protocol_version: init.protocol_version,
                server_name: init.server_info.name,
                server_version: init.server_info.version,
                error: err,
                ..Default::default()
            };
        }
    };

    MCPTestResult {
        ok: true,
        protocol_version: init.protocol_version,
        server_name: init.server_info.name,
        server_version: init.server_info.version,
        tools,
        ..Default::default()
    }
}

fn do_http_jsonrpc(
    http: &dyn McpHttpTransport,
    url: &str,
    custom_headers: &HashMap<String, String>,
    session_id: &str,
    payload: &JsonRpcRequest<'_>,
    expected_id: Option<i64>,
    deadline: Instant,
) -> Result<(Option<JsonRpcResponse>, String), String> {
    let now = Instant::now();
    if now >= deadline {
        return Err("MCP HTTP probe timed out".to_string());
    }
    let timeout = deadline.saturating_duration_since(now);
    let body = serde_json::to_vec(payload).map_err(|err| err.to_string())?;
    let mut headers = HashMap::new();
    for (k, v) in custom_headers {
        if !k.trim().is_empty() {
            headers.insert(k.trim().to_string(), v.clone());
        }
    }
    headers.insert("Content-Type".to_string(), "application/json".to_string());
    headers.insert(
        "Accept".to_string(),
        "application/json, text/event-stream".to_string(),
    );
    if !session_id.is_empty() {
        headers.insert("Mcp-Session-Id".to_string(), session_id.to_string());
    }

    let resp = http.send(McpHttpRequest {
        method: "POST".to_string(),
        url: url.to_string(),
        headers,
        body: Some(body),
        timeout,
    })?;

    let next_session = resp
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("mcp-session-id"))
        .map(|(_, v)| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| session_id.to_string());

    if resp.status >= 400 {
        let snippet = String::from_utf8_lossy(&resp.body);
        let msg = snippet.trim();
        return if msg.is_empty() {
            Err(format!("MCP HTTP endpoint returned status {}", resp.status))
        } else {
            let short: String = msg.chars().take(240).collect();
            Err(format!(
                "MCP HTTP endpoint returned status {}: {short}",
                resp.status
            ))
        };
    }

    if expected_id.is_none()
        || resp.status == 202
        || resp.body.iter().all(|b| b.is_ascii_whitespace())
    {
        return Ok((None, next_session));
    }
    if resp.body.len() > MAX_MCP_PROBE_RESPONSE_BYTES {
        return Err("MCP HTTP response exceeded 256 KiB limit".to_string());
    }

    let want_id = expected_id.unwrap_or(0);
    let content_type = resp
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.to_ascii_lowercase())
        .unwrap_or_default();

    let rpc = if content_type.contains("text/event-stream") {
        parse_sse_response(&resp.body, want_id)?
    } else {
        parse_valid_jsonrpc_response(&resp.body)
            .filter(|r| r.method.is_empty() && jsonrpc_id_matches(r.id.as_ref(), want_id))
            .ok_or_else(|| "invalid JSON-RPC response from MCP HTTP server".to_string())?
    };

    Ok((Some(rpc), next_session))
}

fn parse_sse_response(body: &[u8], expected_id: i64) -> Result<JsonRpcResponse, String> {
    let text = String::from_utf8_lossy(body);
    let mut data_lines: Vec<&str> = Vec::new();
    for line in text
        .replace("\r\n", "\n")
        .split('\n')
        .chain(std::iter::once(""))
    {
        if line.is_empty() {
            if !data_lines.is_empty() {
                let payload = data_lines.join("\n");
                data_lines.clear();
                if let Some(resp) = parse_valid_jsonrpc_response(payload.as_bytes())
                    && resp.method.is_empty()
                    && jsonrpc_id_matches(resp.id.as_ref(), expected_id)
                {
                    return Ok(resp);
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start());
        }
    }
    Err("SSE stream ended without matching JSON-RPC response".to_string())
}

fn init_request(id: i64) -> JsonRpcRequest<'static> {
    JsonRpcRequest {
        jsonrpc: "2.0",
        id: Some(id),
        method: "initialize",
        params: Some(json!({
            "protocolVersion": MCP_PROBE_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": MCP_PROBE_CLIENT_NAME,
                "version": MCP_PROBE_CLIENT_VERSION,
            }
        })),
    }
}

fn initialized_notification() -> JsonRpcRequest<'static> {
    JsonRpcRequest {
        jsonrpc: "2.0",
        id: None,
        method: "notifications/initialized",
        params: None,
    }
}

fn tools_list_request(id: i64) -> JsonRpcRequest<'static> {
    JsonRpcRequest {
        jsonrpc: "2.0",
        id: Some(id),
        method: "tools/list",
        params: None,
    }
}

fn parse_valid_jsonrpc_response(payload: &[u8]) -> Option<JsonRpcResponse> {
    let resp: JsonRpcResponse = serde_json::from_slice(payload).ok()?;
    if resp.jsonrpc != "2.0" {
        return None;
    }
    Some(resp)
}

fn jsonrpc_id_matches(id: Option<&Value>, expected: i64) -> bool {
    match id {
        Some(Value::Number(n)) => n.as_i64() == Some(expected),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok() == Some(expected),
        _ => false,
    }
}

fn parse_initialize_response(resp: &JsonRpcResponse) -> Result<McpInitializeResult, String> {
    if let Some(err) = &resp.error {
        return Err(format!("initialize failed ({}): {}", err.code, err.message));
    }
    let val = resp
        .result
        .clone()
        .unwrap_or(Value::Object(Default::default()));
    serde_json::from_value(val).map_err(|err| format!("invalid initialize result: {err}"))
}

fn parse_tools_list_response(resp: &JsonRpcResponse) -> Result<Vec<MCPToolInfo>, String> {
    if let Some(err) = &resp.error {
        return Err(format!("tools/list failed ({}): {}", err.code, err.message));
    }
    let Some(Value::Object(obj)) = &resp.result else {
        return Ok(Vec::new());
    };
    let Some(Value::Array(raw_tools)) = obj.get("tools") else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(raw_tools.len());
    for raw in raw_tools {
        let name = raw
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if name.is_empty() {
            continue;
        }
        let description = raw
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let (parameters, summary) = summarize_input_schema(raw.get("inputSchema"));
        out.push(MCPToolInfo {
            name,
            description,
            parameters,
            summary,
        });
    }
    Ok(out)
}

fn summarize_input_schema(schema: Option<&Value>) -> (Vec<String>, String) {
    let Some(Value::Object(obj)) = schema else {
        return (Vec::new(), String::new());
    };
    let Some(Value::Object(props)) = obj.get("properties") else {
        return (Vec::new(), String::new());
    };
    let mut required_set = std::collections::HashSet::new();
    if let Some(Value::Array(req_arr)) = obj.get("required") {
        for v in req_arr {
            if let Some(s) = v.as_str() {
                required_set.insert(s.to_string());
            }
        }
    }
    let mut required_keys: Vec<&String> =
        props.keys().filter(|k| required_set.contains(*k)).collect();
    required_keys.sort();
    let mut optional_keys: Vec<&String> = props
        .keys()
        .filter(|k| !required_set.contains(*k))
        .collect();
    optional_keys.sort();

    let mut params = Vec::with_capacity(props.len());
    let mut summary_parts = Vec::with_capacity(props.len());
    for k in required_keys.into_iter().chain(optional_keys) {
        params.push(k.clone());
        let ty = schema_type_label(&props[k]);
        let opt = if required_set.contains(k) { "" } else { "?" };
        summary_parts.push(if ty.is_empty() {
            format!("{k}{opt}")
        } else {
            format!("{k}{opt}: {ty}")
        });
    }
    (params, summary_parts.join(", "))
}

fn schema_type_label(prop: &Value) -> String {
    match prop.get("type") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>()
            .join("|"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct MockHttpTransport {
        seen: Mutex<Vec<McpHttpRequest>>,
        sse: bool,
        status: u16,
    }

    impl McpHttpTransport for MockHttpTransport {
        fn send(&self, request: McpHttpRequest) -> Result<McpHttpResponse, String> {
            let body_str =
                String::from_utf8_lossy(request.body.as_deref().unwrap_or(b"")).into_owned();
            self.seen.lock().unwrap().push(request);
            if self.status >= 400 {
                return Ok(McpHttpResponse {
                    status: self.status,
                    headers: HashMap::new(),
                    body: b"unauthorized".to_vec(),
                });
            }
            if body_str.contains("\"initialize\"") {
                let mut headers = HashMap::new();
                headers.insert("mcp-session-id".to_string(), "sess-42".to_string());
                let resp_json = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","serverInfo":{"name":"demo-http","version":"1.2.3"}}}"#;
                if self.sse {
                    headers.insert("content-type".to_string(), "text/event-stream".to_string());
                    return Ok(McpHttpResponse {
                        status: 200,
                        headers,
                        body: format!("event: message\ndata: {resp_json}\n\n").into_bytes(),
                    });
                }
                headers.insert("content-type".to_string(), "application/json".to_string());
                return Ok(McpHttpResponse {
                    status: 200,
                    headers,
                    body: resp_json.as_bytes().to_vec(),
                });
            }
            if body_str.contains("notifications/initialized") {
                return Ok(McpHttpResponse {
                    status: 202,
                    headers: HashMap::new(),
                    body: Vec::new(),
                });
            }
            let tools_json = r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"search","description":"Search docs","inputSchema":{"type":"object","required":["query"],"properties":{"query":{"type":"string"},"limit":{"type":"integer"}}}}]}}"#;
            let mut headers = HashMap::new();
            headers.insert("content-type".to_string(), "application/json".to_string());
            Ok(McpHttpResponse {
                status: 200,
                headers,
                body: tools_json.as_bytes().to_vec(),
            })
        }
    }

    #[test]
    fn http_probe_supports_sse_and_propagates_session_id() {
        let mock = MockHttpTransport {
            seen: Mutex::new(Vec::new()),
            sse: true,
            status: 200,
        };
        let srv = MCPServerRecord {
            name: "demo".to_string(),
            transport: MCPTransport::Http,
            url: "https://example.com/mcp".to_string(),
            headers: HashMap::from([("Authorization".to_string(), "Bearer tok".to_string())]),
            ..Default::default()
        };
        let res = probe_mcp_server(&srv, &mock, Duration::from_secs(5));
        assert!(res.ok, "unexpected error: {}", res.error);
        assert_eq!(res.server_name, "demo-http");
        assert_eq!(res.tools.len(), 1);
        assert_eq!(res.tools[0].summary, "query: string, limit?: integer");
        let seen = mock.seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert_eq!(
            seen[2].headers.get("Mcp-Session-Id").map(|s| s.as_str()),
            Some("sess-42")
        );
    }

    #[test]
    fn http_probe_reports_http_errors() {
        let mock = MockHttpTransport {
            seen: Mutex::new(Vec::new()),
            sse: false,
            status: 401,
        };
        let srv = MCPServerRecord {
            name: "demo".to_string(),
            transport: MCPTransport::Http,
            url: "https://example.com/mcp".to_string(),
            ..Default::default()
        };
        let res = probe_mcp_server(&srv, &mock, Duration::from_secs(5));
        assert!(!res.ok);
        assert!(res.error.contains("401"));
    }

    #[cfg(unix)]
    #[test]
    fn stdio_probe_handles_noise_lines_and_times_out_cleanly() {
        let script = r#"echo "startup noise"
read line1
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","serverInfo":{"name":"sh-mcp","version":"0.1"}}}'
read line2
read line3
echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"ping","description":"Ping"}]}}'
"#;
        let srv = MCPServerRecord {
            name: "sh".to_string(),
            transport: MCPTransport::Stdio,
            command: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), script.to_string()],
            ..Default::default()
        };
        let res = probe_mcp_server(&srv, &UnavailableMcpHttpTransport, Duration::from_secs(5));
        assert!(res.ok, "unexpected error: {}", res.error);
        assert_eq!(res.server_name, "sh-mcp");
        assert_eq!(res.tools.len(), 1);
        assert_eq!(res.tools[0].name, "ping");

        // Timeout test proving hung subprocess terminates promptly.
        let hang = MCPServerRecord {
            name: "hang".to_string(),
            transport: MCPTransport::Stdio,
            command: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), "sleep 30".to_string()],
            ..Default::default()
        };
        let t0 = Instant::now();
        let hang_res = probe_mcp_server(
            &hang,
            &UnavailableMcpHttpTransport,
            Duration::from_millis(250),
        );
        assert!(!hang_res.ok);
        assert!(hang_res.error.contains("timed out"));
        assert!(t0.elapsed() < Duration::from_secs(3));
    }
}
