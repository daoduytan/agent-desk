use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use agent_desk_core::AppInfo;
use agent_desk_core::acp::{
    AcpConfig, AcpStarter, AcpTransport, AgentRuntime, PendingPermissionInfo, build_acp_prompt_text,
};
use agent_desk_core::attachments::{
    AttachmentStatus, EMPTY_ATTACHMENT_PROMPT_FALLBACK, ResolvedPromptAttachment,
    get_attachment_record, save_uploaded_attachment,
};
use agent_desk_core::auto_approve::{AutoApproveConfig, AutoApproveManager};
use agent_desk_core::branch::{build_branch_handoff_prompt, filter_messages_up_to_step};
use agent_desk_core::codex::CodexConfig;
use agent_desk_core::keepawake::{KeepAwakeManager, SleepInhibitor};
use agent_desk_core::models::{AgentType, ChatMessage, CoreError, PromptAttachment};
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_core::workspace::WorkspacePaths;
use agent_desk_server::live::{ServerLiveState, WsServerMessage};
use agent_desk_server::push::{PUSH_RECORD_SIZE, PUSH_SUB_BUCKET};
use agent_desk_server::{
    AppServerState, HookBridge, ServerConfig, ServerRuntimeStatus, ServerUiEvent, build_router,
    start_embedded_server, start_embedded_server_on_ephemeral_port,
};
use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use p256::elliptic_curve::sec1::ToEncodedPoint as _;
use rand::RngCore as _;
use rand::rngs::OsRng;
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, watch};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-server-test-{}-{}-{}",
            std::process::id(),
            seq,
            label
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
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

struct PipeWriter {
    tx: mpsc::Sender<Vec<u8>>,
}

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.tx
            .send(buf.to_vec())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pipe closed"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct PipeReader {
    rx: mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

impl PipeReader {
    fn new(rx: mpsc::Receiver<Vec<u8>>) -> Self {
        Self {
            rx,
            buf: Vec::new(),
            pos: 0,
        }
    }
}

impl Read for PipeReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.pos < self.buf.len() {
            let n = (self.buf.len() - self.pos).min(out.len());
            out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
            self.pos += n;
            return Ok(n);
        }
        match self.rx.recv() {
            Ok(chunk) => {
                self.buf = chunk;
                self.pos = 0;
                self.read(out)
            }
            Err(_) => Ok(0),
        }
    }
}

struct FakeAcpStarter {
    session_id: String,
    reply_text: String,
}

impl FakeAcpStarter {
    fn new(session_id: &str, reply_text: &str) -> Self {
        Self {
            session_id: session_id.to_string(),
            reply_text: reply_text.to_string(),
        }
    }
}

impl AcpStarter for FakeAcpStarter {
    fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
        let session_id = self.session_id.clone();
        let reply_text = self.reply_text.clone();
        let out_tx_shutdown = out_tx.clone();
        let shutdown_guard: Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>> =
            Arc::new(Mutex::new(Some(out_tx_shutdown)));
        let shutdown_guard_for_cb = Arc::clone(&shutdown_guard);

        std::thread::spawn(move || {
            let mut reader = BufReader::new(PipeReader::new(in_rx));
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let id = msg.get("id").cloned();

                match method {
                    "initialize" => {
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "protocolVersion": 1 }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    "session/new" => {
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "sessionId": session_id,
                                    "models": {
                                        "availableModels": [
                                            { "modelId": "claude-sonnet", "name": "Claude Sonnet" }
                                        ],
                                        "currentModelId": "claude-sonnet"
                                    }
                                }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    "session/prompt" => {
                        let sid = msg
                            .pointer("/params/sessionId")
                            .and_then(Value::as_str)
                            .unwrap_or(&session_id);
                        let notif = json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": sid,
                                "update": {
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": reply_text }
                                }
                            }
                        });
                        let _ = out_tx.send(format!("{notif}\n").into_bytes());
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "end_turn" }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    _ => {
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {}
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                }
            }
            if let Ok(mut guard) = shutdown_guard.lock() {
                guard.take();
            }
        });

        Ok(AcpTransport {
            stdin: Box::new(PipeWriter { tx: in_tx }),
            stdout: Box::new(PipeReader::new(out_rx)),
            stderr: Some(Box::new(Cursor::new(Vec::<u8>::new()))),
            pid: None,
            shutdown: Box::new(move || {
                if let Ok(mut guard) = shutdown_guard_for_cb.lock() {
                    guard.take();
                }
            }),
        })
    }
}

struct FakeCodexStarter {
    thread_id: String,
    reply_text: String,
    methods: Arc<Mutex<Vec<String>>>,
}

impl FakeCodexStarter {
    fn new(thread_id: &str, reply_text: &str) -> Self {
        Self {
            thread_id: thread_id.to_string(),
            reply_text: reply_text.to_string(),
            methods: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn methods(&self) -> Vec<String> {
        self.methods
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

impl AcpStarter for FakeCodexStarter {
    fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
        let (client_in, server_in) = UnixStream::pair()
            .map_err(|err| CoreError::Acp(format!("fake codex stdin pair: {err}")))?;
        let (server_out, client_out) = UnixStream::pair()
            .map_err(|err| CoreError::Acp(format!("fake codex stdout pair: {err}")))?;
        let in_shutdown = client_in
            .try_clone()
            .map_err(|err| CoreError::Acp(format!("fake codex stdin clone: {err}")))?;
        let out_shutdown = client_out
            .try_clone()
            .map_err(|err| CoreError::Acp(format!("fake codex stdout clone: {err}")))?;
        let thread_id = self.thread_id.clone();
        let reply_text = self.reply_text.clone();
        let methods = Arc::clone(&self.methods);

        std::thread::spawn(move || {
            let mut reader = BufReader::new(server_in);
            let mut writer = server_out;
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let id = msg.get("id").cloned();
                if !method.is_empty() {
                    methods
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(method.to_string());
                }
                let mut send = |value: Value| {
                    let _ = writer.write_all(format!("{value}\n").as_bytes());
                    let _ = writer.flush();
                };
                match method {
                    "initialize" => {
                        if let Some(id) = id {
                            send(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "userAgent": "fake/1" }
                            }));
                        }
                    }
                    "thread/start" | "thread/resume" => {
                        if let Some(id) = id {
                            send(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "thread": { "id": thread_id } }
                            }));
                        }
                    }
                    "turn/start" => {
                        if let Some(id) = id {
                            send(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "turn": { "id": "turn-1" } }
                            }));
                        }
                        send(json!({
                            "jsonrpc": "2.0",
                            "method": "item/agentMessage/delta",
                            "params": { "threadId": thread_id, "delta": reply_text }
                        }));
                        send(json!({
                            "jsonrpc": "2.0",
                            "method": "turn/completed",
                            "params": {
                                "threadId": thread_id,
                                "turn": { "id": "turn-1", "status": "completed" }
                            }
                        }));
                    }
                    _ => {
                        if let Some(id) = id {
                            send(json!({ "jsonrpc": "2.0", "id": id, "result": {} }));
                        }
                    }
                }
            }
        });

        Ok(AcpTransport {
            stdin: Box::new(client_in),
            stdout: Box::new(client_out),
            stderr: None,
            pid: None,
            shutdown: Box::new(move || {
                let _ = in_shutdown.shutdown(Shutdown::Both);
                let _ = out_shutdown.shutdown(Shutdown::Both);
            }),
        })
    }
}

fn make_fake_acp(session_id: &str, reply_text: &str) -> Arc<AgentRuntime> {
    let cfg = AcpConfig {
        home_dir: None,
        binary_path: Some(PathBuf::from("fake-agy")),
        app_data_dir: "antigravity".to_string(),
        disable_sandbox: true,
        agent_type: AgentType::Antigravity,
        starter: Arc::new(FakeAcpStarter::new(session_id, reply_text)),
    };
    let (mgr, _rx) = AgentRuntime::new(cfg);
    Arc::new(mgr)
}

struct FakeSleepInhibitor {
    held: AtomicBool,
    acquire_calls: AtomicUsize,
    release_calls: AtomicUsize,
}

impl FakeSleepInhibitor {
    fn new() -> Self {
        Self {
            held: AtomicBool::new(false),
            acquire_calls: AtomicUsize::new(0),
            release_calls: AtomicUsize::new(0),
        }
    }

    fn is_held(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }

    fn acquire_count(&self) -> usize {
        self.acquire_calls.load(Ordering::SeqCst)
    }

    fn release_count(&self) -> usize {
        self.release_calls.load(Ordering::SeqCst)
    }
}

impl SleepInhibitor for FakeSleepInhibitor {
    fn is_supported(&self) -> bool {
        true
    }

    fn acquire(&self) -> Result<(), String> {
        self.acquire_calls.fetch_add(1, Ordering::SeqCst);
        self.held.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn release(&self) -> Result<(), String> {
        self.release_calls.fetch_add(1, Ordering::SeqCst);
        self.held.store(false, Ordering::SeqCst);
        Ok(())
    }
}

fn make_default_auto_approve() -> Arc<AutoApproveManager> {
    Arc::new(AutoApproveManager::new(AutoApproveConfig::default()))
}

fn make_fake_keep_awake() -> (Arc<KeepAwakeManager>, Arc<FakeSleepInhibitor>) {
    let inhibitor = Arc::new(FakeSleepInhibitor::new());
    let mgr = Arc::new(KeepAwakeManager::with_inhibitor(inhibitor.clone()));
    (mgr, inhibitor)
}

#[derive(Debug)]
struct HttpResponse {
    status: u16,
    headers: HashMap<String, Vec<String>>,
    body: String,
    body_bytes: Vec<u8>,
}

impl HttpResponse {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|e| panic!("invalid JSON body ({e}): {:?}", self.body))
    }

    fn header_values(&self, name: &str) -> Vec<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(|vals| vals.iter().map(String::as_str).collect())
            .unwrap_or_default()
    }
}

async fn send_http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> HttpResponse {
    send_http_bytes(addr, method, path, headers, body.map(str::as_bytes)).await
}

async fn send_http_bytes(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(payload) = body {
        req.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    req.push_str("\r\n");
    // Best-effort write: the server may reject an oversized body early and
    // close the connection while we are still flushing request bytes.
    let _ = stream.write_all(req.as_bytes()).await;
    if let Some(payload) = body {
        let _ = stream.write_all(payload).await;
    }
    let _ = stream.flush().await;

    // Read until EOF; tolerate ConnectionReset which can arrive after the
    // server already sent its response (e.g. early 413 on oversized bodies).
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    let split_idx = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP response should contain header separator");
    let head = String::from_utf8_lossy(&raw[..split_idx]);
    let body_bytes = &raw[split_idx + 4..];

    let mut lines = head.lines();
    let status_line = lines.next().expect("status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric status");

    let mut parsed_headers: HashMap<String, Vec<String>> = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            parsed_headers
                .entry(k.trim().to_ascii_lowercase())
                .or_default()
                .push(v.trim().to_string());
        }
    }

    let is_chunked = parsed_headers.get("transfer-encoding").is_some_and(|vals| {
        vals.iter()
            .any(|v| v.to_ascii_lowercase().contains("chunked"))
    });
    let decoded_bytes = if is_chunked {
        decode_chunked_bytes(body_bytes)
    } else {
        body_bytes.to_vec()
    };
    let decoded_body = String::from_utf8_lossy(&decoded_bytes).into_owned();

    HttpResponse {
        status,
        headers: parsed_headers,
        body: decoded_body,
        body_bytes: decoded_bytes,
    }
}

fn decode_chunked_bytes(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        let size_str = String::from_utf8_lossy(&data[..pos]);
        let size_hex = size_str.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        data = &data[pos + 2..];
        if chunk_len == 0 {
            break;
        }
        let take = chunk_len.min(data.len());
        out.extend_from_slice(&data[..take]);
        data = &data[take..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    out
}

/// Minimal RFC 6455 client-side text frame reader over an upgraded TcpStream.
struct RawWsClient {
    stream: TcpStream,
    buf: Vec<u8>,
}

impl RawWsClient {
    async fn connect(addr: SocketAddr, path: &str) -> Result<Self, u16> {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();

        let mut buf = Vec::new();
        let mut tmp = [0u8; 1024];
        let split_idx = loop {
            let n = stream.read(&mut tmp).await.unwrap();
            assert!(n > 0, "unexpected EOF during websocket handshake");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos;
            }
        };
        let head = String::from_utf8_lossy(&buf[..split_idx]);
        let status: u16 = head
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let remaining = buf[split_idx + 4..].to_vec();
        if status != 101 {
            return Err(status);
        }
        Ok(Self {
            stream,
            buf: remaining,
        })
    }

    async fn read_exact_buffered(&mut self, len: usize) -> Vec<u8> {
        let mut tmp = [0u8; 1024];
        while self.buf.len() < len {
            let n = self.stream.read(&mut tmp).await.unwrap();
            assert!(n > 0, "unexpected EOF reading websocket frame");
            self.buf.extend_from_slice(&tmp[..n]);
        }
        let rest = self.buf.split_off(len);
        std::mem::replace(&mut self.buf, rest)
    }

    async fn read_text_frame(&mut self) -> String {
        loop {
            let header = self.read_exact_buffered(2).await;
            let opcode = header[0] & 0x0f;
            let masked = (header[1] & 0x80) != 0;
            let len_byte = header[1] & 0x7f;
            let payload_len = match len_byte {
                0..=125 => usize::from(len_byte),
                126 => {
                    let ext = self.read_exact_buffered(2).await;
                    usize::from(u16::from_be_bytes([ext[0], ext[1]]))
                }
                127 => {
                    let ext = self.read_exact_buffered(8).await;
                    usize::try_from(u64::from_be_bytes([
                        ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
                    ]))
                    .unwrap()
                }
                _ => unreachable!(),
            };
            let mask = if masked {
                Some(self.read_exact_buffered(4).await)
            } else {
                None
            };
            let mut payload = self.read_exact_buffered(payload_len).await;
            if let Some(m) = mask {
                for (idx, byte) in payload.iter_mut().enumerate() {
                    *byte ^= m[idx % 4];
                }
            }
            if opcode == 0x1 {
                return String::from_utf8(payload).unwrap();
            }
        }
    }
}

fn run_git(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .expect("git command should run");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn health_is_public_and_protected_routes_enforce_pin_bearer_query_and_cookie() {
    let temp = TempDir::new("auth");
    let paths = WorkspacePaths::from_home(temp.path());
    let acp = make_fake_acp("s-auth", "hi");
    let token = "pin+1234=ok";
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some(token.to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let (keep_awake, _) = make_fake_keep_awake();
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        None,
        make_default_auto_approve(),
    )
    .expect("server should start on ephemeral port");
    let addr = handle.local_addr();
    assert!(matches!(
        handle.status(),
        ServerRuntimeStatus::Running {
            auth_enabled: true,
            ..
        }
    ));

    // Public root page serves embedded Mobile PWA index.html
    let root = send_http(addr, "GET", "/", &[], None).await;
    assert_eq!(root.status, 200);
    assert!(
        root.header_values("content-type")
            .iter()
            .any(|v| v.starts_with("text/html"))
    );
    assert_eq!(root.header_values("cache-control"), vec!["no-cache"]);
    assert!(root.body.contains(r#"<div id="root">"#));

    // Public health endpoint
    let health = send_http(addr, "GET", "/api/health", &[], None).await;
    assert_eq!(health.status, 200);
    let health_json = health.json();
    assert_eq!(health_json["ok"], true);
    assert_eq!(health_json["authRequired"], true);
    assert_eq!(health_json["app"]["name"], "Agent Desk");

    // Protected route without auth -> 401
    let unauth = send_http(addr, "GET", "/api/state", &[], None).await;
    assert_eq!(unauth.status, 401);
    assert_eq!(unauth.json()["error"], "unauthorized");

    // WebSocket without auth -> 401 before upgrade
    let ws_unauth = RawWsClient::connect(addr, "/ws").await;
    assert_eq!(ws_unauth.err(), Some(401));

    // POST /api/auth/verify with wrong token -> 401
    let bad_verify = send_http(
        addr,
        "POST",
        "/api/auth/verify",
        &[("Content-Type", "application/json")],
        Some(r#"{"token":"wrong-pin"}"#),
    )
    .await;
    assert_eq!(bad_verify.status, 401);

    // POST /api/auth/verify with right token -> 200 + Set-Cookie
    let ok_verify = send_http(
        addr,
        "POST",
        "/api/auth/verify",
        &[("Content-Type", "application/json")],
        Some(&json!({ "token": token }).to_string()),
    )
    .await;
    assert_eq!(ok_verify.status, 200);
    assert_eq!(ok_verify.json()["ok"], true);
    let set_cookies = ok_verify.header_values("set-cookie");
    assert_eq!(set_cookies.len(), 1);
    assert!(set_cookies[0].contains("agent_desk_token=pin+1234=ok"));
    assert!(set_cookies[0].contains("HttpOnly"));
    assert!(set_cookies[0].contains("SameSite=Lax"));

    // Cookie auth works
    let cookie_pair = set_cookies[0].split(';').next().unwrap();
    let by_cookie = send_http(addr, "GET", "/api/state", &[("Cookie", cookie_pair)], None).await;
    assert_eq!(by_cookie.status, 200, "body: {}", by_cookie.body);

    // Bearer auth works
    let bearer_val = format!("Bearer {token}");
    let by_bearer = send_http(
        addr,
        "GET",
        "/api/state",
        &[("Authorization", &bearer_val)],
        None,
    )
    .await;
    assert_eq!(by_bearer.status, 200);

    // Percent-encoded query `?token=` auth works (`+` encoded as `%2B`, `=` as `%3D`)
    let by_query = send_http(addr, "GET", "/api/state?token=pin%2B1234%3Dok", &[], None).await;
    assert_eq!(by_query.status, 200);

    // Public POST /api/auth/logout clears the auth cookie with Max-Age=0
    let logout = send_http(addr, "POST", "/api/auth/logout", &[], None).await;
    assert_eq!(logout.status, 200);
    assert_eq!(logout.json()["ok"], true);
    let clear_cookies = logout.header_values("set-cookie");
    assert_eq!(clear_cookies.len(), 1);
    assert!(clear_cookies[0].starts_with("agent_desk_token=;"));
    assert!(clear_cookies[0].contains("HttpOnly"));
    assert!(clear_cookies[0].contains("SameSite=Lax"));
    assert!(clear_cookies[0].contains("Path=/"));
    assert!(clear_cookies[0].contains("Max-Age=0"));

    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn state_messages_skills_and_diff_endpoints_serve_temp_workspace_and_reject_traversal() {
    let temp = TempDir::new("workspace-api");
    let home_dir = temp.path().join("home");
    let allowed_root = temp.path().join("allowed");
    let outside_dir = temp.path().join("outside");
    let repo_dir = allowed_root.join("demo-repo");
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    // Initialize temp git repo with a committed file and a working-tree modification.
    run_git(&repo_dir, &["init"]);
    run_git(&repo_dir, &["config", "user.email", "test@example.com"]);
    run_git(&repo_dir, &["config", "user.name", "Test User"]);
    std::fs::write(repo_dir.join("README.md"), "line 1\nline 2\n").unwrap();
    run_git(&repo_dir, &["add", "README.md"]);
    run_git(&repo_dir, &["commit", "-m", "initial"]);
    std::fs::write(
        repo_dir.join("README.md"),
        "line 1\nline 2 updated\nline 3\n",
    )
    .unwrap();

    // Create a workspace SKILL.md
    let skill_dir = repo_dir.join(".agents").join("skills").join("demo-skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: demo-skill\ndescription: Demo workspace skill\n---\n# Body\n",
    )
    .unwrap();

    // Pre-create Antigravity transcript for `sess-demo-1` with 4 messages for pagination tests.
    let paths = WorkspacePaths::from_home(&home_dir);
    let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
    hub_store
        .set_kv(
            "project",
            "p-demo",
            &json!({
                "id": "p-demo",
                "name": "demo-repo",
                "path": repo_dir.display().to_string(),
                "nodeId": "local",
                "source": "local"
            })
            .to_string(),
        )
        .unwrap();
    let tx_dir = paths
        .antigravity_brain_dir
        .join("sess-demo-1")
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&tx_dir).unwrap();
    std::fs::write(
        tx_dir.join("transcript.jsonl"),
        concat!(
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>msg 1</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","content":"reply 2"}"#,
            "\n",
            r#"{"step_index":3,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>msg 3</USER_REQUEST>"}"#,
            "\n",
            r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","content":"reply 4"}"#,
            "\n",
        ),
    )
    .unwrap();

    let acp = make_fake_acp("sess-demo-1", "Done inspecting");
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: None,
        allowed_roots: Some(vec![allowed_root.clone()]),
        home_dir: Some(home_dir),
        ..Default::default()
    };

    let (keep_awake, _) = make_fake_keep_awake();
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        None,
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();

    // Invalid POST /api/sessions payloads -> 400
    let bad_ws = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[("Content-Type", "application/json")],
        Some(
            &json!({ "workspacePath": outside_dir.to_string_lossy(), "prompt": "hi" }).to_string(),
        ),
    )
    .await;
    assert_eq!(bad_ws.status, 400);

    let missing_ws = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[("Content-Type", "application/json")],
        Some(r#"{"workspacePath":"/nonexistent/path/for/agent-desk","prompt":"hi"}"#),
    )
    .await;
    assert_eq!(missing_ws.status, 400);

    let empty_prompt = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[("Content-Type", "application/json")],
        Some(&json!({ "workspacePath": repo_dir.to_string_lossy(), "prompt": "   " }).to_string()),
    )
    .await;
    assert_eq!(empty_prompt.status, 400);

    // Valid POST /api/sessions -> 202 Accepted
    let created = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[("Content-Type", "application/json")],
        Some(
            &json!({
                "workspacePath": repo_dir.to_string_lossy(),
                "prompt": "Inspect repository"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(created.status, 202);
    assert_eq!(created.json()["accepted"], true);

    // Poll GET /api/state until synthetic session `sess-demo-1` appears and finishes its turn.
    let deadline = Instant::now() + Duration::from_secs(3);
    let state_json = loop {
        let resp = send_http(addr, "GET", "/api/state", &[], None).await;
        assert_eq!(resp.status, 200, "body: {}", resp.body);
        let body = resp.json();
        let found = body["sessions"].as_array().is_some_and(|arr| {
            arr.iter()
                .any(|s| s["id"] == "sess-demo-1" && s["status"] == "idle")
        });
        if found {
            break body;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for sess-demo-1 in /api/state: {body}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(state_json["app"]["name"], "Agent Desk");
    assert_eq!(state_json["defaultModelId"], "claude-sonnet");

    // GET /api/skills?workspacePath=<repo_dir> returns demo-skill
    let encoded_repo = repo_dir.to_string_lossy().replace(' ', "%20");
    let skills_resp = send_http(
        addr,
        "GET",
        &format!("/api/skills?workspacePath={encoded_repo}"),
        &[],
        None,
    )
    .await;
    assert_eq!(skills_resp.status, 200);
    let skills_arr = skills_resp.json()["skills"].as_array().unwrap().clone();
    assert!(
        skills_arr.iter().any(|s| s["name"] == "demo-skill"),
        "expected demo-skill in {skills_arr:?}"
    );

    // GET /api/skills without workspacePath must NOT leak project-only skills
    let global_skills_resp = send_http(addr, "GET", "/api/skills", &[], None).await;
    assert_eq!(global_skills_resp.status, 200);
    let global_skills_arr = global_skills_resp.json()["skills"]
        .as_array()
        .unwrap()
        .clone();
    assert!(
        !global_skills_arr.iter().any(|s| s["name"] == "demo-skill"),
        "project-only demo-skill leaked into global /api/skills response: {global_skills_arr:?}"
    );

    // GET /api/skills with outside workspacePath violates allowed_roots -> 400
    let bad_skills = send_http(
        addr,
        "GET",
        &format!(
            "/api/skills?workspacePath={}",
            outside_dir.to_string_lossy()
        ),
        &[],
        None,
    )
    .await;
    assert_eq!(bad_skills.status, 400);

    // GET /api/sessions/{id}/messages with tail pagination
    let page1 = send_http(
        addr,
        "GET",
        "/api/sessions/sess-demo-1/messages?limit=2",
        &[],
        None,
    )
    .await;
    assert_eq!(page1.status, 200);
    let page1_json = page1.json();
    assert_eq!(page1_json["hasMore"], true);
    assert_eq!(page1_json["nextBeforeStep"], 3);
    assert_eq!(page1_json["messages"].as_array().unwrap().len(), 2);
    assert_eq!(page1_json["messages"][0]["stepIndex"], 3);
    assert_eq!(page1_json["messages"][1]["stepIndex"], 4);

    let page2 = send_http(
        addr,
        "GET",
        "/api/sessions/sess-demo-1/messages?limit=2&beforeStep=3",
        &[],
        None,
    )
    .await;
    assert_eq!(page2.status, 200);
    let page2_json = page2.json();
    assert_eq!(page2_json["hasMore"], false);
    assert_eq!(page2_json["nextBeforeStep"], 1);
    assert_eq!(page2_json["messages"][0]["stepIndex"], 1);
    assert_eq!(page2_json["messages"][1]["stepIndex"], 2);

    // Empty page when beforeStep is older than all messages -> nextBeforeStep is null
    let empty_page = send_http(
        addr,
        "GET",
        "/api/sessions/sess-demo-1/messages?limit=2&beforeStep=1",
        &[],
        None,
    )
    .await;
    assert_eq!(empty_page.status, 200);
    let empty_page_json = empty_page.json();
    assert_eq!(empty_page_json["messages"].as_array().unwrap().len(), 0);
    assert_eq!(empty_page_json["hasMore"], false);
    assert!(empty_page_json["nextBeforeStep"].is_null());

    // Non-integer query param -> 400
    let bad_limit = send_http(
        addr,
        "GET",
        "/api/sessions/sess-demo-1/messages?limit=notanint",
        &[],
        None,
    )
    .await;
    assert_eq!(bad_limit.status, 400);

    // GET /api/sessions/{id}/diff
    let diff_resp = send_http(addr, "GET", "/api/sessions/sess-demo-1/diff", &[], None).await;
    assert_eq!(diff_resp.status, 200);
    let diff_json = diff_resp.json();
    assert_eq!(diff_json["isGitRepo"], true);
    assert!(
        diff_json["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["path"] == "README.md")
    );

    // GET /api/sessions/{id}/diff/file?path=README.md
    let file_diff = send_http(
        addr,
        "GET",
        "/api/sessions/sess-demo-1/diff/file?path=README.md",
        &[],
        None,
    )
    .await;
    assert_eq!(file_diff.status, 200);
    let file_diff_json = file_diff.json();
    assert_eq!(file_diff_json["path"], "README.md");
    assert!(file_diff_json["additions"].as_u64().unwrap() >= 2);
    assert!(!file_diff_json["hunks"].as_array().unwrap().is_empty());

    // Traversal rejected with 400
    let traversal = send_http(
        addr,
        "GET",
        "/api/sessions/sess-demo-1/diff/file?path=../secret",
        &[],
        None,
    )
    .await;
    assert_eq!(traversal.status, 400);

    // Missing file in diff -> 404
    let missing_file = send_http(
        addr,
        "GET",
        "/api/sessions/sess-demo-1/diff/file?path=no-such-file.txt",
        &[],
        None,
    )
    .await;
    assert_eq!(missing_file.status, 404);

    // Missing session -> 404
    let missing_sess_diff =
        send_http(addr, "GET", "/api/sessions/does-not-exist/diff", &[], None).await;
    assert_eq!(missing_sess_diff.status, 404);

    let missing_sess_prompt = send_http(
        addr,
        "POST",
        "/api/sessions/does-not-exist/prompt",
        &[("Content-Type", "application/json")],
        Some(r#"{"prompt":"hello"}"#),
    )
    .await;
    assert_eq!(missing_sess_prompt.status, 404);

    // Valid follow-up prompt via /prompt and alias /messages -> 202 Accepted
    let prompt_resp = send_http(
        addr,
        "POST",
        "/api/sessions/sess-demo-1/prompt",
        &[("Content-Type", "application/json")],
        Some(r#"{"prompt":"Follow-up via prompt"}"#),
    )
    .await;
    assert_eq!(prompt_resp.status, 202);
    assert_eq!(prompt_resp.json()["accepted"], true);

    // Wait for turn to finish before testing the /messages alias
    let alias_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let state_resp = send_http(addr, "GET", "/api/state", &[], None).await;
        let idle = state_resp.json()["sessions"].as_array().is_some_and(|arr| {
            arr.iter()
                .any(|s| s["id"] == "sess-demo-1" && s["status"] == "idle")
        });
        if idle {
            break;
        }
        assert!(
            Instant::now() < alias_deadline,
            "timed out waiting for idle"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let alias_resp = send_http(
        addr,
        "POST",
        "/api/sessions/sess-demo-1/messages",
        &[("Content-Type", "application/json")],
        Some(r#"{"prompt":"Follow-up via messages alias"}"#),
    )
    .await;
    assert_eq!(alias_resp.status, 202);
    assert_eq!(alias_resp.json()["accepted"], true);

    // Stop session -> 200
    let stop_resp = send_http(addr, "POST", "/api/sessions/sess-demo-1/stop", &[], None).await;
    assert_eq!(stop_resp.status, 200);
    assert_eq!(stop_resp.json()["ok"], true);

    // Decide missing permission -> 404
    let missing_perm = send_http(
        addr,
        "POST",
        "/api/permissions/missing-perm/decide",
        &[("Content-Type", "application/json")],
        Some(r#"{"allow":true}"#),
    )
    .await;
    assert_eq!(missing_perm.status, 404);

    // After AcpManager closes, ACP mutation endpoints map "acp manager closed" -> 503
    acp.shutdown();
    let closed_stop = send_http(addr, "POST", "/api/sessions/sess-demo-1/stop", &[], None).await;
    assert_eq!(closed_stop.status, 503);
    let closed_perm = send_http(
        addr,
        "POST",
        "/api/permissions/p-1/decide",
        &[("Content-Type", "application/json")],
        Some(r#"{"allow":false}"#),
    )
    .await;
    assert_eq!(closed_perm.status, 503);

    handle.shutdown();
}

#[tokio::test]
async fn websocket_sends_hello_streams_live_acp_event_and_unblocks_graceful_shutdown() {
    let temp = TempDir::new("ws-live");
    let repo_dir = temp.path().join("repo");
    std::fs::create_dir_all(&repo_dir).unwrap();

    let paths = WorkspacePaths::from_home(temp.path());
    let acp = make_fake_acp("sess-ws-1", "streamed chunk");
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("ws-secret".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let (keep_awake, _) = make_fake_keep_awake();
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        None,
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();

    let mut ws = RawWsClient::connect(addr, "/ws?token=ws-secret")
        .await
        .expect("websocket handshake should succeed");

    // 1. First message is `hello`
    let hello_raw = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .expect("timed out waiting for hello frame");
    let hello: Value = serde_json::from_str(&hello_raw).unwrap();
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["app"]["name"], "Agent Desk");

    // 2. Dispatch a session and observe live `acpEvent` frames over `/ws`
    let created = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", "Bearer ws-secret"),
        ],
        Some(
            &json!({
                "workspacePath": repo_dir.to_string_lossy(),
                "prompt": "Say hello over WS"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(created.status, 202);

    let mut saw_session_created = false;
    let mut saw_update = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while !(saw_session_created && saw_update) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "timed out waiting for live WS events");
        let frame = tokio::time::timeout(remaining, ws.read_text_frame())
            .await
            .expect("timed out reading WS event frame");
        let parsed: Value = serde_json::from_str(&frame).unwrap();
        if parsed["type"] == "acpEvent" {
            match parsed["event"]["kind"].as_str() {
                Some("sessionCreated") if parsed["event"]["data"]["sessionId"] == "sess-ws-1" => {
                    saw_session_created = true;
                }
                Some("update")
                    if parsed["event"]["data"]["sessionId"] == "sess-ws-1"
                        && parsed["event"]["data"]["text"] == "streamed chunk" =>
                {
                    saw_update = true;
                }
                _ => {}
            }
        }
    }

    // 3. Keep `ws` open and verify `handle.shutdown()` unblocks quickly (< 2s)
    //    even before `acp.shutdown()` is called.
    let started = Instant::now();
    let shutdown_res = tokio::task::spawn_blocking(move || {
        handle.shutdown();
    });
    tokio::time::timeout(Duration::from_secs(2), shutdown_res)
        .await
        .expect("server shutdown must not hang while WS client is open")
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "shutdown took too long: {:?}",
        started.elapsed()
    );

    drop(ws);
    acp.shutdown();
}

#[test]
fn bind_conflict_returns_err_without_panicking() {
    let blocker = TcpListener::bind("127.0.0.1:0").expect("blocker bind should succeed");
    let occupied_port = blocker.local_addr().unwrap().port();

    let temp = TempDir::new("bind-conflict");
    let paths = WorkspacePaths::from_home(temp.path());
    let acp = make_fake_acp("s-conflict", "noop");
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: occupied_port,
        ..Default::default()
    };

    let (keep_awake, _) = make_fake_keep_awake();
    let err = start_embedded_server(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        None,
        make_default_auto_approve(),
    )
    .expect_err("binding an already-occupied port must return Err");
    assert!(!err.is_empty(), "expected descriptive bind error message");

    drop(blocker);
    acp.shutdown();
}

#[tokio::test]
async fn embedded_pwa_serves_static_assets_spa_fallback_and_keeps_api_hook_404_json() {
    let temp = TempDir::new("static-pwa");
    let paths = WorkspacePaths::from_home(temp.path());
    let acp = make_fake_acp("s-pwa", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        None,
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();

    // GET /manifest.json -> 200, no-cache, JSON
    let manifest = send_http(addr, "GET", "/manifest.json", &[], None).await;
    assert_eq!(manifest.status, 200);
    assert_eq!(manifest.header_values("cache-control"), vec!["no-cache"]);
    assert_eq!(manifest.json()["name"], "Agent Desk");

    // GET /sw.js -> 200, no-cache
    let sw = send_http(addr, "GET", "/sw.js", &[], None).await;
    assert_eq!(sw.status, 200);
    assert_eq!(sw.header_values("cache-control"), vec!["no-cache"]);
    assert!(sw.body.contains("self.addEventListener"));

    // GET /sessions/abc -> SPA fallback to index.html with no-cache
    let spa = send_http(addr, "GET", "/sessions/abc", &[], None).await;
    assert_eq!(spa.status, 200);
    assert!(
        spa.header_values("content-type")
            .iter()
            .any(|v| v.starts_with("text/html"))
    );
    assert_eq!(spa.header_values("cache-control"), vec!["no-cache"]);
    assert!(spa.body.contains(r#"<div id="root">"#));

    // Real hashed asset under /assets/ -> 200, immutable cache
    let asset_start = spa
        .body
        .find("/assets/")
        .expect("index.html should reference a /assets/ bundle");
    let asset_rest = &spa.body[asset_start..];
    let asset_end = asset_rest.find('"').unwrap();
    let asset_path = &asset_rest[..asset_end];
    let asset = send_http(addr, "GET", asset_path, &[], None).await;
    assert_eq!(asset.status, 200);
    assert_eq!(
        asset.header_values("cache-control"),
        vec!["public, max-age=31536000, immutable"]
    );

    // Reserved missing /api/* and /hook/* routes -> 404 JSON (NEVER HTML!)
    for path in ["/api/nonexistent", "/hook/unknown"] {
        let resp = send_http(addr, "GET", path, &[], None).await;
        assert_eq!(resp.status, 404, "path={path}");
        assert!(
            resp.header_values("content-type")
                .iter()
                .any(|v| v.contains("application/json")),
            "expected JSON 404 for {path}"
        );
        assert_eq!(resp.json()["error"], "not found");
    }

    // Missing static asset under /assets/ -> 404
    let missing_js = send_http(addr, "GET", "/assets/missing.js", &[], None).await;
    assert_eq!(missing_js.status, 404);

    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn keep_awake_endpoint_persists_broadcasts_ws_and_delivers_ui_events() {
    let temp = TempDir::new("keep-awake-api");
    let paths = WorkspacePaths::from_home(temp.path());
    let acp = make_fake_acp("s-ka", "noop");
    let (keep_awake, fake_inhibitor) = make_fake_keep_awake();
    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );

    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("ka-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        Arc::clone(&keep_awake),
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let ui_rx = handle.subscribe_ui_events();

    // Unauthenticated POST /api/settings/keep-awake -> 401
    let unauth = send_http(
        addr,
        "POST",
        "/api/settings/keep-awake",
        &[("Content-Type", "application/json")],
        Some(r#"{"enabled":true}"#),
    )
    .await;
    assert_eq!(unauth.status, 401);

    // Connect WS client and verify initial `hello` reports `keepAwake: false`.
    let mut ws = RawWsClient::connect(addr, "/ws?token=ka-pin")
        .await
        .expect("ws handshake should succeed");
    let hello_raw = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .expect("timed out waiting for hello");
    let hello: Value = serde_json::from_str(&hello_raw).unwrap();
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["keepAwake"], false);

    // Enable Keep-Awake via HTTP API
    let enable_resp = send_http(
        addr,
        "POST",
        "/api/settings/keep-awake",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", "Bearer ka-pin"),
        ],
        Some(r#"{"enabled":true}"#),
    )
    .await;
    assert_eq!(enable_resp.status, 200);
    assert_eq!(enable_resp.json()["keepAwake"], true);
    assert!(fake_inhibitor.is_held());
    assert_eq!(fake_inhibitor.acquire_count(), 1);
    assert!(store.get_keep_awake().unwrap());

    // GET /api/state reflects keepAwake=true and seeded local accessUrls
    let state_resp = send_http(
        addr,
        "GET",
        "/api/state",
        &[("Authorization", "Bearer ka-pin")],
        None,
    )
    .await;
    assert_eq!(state_resp.status, 200);
    let state_json = state_resp.json();
    assert_eq!(state_json["keepAwake"], true);
    let access_urls = state_json["accessUrls"].as_array().unwrap();
    assert!(!access_urls.is_empty());
    assert_eq!(access_urls[0]["kind"], "local");
    assert_eq!(
        access_urls[0]["url"],
        format!("http://127.0.0.1:{}", addr.port())
    );
    assert_eq!(handle.access_urls().len(), 1);

    // WS client receives `keepAwakeChanged`
    let ws_frame = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .expect("timed out waiting for keepAwakeChanged over WS");
    let ws_json: Value = serde_json::from_str(&ws_frame).unwrap();
    assert_eq!(ws_json["type"], "keepAwakeChanged");
    assert_eq!(ws_json["keepAwake"], true);

    // Desktop UI channel receives `ServerUiEvent::KeepAwakeChanged(true)`
    assert_eq!(
        ui_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        ServerUiEvent::KeepAwakeChanged(true)
    );

    // Desktop-initiated broadcast pushes `keepAwakeChanged` to WS clients
    handle.broadcast_keep_awake(false);
    let desktop_ws_frame = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .expect("timed out waiting for desktop broadcast_keep_awake over WS");
    let desktop_ws_json: Value = serde_json::from_str(&desktop_ws_frame).unwrap();
    assert_eq!(desktop_ws_json["type"], "keepAwakeChanged");
    assert_eq!(desktop_ws_json["keepAwake"], false);

    // Disable Keep-Awake via HTTP API
    let disable_resp = send_http(
        addr,
        "POST",
        "/api/settings/keep-awake",
        &[
            ("Content-Type", "application/json"),
            ("Authorization", "Bearer ka-pin"),
        ],
        Some(r#"{"enabled":false}"#),
    )
    .await;
    assert_eq!(disable_resp.status, 200);
    assert_eq!(disable_resp.json()["keepAwake"], false);
    assert!(!fake_inhibitor.is_held());
    assert_eq!(fake_inhibitor.release_count(), 1);
    assert!(!store.get_keep_awake().unwrap());
    assert_eq!(
        ui_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        ServerUiEvent::KeepAwakeChanged(false)
    );

    // Shutting down clears UI event senders so GPUI pump unblocks cleanly
    handle.shutdown();
    assert!(matches!(
        ui_rx.recv_timeout(Duration::from_secs(1)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    let late_rx = handle.subscribe_ui_events();
    assert!(matches!(
        late_rx.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));

    drop(ws);
    acp.shutdown();
}

fn make_test_ua_keys() -> (p256::SecretKey, Vec<u8>, [u8; 16], String, String) {
    let ua_secret = p256::SecretKey::random(&mut OsRng);
    let ua_pub_bytes = ua_secret
        .public_key()
        .to_encoded_point(false)
        .as_bytes()
        .to_vec();
    let mut ua_auth = [0u8; 16];
    OsRng.fill_bytes(&mut ua_auth);
    let p256dh = URL_SAFE_NO_PAD.encode(&ua_pub_bytes);
    let auth = URL_SAFE_NO_PAD.encode(ua_auth);
    (ua_secret, ua_pub_bytes, ua_auth, p256dh, auth)
}

fn decrypt_aes128gcm_for_test(
    ua_secret: &p256::SecretKey,
    ua_pub_bytes: &[u8],
    ua_auth: &[u8],
    encrypted: &[u8],
) -> Vec<u8> {
    assert!(encrypted.len() > 86, "encrypted payload too short");
    let salt = &encrypted[0..16];
    let rs = u32::from_be_bytes([encrypted[16], encrypted[17], encrypted[18], encrypted[19]]);
    assert_eq!(rs, PUSH_RECORD_SIZE);
    assert_eq!(encrypted[20], 65);
    let as_pub_bytes = &encrypted[21..86];
    let ciphertext = &encrypted[86..];

    let as_pub = p256::PublicKey::from_sec1_bytes(as_pub_bytes).expect("valid as_pub");
    let shared = p256::ecdh::diffie_hellman(ua_secret.to_nonzero_scalar(), as_pub.as_affine());

    let mut key_info = Vec::with_capacity(14 + ua_pub_bytes.len() + as_pub_bytes.len());
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(ua_pub_bytes);
    key_info.extend_from_slice(as_pub_bytes);

    let hkdf_key = Hkdf::<Sha256>::new(Some(ua_auth), shared.raw_secret_bytes().as_slice());
    let mut ikm = [0u8; 32];
    hkdf_key.expand(&key_info, &mut ikm).expect("expand ikm");

    let hkdf_cek = Hkdf::<Sha256>::new(Some(salt), &ikm);
    let mut cek = [0u8; 16];
    hkdf_cek
        .expand(b"Content-Encoding: aes128gcm\0", &mut cek)
        .expect("expand cek");
    let mut nonce = [0u8; 12];
    hkdf_cek
        .expand(b"Content-Encoding: nonce\0", &mut nonce)
        .expect("expand nonce");

    let cipher = Aes128Gcm::new_from_slice(&cek).expect("aes128gcm");
    let mut padded = cipher
        .decrypt(Nonce::from_slice(&nonce), ciphertext)
        .expect("gcm decrypt");
    assert_eq!(padded.pop(), Some(0x02));
    padded
}

#[derive(Debug, Clone)]
struct CapturedPushDelivery {
    authorization: String,
    content_encoding: String,
    ttl: String,
    urgency: String,
    body: Vec<u8>,
}

#[tokio::test]
async fn web_push_endpoints_encrypt_deliver_to_mock_gateway_and_prune_410_gone() {
    let temp = TempDir::new("web-push-api");
    let paths = WorkspacePaths::from_home(temp.path());
    let acp = make_fake_acp("s-push", "done");
    let (keep_awake, _) = make_fake_keep_awake();
    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );

    let captured_ok: Arc<Mutex<Vec<CapturedPushDelivery>>> = Arc::new(Mutex::new(Vec::new()));
    let gone_hits = Arc::new(AtomicUsize::new(0));

    let gw_ok_capture = Arc::clone(&captured_ok);
    let gw_gone_hits = Arc::clone(&gone_hits);
    let gateway_router = Router::new()
        .route(
            "/push/ok",
            post(move |headers: HeaderMap, body: Bytes| {
                let capture = Arc::clone(&gw_ok_capture);
                async move {
                    let header_str = |name: &str| {
                        headers
                            .get(name)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_string()
                    };
                    capture.lock().unwrap().push(CapturedPushDelivery {
                        authorization: header_str("authorization"),
                        content_encoding: header_str("content-encoding"),
                        ttl: header_str("ttl"),
                        urgency: header_str("urgency"),
                        body: body.to_vec(),
                    });
                    StatusCode::CREATED
                }
            }),
        )
        .route(
            "/push/gone",
            post(move || {
                let hits = Arc::clone(&gw_gone_hits);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    StatusCode::GONE
                }
            }),
        );

    let gw_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_task = tokio::spawn(async move {
        let _ = axum::serve(gw_listener, gateway_router).await;
    });

    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("push-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer push-pin");

    // 1. GET /api/state exposes pushSupported=true and remoteIntercept=false
    let state_resp = send_http(addr, "GET", "/api/state", &[auth_header], None).await;
    assert_eq!(state_resp.status, 200);
    let state_json = state_resp.json();
    assert_eq!(state_json["pushSupported"], true);
    assert_eq!(state_json["remoteIntercept"], false);

    // 2. GET /api/push/vapid-public-key returns non-empty VAPID public key
    let vapid_resp = send_http(
        addr,
        "GET",
        "/api/push/vapid-public-key",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(vapid_resp.status, 200);
    let public_key = vapid_resp.json()["publicKey"]
        .as_str()
        .expect("publicKey string")
        .to_string();
    assert!(!public_key.is_empty());

    // 3. Subscribe both /push/ok and /push/gone endpoints
    let (ok_secret, ok_pub, ok_auth, ok_p256dh, ok_auth_b64) = make_test_ua_keys();
    let (_gone_secret, _gone_pub, _gone_auth, gone_p256dh, gone_auth_b64) = make_test_ua_keys();
    let ok_endpoint = format!("http://{gw_addr}/push/ok");
    let gone_endpoint = format!("http://{gw_addr}/push/gone");

    let bad_sub = send_http(
        addr,
        "POST",
        "/api/push/subscribe",
        &[auth_header, ("Content-Type", "application/json")],
        Some(
            &json!({
                "endpoint": "not-a-valid-url",
                "keys": { "p256dh": ok_p256dh, "auth": ok_auth_b64 }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(bad_sub.status, 400);

    for (endpoint, p256dh, auth_b64) in [
        (&ok_endpoint, &ok_p256dh, &ok_auth_b64),
        (&gone_endpoint, &gone_p256dh, &gone_auth_b64),
    ] {
        let sub_resp = send_http(
            addr,
            "POST",
            "/api/push/subscribe",
            &[
                auth_header,
                ("Content-Type", "application/json"),
                ("User-Agent", "AgentDeskTestUA/1.0"),
            ],
            Some(
                &json!({
                    "endpoint": endpoint,
                    "keys": { "p256dh": p256dh, "auth": auth_b64 }
                })
                .to_string(),
            ),
        )
        .await;
        assert_eq!(sub_resp.status, 200);
        assert_eq!(sub_resp.json()["ok"], true);
    }
    assert_eq!(store.list_bucket(PUSH_SUB_BUCKET).unwrap().len(), 2);

    // 4. Mark /push/ok endpoint visible via /api/push/presence and via GET /api/state headers
    let pres_resp = send_http(
        addr,
        "POST",
        "/api/push/presence",
        &[auth_header, ("Content-Type", "application/json")],
        Some(&json!({ "endpoint": ok_endpoint, "visible": true }).to_string()),
    )
    .await;
    assert_eq!(pres_resp.status, 200);
    assert_eq!(pres_resp.json()["ok"], true);

    let state_with_presence = send_http(
        addr,
        "GET",
        "/api/state",
        &[
            auth_header,
            ("X-App-Visible", "1"),
            ("X-Push-Endpoint", &ok_endpoint),
        ],
        None,
    )
    .await;
    assert_eq!(state_with_presence.status, 200);

    // 5. POST /api/push/test with EMPTY body and NO Content-Type header bypasses presence,
    //    delivers encrypted RFC 8291 payload to /push/ok, and prunes 410 /push/gone!
    let test_resp = send_http(addr, "POST", "/api/push/test", &[auth_header], None).await;
    assert_eq!(test_resp.status, 200, "body={}", test_resp.body);
    let test_json = test_resp.json();
    assert_eq!(test_json["ok"], true);
    assert_eq!(test_json["sent"], 1);
    assert!(test_json["error"].as_str().is_some());
    assert_eq!(gone_hits.load(Ordering::SeqCst), 1);

    // Verify captured delivery headers and decrypt the aes128gcm ciphertext
    let deliveries = captured_ok.lock().unwrap().clone();
    assert_eq!(deliveries.len(), 1);
    let delivery = &deliveries[0];
    assert!(delivery.authorization.starts_with("vapid t="));
    assert!(
        delivery
            .authorization
            .ends_with(&format!(", k={public_key}")),
        "unexpected Authorization header: {}",
        delivery.authorization
    );
    assert_eq!(delivery.content_encoding, "aes128gcm");
    assert_eq!(delivery.ttl, "86400");
    assert_eq!(delivery.urgency, "high");

    let decrypted = decrypt_aes128gcm_for_test(&ok_secret, &ok_pub, &ok_auth, &delivery.body);
    let decrypted_json: Value =
        serde_json::from_slice(&decrypted).expect("decrypted push body must be JSON");
    assert_eq!(decrypted_json["kind"], "test");
    assert_eq!(decrypted_json["title"], "Agent Desk");
    assert_eq!(decrypted_json["url"], "/#/");

    // 410 Gone endpoint must have been pruned from SettingsStore
    let remaining_subs = store.list_bucket(PUSH_SUB_BUCKET).unwrap();
    assert_eq!(remaining_subs.len(), 1);
    assert!(remaining_subs[0].1.contains("/push/ok"));

    // 6. Second POST /api/push/test (empty body) succeeds with no `error` field now that 410 was pruned
    let test_resp_2 = send_http(addr, "POST", "/api/push/test", &[auth_header], None).await;
    assert_eq!(test_resp_2.status, 200);
    let test_json_2 = test_resp_2.json();
    assert_eq!(test_json_2["ok"], true);
    assert_eq!(test_json_2["sent"], 1);
    assert!(test_json_2.get("error").is_none());

    // 7. POST /api/push/unsubscribe rejects blank endpoint and removes /push/ok
    let bad_unsub = send_http(
        addr,
        "POST",
        "/api/push/unsubscribe",
        &[auth_header, ("Content-Type", "application/json")],
        Some(r#"{"endpoint":"   "}"#),
    )
    .await;
    assert_eq!(bad_unsub.status, 400);

    let unsub = send_http(
        addr,
        "POST",
        "/api/push/unsubscribe",
        &[auth_header, ("Content-Type", "application/json")],
        Some(&json!({ "endpoint": ok_endpoint }).to_string()),
    )
    .await;
    assert_eq!(unsub.status, 200);
    assert_eq!(unsub.json()["ok"], true);
    assert!(store.list_bucket(PUSH_SUB_BUCKET).unwrap().is_empty());

    gw_task.abort();
    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn hook_pre_tool_use_waits_for_permission_decide_and_cleans_up_on_disconnect() {
    let temp = TempDir::new("hook-bridge-api");
    let paths = WorkspacePaths::from_home(temp.path());
    let acp = make_fake_acp("s-hook", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );

    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("hook-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg.clone(),
        paths.clone(),
        Arc::clone(&acp),
        AppInfo::default(),
        Arc::clone(&keep_awake),
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer hook-pin");
    let ui_rx = handle.subscribe_ui_events();

    // 1. Connect WS and verify initial hello has remoteIntercept: false
    let mut ws = RawWsClient::connect(addr, "/ws?token=hook-pin")
        .await
        .expect("ws handshake should succeed");
    let hello_raw = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .expect("timed out waiting for hello");
    let hello: Value = serde_json::from_str(&hello_raw).unwrap();
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["remoteIntercept"], false);

    // 2. While remoteIntercept is false, PreToolUse returns {"decision":"ask"} immediately
    let pre_tool_payload = json!({
        "conversationId": "conv-hook-1",
        "hookEventName": "PreToolUse",
        "toolCall": {
            "name": "run_command",
            "args": {
                "BypassSandbox": true,
                "CommandLine": "git push origin main"
            }
        }
    })
    .to_string();

    let ask_resp = send_http(
        addr,
        "POST",
        "/hook/PreToolUse",
        &[("Content-Type", "application/json")],
        Some(&pre_tool_payload),
    )
    .await;
    assert_eq!(ask_resp.status, 200);
    assert_eq!(ask_resp.json()["decision"], "ask");

    // Non-intercepted tool (BypassSandbox: false) returns {"decision":"allow"}
    let allow_sandboxed = send_http(
        addr,
        "POST",
        "/hook/PreToolUse",
        &[("Content-Type", "application/json")],
        Some(
            &json!({
                "conversationId": "conv-hook-1",
                "toolCall": {
                    "name": "run_command",
                    "args": { "BypassSandbox": false, "CommandLine": "ls" }
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(allow_sandboxed.status, 200);
    assert_eq!(allow_sandboxed.json()["decision"], "allow");

    // Stop and PostToolUse responses
    let stop_resp = send_http(addr, "POST", "/hook/Stop", &[], Some("{}")).await;
    assert_eq!(stop_resp.status, 200);
    assert_eq!(stop_resp.json()["decision"], "allow");

    let post_tool_resp = send_http(addr, "POST", "/hook/PostToolUse", &[], Some("{}")).await;
    assert_eq!(post_tool_resp.status, 200);
    assert_eq!(post_tool_resp.json(), json!({}));

    // 3. Enable Remote Intercept via POST /api/settings/remote-intercept
    let toggle_resp = send_http(
        addr,
        "POST",
        "/api/settings/remote-intercept",
        &[auth_header, ("Content-Type", "application/json")],
        Some(r#"{"enabled":true}"#),
    )
    .await;
    assert_eq!(toggle_resp.status, 200);
    assert_eq!(toggle_resp.json()["remoteIntercept"], true);
    assert!(store.get_remote_intercept().unwrap());

    let ws_toggle_raw = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .expect("timed out waiting for remoteInterceptChanged");
    let ws_toggle: Value = serde_json::from_str(&ws_toggle_raw).unwrap();
    assert_eq!(ws_toggle["type"], "remoteInterceptChanged");
    assert_eq!(ws_toggle["remoteIntercept"], true);

    // 4. Send POST /hook/PreToolUse concurrently, observe hook-perm-* on WS, and approve via /api/permissions/{id}/decide
    let hook_payload_clone = pre_tool_payload.clone();
    let hook_task = tokio::spawn(async move {
        send_http(
            addr,
            "POST",
            "/hook/PreToolUse",
            &[("Content-Type", "application/json")],
            Some(&hook_payload_clone),
        )
        .await
    });

    let perm_req = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent" && v["event"]["kind"] == "permissionRequested"
    })
    .await;
    assert_eq!(perm_req["type"], "acpEvent");
    assert_eq!(perm_req["event"]["kind"], "permissionRequested");
    let perm_id = perm_req["event"]["data"]["id"]
        .as_str()
        .expect("perm id")
        .to_string();
    assert!(
        perm_id.starts_with("hook-perm-"),
        "unexpected perm id: {perm_id}"
    );
    assert_eq!(perm_req["event"]["data"]["sessionId"], "conv-hook-1");
    assert_eq!(perm_req["event"]["data"]["toolName"], "run_command");
    assert_eq!(perm_req["event"]["data"]["summary"], "git push origin main");
    assert!(matches!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::HookPermissionRequested(ref info) if info.id == perm_id
    ));

    let decide_resp = send_http(
        addr,
        "POST",
        &format!("/api/permissions/{perm_id}/decide"),
        &[auth_header, ("Content-Type", "application/json")],
        Some(r#"{"allow":true}"#),
    )
    .await;
    assert_eq!(decide_resp.status, 200);
    assert_eq!(decide_resp.json()["ok"], true);

    let hook_http_resp = tokio::time::timeout(Duration::from_secs(2), hook_task)
        .await
        .expect("hook HTTP response timed out")
        .unwrap();
    assert_eq!(hook_http_resp.status, 200);
    let hook_json = hook_http_resp.json();
    assert_eq!(hook_json["decision"], "allow");
    assert_eq!(hook_json["reason"], "Approved via Agent Desk");

    let perm_resolved = read_ws_until(&mut ws, |v| v["type"] != "notificationCreated").await;
    assert_eq!(perm_resolved["type"], "acpEvent");
    assert_eq!(perm_resolved["event"]["kind"], "permissionResolved");
    assert_eq!(perm_resolved["event"]["data"]["permId"], perm_id);
    assert_eq!(perm_resolved["event"]["data"]["sessionId"], "conv-hook-1");
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::HookPermissionResolved {
            perm_id: perm_id.clone(),
            session_id: "conv-hook-1".to_string(),
        }
    );

    // 5. Abrupt TCP disconnect before deciding triggers RAII PendingHookGuard cleanup!
    let drop_payload = json!({
        "conversationId": "conv-hook-drop",
        "hookEventName": "PreToolUse",
        "toolCall": {
            "name": "run_command",
            "args": {
                "BypassSandbox": true,
                "CommandLine": "rm -rf /tmp/demo"
            }
        }
    })
    .to_string();
    let mut raw_stream = TcpStream::connect(addr).await.unwrap();
    let raw_req = format!(
        "POST /hook/PreToolUse HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        drop_payload.len(),
        drop_payload
    );
    raw_stream.write_all(raw_req.as_bytes()).await.unwrap();
    raw_stream.flush().await.unwrap();

    let drop_perm = read_ws_until(&mut ws, |v| v["type"] != "notificationCreated").await;
    assert_eq!(drop_perm["event"]["kind"], "permissionRequested");
    let drop_perm_id = drop_perm["event"]["data"]["id"]
        .as_str()
        .expect("second perm id")
        .to_string();
    assert!(drop_perm_id.starts_with("hook-perm-"));
    assert_eq!(drop_perm["event"]["data"]["sessionId"], "conv-hook-drop");
    assert!(matches!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::HookPermissionRequested(ref info) if info.id == drop_perm_id
    ));

    // Abruptly close the TCP connection without waiting for a response.
    drop(raw_stream);

    // RAII PendingHookGuard must emit permissionResolved and remove the permission from /api/state.
    let drop_resolved = read_ws_until(&mut ws, |v| v["type"] != "notificationCreated").await;
    assert_eq!(drop_resolved["type"], "acpEvent");
    assert_eq!(drop_resolved["event"]["kind"], "permissionResolved");
    assert_eq!(drop_resolved["event"]["data"]["permId"], drop_perm_id);
    assert_eq!(
        drop_resolved["event"]["data"]["sessionId"],
        "conv-hook-drop"
    );
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::HookPermissionResolved {
            perm_id: drop_perm_id,
            session_id: "conv-hook-drop".to_string(),
        }
    );

    let state_after_drop = send_http(addr, "GET", "/api/state", &[auth_header], None).await;
    assert_eq!(state_after_drop.status, 200);
    assert!(
        state_after_drop.json()["pendingPermissions"]
            .as_array()
            .unwrap()
            .is_empty(),
        "pendingPermissions should be empty after hook client disconnect"
    );

    // 6. GET /hook/unknown must STILL return 404 JSON (NOT 405 Method Not Allowed!)
    let get_hook = send_http(addr, "GET", "/hook/unknown", &[], None).await;
    assert_eq!(get_hook.status, 404);
    assert!(
        get_hook
            .header_values("content-type")
            .iter()
            .any(|v| v.contains("application/json"))
    );
    assert_eq!(get_hook.json()["error"], "not found");

    // Invalid / empty JSON on POST /hook/PreToolUse returns safe fallback 200 {"decision":"ask"}
    let bad_hook_json = send_http(
        addr,
        "POST",
        "/hook/PreToolUse",
        &[("Content-Type", "application/json")],
        Some("{not-valid-json"),
    )
    .await;
    assert_eq!(bad_hook_json.status, 200);
    assert_eq!(bad_hook_json.json()["decision"], "ask");

    // 7. Calling build_router directly without ConnectInfo fails closed with 403 Forbidden
    //    and push endpoints return 503 when PushService is None.
    let (ws_tx, _) = broadcast::channel::<WsServerMessage>(16);
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    let bare_fs = Arc::new(agent_desk_core::projectfs::ProjectFsService::new(
        cfg.home_dir.clone().unwrap_or_else(|| PathBuf::from(".")),
    ));
    let bare_cloner = Arc::new(agent_desk_core::projectfs::ProjectCloneManager::new(
        agent_desk_core::projectfs::CloneManagerConfig {
            fs: Arc::clone(&bare_fs),
            runner: None,
            timeout: None,
            on_complete: None,
            on_change: None,
        },
    ));
    let bare_editors = Arc::new(agent_desk_core::editors::EditorManager::new(Arc::new(
        EmptyTestEditorEnv,
    )));
    let bare_ui_event_tx = Arc::new(Mutex::new(Vec::new()));
    let bare_notifications = Arc::new(agent_desk_server::ServerNotificationHub::new(
        None,
        ws_tx.clone(),
        Arc::clone(&bare_ui_event_tx),
        None,
    ));
    let bare_state = Arc::new(AppServerState {
        live_settings: Arc::new(RwLock::new(
            agent_desk_server::LiveServerSettings::from_config(&cfg, None),
        )),
        config: cfg,
        paths,
        acp: Arc::clone(&acp),
        app_info: AppInfo::default(),
        live: Arc::new(RwLock::new(ServerLiveState::default())),
        ws_tx,
        shutdown_rx,
        keep_awake: Arc::clone(&keep_awake),
        settings_store: None,
        access_urls: Arc::new(RwLock::new(Vec::new())),
        ui_event_tx: bare_ui_event_tx,
        push: None,
        hook_bridge: Arc::new(HookBridge::new(true)),
        auto_approve: make_default_auto_approve(),
        queued_sessions: Arc::new(RwLock::new(HashSet::new())),
        workflow_engine: None,
        automation_engine: None,
        feature_manager: None,
        workspace_file_cache: Arc::new(agent_desk_core::workspace_files::WorkspaceFileCache::new()),
        protected_attachment_ids: Arc::new(RwLock::new(HashSet::new())),
        ls_permissions: Arc::new(agent_desk_server::LsPermissionManager::new()),
        project_fs: bare_fs,
        project_cloner: bare_cloner,
        editors: bare_editors,
        git_forge: None,
        pr_review_runner: None,
        extensions: None,
        notifications: bare_notifications,
    });
    let bare_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bare_addr = bare_listener.local_addr().unwrap();
    let bare_router = build_router(bare_state);
    let bare_task = tokio::spawn(async move {
        let _ = axum::serve(bare_listener, bare_router).await;
    });

    let forbidden = send_http(
        bare_addr,
        "POST",
        "/hook/PreToolUse",
        &[("Content-Type", "application/json")],
        Some(&pre_tool_payload),
    )
    .await;
    assert_eq!(forbidden.status, 403);
    assert_eq!(forbidden.json()["error"], "hook endpoint is loopback-only");

    let push_unavail_key = send_http(
        bare_addr,
        "GET",
        "/api/push/vapid-public-key",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(push_unavail_key.status, 503);

    let push_unavail_test =
        send_http(bare_addr, "POST", "/api/push/test", &[auth_header], None).await;
    assert_eq!(push_unavail_test.status, 503);

    bare_task.abort();
    drop(ws);
    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn hook_ask_question_submits_answers_and_skips_with_formatted_reason() {
    let temp = TempDir::new("hook-ask-wizard");
    let paths = WorkspacePaths::from_home(temp.path());
    let acp = make_fake_acp("s-hook-ask", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );

    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("ask-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        Arc::clone(&keep_awake),
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer ask-pin");
    let ui_rx = handle.subscribe_ui_events();

    let mut ws = RawWsClient::connect(addr, "/ws?token=ask-pin")
        .await
        .expect("ws handshake should succeed");
    let _hello_raw = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .expect("timed out waiting for hello");

    let toggle_resp = send_http(
        addr,
        "POST",
        "/api/settings/remote-intercept",
        &[auth_header, ("Content-Type", "application/json")],
        Some(r#"{"enabled":true}"#),
    )
    .await;
    assert_eq!(toggle_resp.status, 200);
    let _ws_toggle = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .expect("timed out waiting for remoteInterceptChanged");

    // 1. Submit ask_question with 2 questions -> returns formatted answer reason
    let ask_payload = json!({
        "conversationId": "conv-ask-1",
        "workspacePaths": ["/tmp/demo-ask"],
        "hookEventName": "PreToolUse",
        "toolCall": {
            "name": "ask_question",
            "args": {
                "questions": [
                    {
                        "question": "Which DB?",
                        "options": ["SQLite", "Postgres"],
                        "isMultiSelect": false
                    },
                    {
                        "question": "Extra modules?",
                        "options": ["Push", "Metrics"],
                        "isMultiSelect": true
                    }
                ]
            }
        }
    })
    .to_string();

    let hook_task = tokio::spawn(async move {
        send_http(
            addr,
            "POST",
            "/hook/PreToolUse",
            &[("Content-Type", "application/json")],
            Some(&ask_payload),
        )
        .await
    });

    let perm_req = read_ws_until(&mut ws, |v| v["type"] != "notificationCreated").await;
    assert_eq!(perm_req["type"], "acpEvent");
    assert_eq!(perm_req["event"]["kind"], "permissionRequested");
    let perm_data = &perm_req["event"]["data"];
    let perm_id = perm_data["id"].as_str().expect("perm id").to_string();
    assert!(perm_id.starts_with("hook-perm-"));
    assert_eq!(perm_data["sessionId"], "conv-ask-1");
    assert_eq!(perm_data["toolName"], "ask_question");
    assert_eq!(perm_data["summary"], "Which DB?");
    assert_eq!(perm_data["questions"].as_array().unwrap().len(), 2);
    assert_eq!(perm_data["questions"][0]["question"], "Which DB?");
    assert_eq!(perm_data["questions"][1]["isMultiSelect"], true);

    let ui_req = recv_ui_until(&ui_rx, |ev| {
        !matches!(ev, ServerUiEvent::NotificationCreated { .. })
    });
    match ui_req {
        ServerUiEvent::HookPermissionRequested(info) => {
            assert_eq!(info.id, perm_id);
            assert_eq!(info.session_id, "conv-ask-1");
            assert_eq!(info.questions.len(), 2);
        }
        other => panic!("expected HookPermissionRequested, got {other:?}"),
    }

    let state_with_ask = send_http(addr, "GET", "/api/state", &[auth_header], None).await;
    assert_eq!(state_with_ask.status, 200);
    let pending = state_with_ask.json()["pendingPermissions"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["id"], perm_id);
    assert_eq!(pending[0]["questions"].as_array().unwrap().len(), 2);

    let decide_resp = send_http(
        addr,
        "POST",
        &format!("/api/permissions/{perm_id}/decide"),
        &[auth_header, ("Content-Type", "application/json")],
        Some(
            &json!({
                "allow": true,
                "answers": [
                    {
                        "question": "Which DB?",
                        "selectedOptions": ["SQLite"],
                        "customText": "with WAL",
                        "skipped": false
                    },
                    {
                        "question": "Extra modules?",
                        "selectedOptions": ["Push", "Metrics"],
                        "customText": "",
                        "skipped": false
                    }
                ]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(decide_resp.status, 200);

    let hook_resp = tokio::time::timeout(Duration::from_secs(2), hook_task)
        .await
        .expect("ask_question hook response timed out")
        .unwrap();
    assert_eq!(hook_resp.status, 200);
    let hook_json = hook_resp.json();
    assert_eq!(hook_json["decision"], "deny");
    assert_eq!(
        hook_json["reason"],
        "User answered via Agent Desk (do not ask again):\n- Which DB?: SQLite (with WAL)\n- Extra modules?: Push, Metrics"
    );

    let ws_resolved = read_ws_until(&mut ws, |v| v["type"] != "notificationCreated").await;
    assert_eq!(ws_resolved["event"]["kind"], "permissionResolved");
    assert_eq!(ws_resolved["event"]["data"]["permId"], perm_id);
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::HookPermissionResolved {
            perm_id: perm_id.clone(),
            session_id: "conv-ask-1".to_string(),
        }
    );

    // 2. Skip user_question (allow: false) -> returns skipped reason
    let skip_payload = json!({
        "conversationId": "conv-ask-2",
        "hookEventName": "PreToolUse",
        "toolCall": {
            "name": "user_question",
            "args": {
                "questions": [
                    { "question": "Skip this?", "options": ["Yes", "No"] }
                ]
            }
        }
    })
    .to_string();

    let skip_task = tokio::spawn(async move {
        send_http(
            addr,
            "POST",
            "/hook/PreToolUse",
            &[("Content-Type", "application/json")],
            Some(&skip_payload),
        )
        .await
    });

    let skip_req = read_ws_until(&mut ws, |v| v["type"] != "notificationCreated").await;
    let skip_perm_id = skip_req["event"]["data"]["id"]
        .as_str()
        .expect("skip perm id")
        .to_string();
    assert!(matches!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::HookPermissionRequested(ref info) if info.id == skip_perm_id
    ));

    let skip_decide = send_http(
        addr,
        "POST",
        &format!("/api/permissions/{skip_perm_id}/decide"),
        &[auth_header, ("Content-Type", "application/json")],
        Some(r#"{"allow":false}"#),
    )
    .await;
    assert_eq!(skip_decide.status, 200);

    let skip_hook_resp = tokio::time::timeout(Duration::from_secs(2), skip_task)
        .await
        .expect("skip hook response timed out")
        .unwrap();
    assert_eq!(skip_hook_resp.status, 200);
    let skip_json = skip_hook_resp.json();
    assert_eq!(skip_json["decision"], "deny");
    assert_eq!(
        skip_json["reason"],
        "User skipped the question via Agent Desk."
    );
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::HookPermissionResolved {
            perm_id: skip_perm_id,
            session_id: "conv-ask-2".to_string(),
        }
    );

    drop(ws);
    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn auto_approve_api_persists_handles_recommended_ask_and_sweeps_pending() {
    let temp = TempDir::new("auto-approve-api");
    let paths = WorkspacePaths::from_home(temp.path());
    let acp = make_fake_acp("s-aa", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let auto_approve = Arc::new(AutoApproveManager::new(
        store.get_auto_approve_config().unwrap(),
    ));

    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("aa-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        Arc::clone(&keep_awake),
        Some(Arc::clone(&store)),
        Arc::clone(&auto_approve),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer aa-pin");
    let ui_rx = handle.subscribe_ui_events();

    let mut ws = RawWsClient::connect(addr, "/ws?token=aa-pin")
        .await
        .expect("ws handshake should succeed");
    let hello_raw = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .expect("timed out waiting for hello");
    let hello: Value = serde_json::from_str(&hello_raw).unwrap();
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["remoteIntercept"], false);
    assert_eq!(hello["autoApprove"]["global"], false);
    assert_eq!(hello["autoApprove"]["projects"], json!({}));
    assert_eq!(hello["autoApprove"]["sessions"], json!({}));

    // Unauthenticated & missing target validation
    let unauth = send_http(
        addr,
        "POST",
        "/api/settings/auto-approve",
        &[("Content-Type", "application/json")],
        Some(r#"{"scope":"global","enabled":true}"#),
    )
    .await;
    assert_eq!(unauth.status, 401);

    let missing_proj = send_http(
        addr,
        "POST",
        "/api/settings/auto-approve",
        &[auth_header, ("Content-Type", "application/json")],
        Some(r#"{"scope":"project","enabled":true}"#),
    )
    .await;
    assert_eq!(missing_proj.status, 400);

    // 1. Enable global auto-approve (persists, updates /api/state, WS + UI event)
    let enable_global = send_http(
        addr,
        "POST",
        "/api/settings/auto-approve",
        &[auth_header, ("Content-Type", "application/json")],
        Some(r#"{"scope":"global","enabled":true}"#),
    )
    .await;
    assert_eq!(enable_global.status, 200);
    assert_eq!(enable_global.json()["autoApprove"]["global"], true);
    assert!(store.get_auto_approve_config().unwrap().global);

    let state_after_global = send_http(addr, "GET", "/api/state", &[auth_header], None).await;
    assert_eq!(state_after_global.status, 200);
    assert_eq!(state_after_global.json()["autoApprove"]["global"], true);

    let ws_global_raw = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .expect("timed out waiting for global autoApproveChanged");
    let ws_global: Value = serde_json::from_str(&ws_global_raw).unwrap();
    assert_eq!(ws_global["type"], "autoApproveChanged");
    assert_eq!(ws_global["autoApprove"]["global"], true);
    assert!(matches!(
        ui_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        ServerUiEvent::AutoApproveChanged(ref c) if c.global
    ));

    // 2. Even with remoteIntercept == false, global auto-approve immediately resolves
    //    ask_question with (Recommended) / (Đề xuất) and run_command!
    let rec_ask_resp = send_http(
        addr,
        "POST",
        "/hook/PreToolUse",
        &[("Content-Type", "application/json")],
        Some(
            &json!({
                "conversationId": "conv-rec-1",
                "hookEventName": "PreToolUse",
                "toolCall": {
                    "name": "ask_question",
                    "args": {
                        "questions": [
                            { "question": "DB?", "options": ["(Recommended) SQLite", "Postgres"] },
                            { "question": "Mode?", "options": ["Manual", "(Đề xuất) WAL"] }
                        ]
                    }
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(rec_ask_resp.status, 200);
    let rec_ask_json = rec_ask_resp.json();
    assert_eq!(rec_ask_json["decision"], "deny");
    assert_eq!(
        rec_ask_json["reason"],
        "User answered via Agent Desk (do not ask again):\n- DB?: (Recommended) SQLite\n- Mode?: (Đề xuất) WAL"
    );

    let auto_cmd_resp = send_http(
        addr,
        "POST",
        "/hook/PreToolUse",
        &[("Content-Type", "application/json")],
        Some(
            &json!({
                "conversationId": "conv-rec-1",
                "hookEventName": "PreToolUse",
                "toolCall": {
                    "name": "run_command",
                    "args": { "BypassSandbox": true, "CommandLine": "cargo test" }
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(auto_cmd_resp.status, 200);
    assert_eq!(auto_cmd_resp.json()["decision"], "allow");
    assert_eq!(
        auto_cmd_resp.json()["reason"],
        "Auto-approved by Agent Desk"
    );

    // 3. Disable global, enable remoteIntercept, queue manual ask_question + run_command + recommended ask_question,
    //    then enable Project auto-approve and verify sweep resolves eligible pending hooks!
    let disable_global = send_http(
        addr,
        "POST",
        "/api/settings/auto-approve",
        &[auth_header, ("Content-Type", "application/json")],
        Some(r#"{"scope":"global","enabled":false}"#),
    )
    .await;
    assert_eq!(disable_global.status, 200);
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .unwrap();
    let _ = ui_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    let enable_ri = send_http(
        addr,
        "POST",
        "/api/settings/remote-intercept",
        &[auth_header, ("Content-Type", "application/json")],
        Some(r#"{"enabled":true}"#),
    )
    .await;
    assert_eq!(enable_ri.status, 200);
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .unwrap();

    // Queue ask_question WITHOUT (Recommended)
    let manual_ask_payload = json!({
        "conversationId": "conv-sweep-1",
        "workspacePaths": ["/tmp/Demo-Proj"],
        "hookEventName": "PreToolUse",
        "toolCall": {
            "name": "ask_question",
            "args": {
                "questions": [{ "question": "Manual choice?", "options": ["Opt A", "Opt B"] }]
            }
        }
    })
    .to_string();
    let manual_task = tokio::spawn(async move {
        send_http(
            addr,
            "POST",
            "/hook/PreToolUse",
            &[("Content-Type", "application/json")],
            Some(&manual_ask_payload),
        )
        .await
    });
    let ws_m_req = read_ws_until(&mut ws, |v| v["type"] != "notificationCreated").await;
    let manual_perm_id = ws_m_req["event"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let _ = recv_ui_until(&ui_rx, |ev| {
        !matches!(ev, ServerUiEvent::NotificationCreated { .. })
    });

    // Queue run_command on Demo-Proj
    let sweep_cmd_payload = json!({
        "conversationId": "conv-sweep-1",
        "workspacePaths": ["/tmp/Demo-Proj"],
        "hookEventName": "PreToolUse",
        "toolCall": {
            "name": "run_command",
            "args": { "BypassSandbox": true, "CommandLine": "git push" }
        }
    })
    .to_string();
    let sweep_cmd_task = tokio::spawn(async move {
        send_http(
            addr,
            "POST",
            "/hook/PreToolUse",
            &[("Content-Type", "application/json")],
            Some(&sweep_cmd_payload),
        )
        .await
    });
    let ws_c_req = read_ws_until(&mut ws, |v| v["type"] != "notificationCreated").await;
    let sweep_cmd_perm_id = ws_c_req["event"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let _ = recv_ui_until(&ui_rx, |ev| {
        !matches!(ev, ServerUiEvent::NotificationCreated { .. })
    });

    // Queue ask_question WITH (Recommended) via cwd fallback
    let sweep_rec_payload = json!({
        "conversationId": "conv-sweep-2",
        "cwd": "/tmp/demo-proj",
        "hookEventName": "PreToolUse",
        "toolCall": {
            "name": "ask_question",
            "args": {
                "questions": [{ "question": "Confirm?", "options": ["(Recommended) Yes", "No"] }]
            }
        }
    })
    .to_string();
    let sweep_rec_task = tokio::spawn(async move {
        send_http(
            addr,
            "POST",
            "/hook/PreToolUse",
            &[("Content-Type", "application/json")],
            Some(&sweep_rec_payload),
        )
        .await
    });
    let ws_r_req = read_ws_until(&mut ws, |v| v["type"] != "notificationCreated").await;
    let sweep_rec_perm_id = ws_r_req["event"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let _ = recv_ui_until(&ui_rx, |ev| {
        !matches!(ev, ServerUiEvent::NotificationCreated { .. })
    });

    // Enable project auto-approve for "Demo-Proj" -> sweeps cmd + rec_ask, leaves manual_ask!
    let enable_proj = send_http(
        addr,
        "POST",
        "/api/settings/auto-approve",
        &[auth_header, ("Content-Type", "application/json")],
        Some(r#"{"scope":"project","target":"Demo-Proj","enabled":true}"#),
    )
    .await;
    assert_eq!(enable_proj.status, 200);
    assert_eq!(
        enable_proj.json()["autoApprove"]["projects"]["demo-proj"],
        true
    );

    let cmd_hook_resp = tokio::time::timeout(Duration::from_secs(2), sweep_cmd_task)
        .await
        .expect("swept command hook timed out")
        .unwrap();
    assert_eq!(cmd_hook_resp.status, 200);
    assert_eq!(cmd_hook_resp.json()["decision"], "allow");
    assert_eq!(
        cmd_hook_resp.json()["reason"],
        "Auto-approved by Agent Desk"
    );

    let rec_hook_resp = tokio::time::timeout(Duration::from_secs(2), sweep_rec_task)
        .await
        .expect("swept recommended ask hook timed out")
        .unwrap();
    assert_eq!(rec_hook_resp.status, 200);
    assert_eq!(rec_hook_resp.json()["decision"], "deny");
    assert_eq!(
        rec_hook_resp.json()["reason"],
        "User answered via Agent Desk (do not ask again):\n- Confirm?: (Recommended) Yes"
    );

    // Collect WS frames: 2 permissionResolved + 1 autoApproveChanged
    let mut resolved_ws_ids = Vec::new();
    let mut saw_proj_changed_ws = false;
    for _ in 0..3 {
        let frame = read_ws_until(&mut ws, |v| v["type"] != "notificationCreated").await;
        match frame["type"].as_str() {
            Some("acpEvent") if frame["event"]["kind"] == "permissionResolved" => {
                resolved_ws_ids.push(
                    frame["event"]["data"]["permId"]
                        .as_str()
                        .unwrap()
                        .to_string(),
                );
            }
            Some("autoApproveChanged") => {
                assert_eq!(frame["autoApprove"]["projects"]["demo-proj"], true);
                saw_proj_changed_ws = true;
            }
            other => panic!("unexpected WS frame: {other:?} -> {frame}"),
        }
    }
    assert!(saw_proj_changed_ws);
    assert!(resolved_ws_ids.contains(&sweep_cmd_perm_id));
    assert!(resolved_ws_ids.contains(&sweep_rec_perm_id));

    // Collect UI events: 2 HookPermissionResolved + 1 AutoApproveChanged
    let mut resolved_ui_ids = Vec::new();
    let mut saw_proj_changed_ui = false;
    for _ in 0..3 {
        match recv_ui_until(&ui_rx, |ev| {
            !matches!(ev, ServerUiEvent::NotificationCreated { .. })
        }) {
            ServerUiEvent::HookPermissionResolved { perm_id, .. } => {
                resolved_ui_ids.push(perm_id);
            }
            ServerUiEvent::AutoApproveChanged(cfg) => {
                assert_eq!(cfg.projects.get("demo-proj"), Some(&true));
                saw_proj_changed_ui = true;
            }
            other => panic!("unexpected UI event: {other:?}"),
        }
    }
    assert!(saw_proj_changed_ui);
    assert!(resolved_ui_ids.contains(&sweep_cmd_perm_id));
    assert!(resolved_ui_ids.contains(&sweep_rec_perm_id));

    // Manual ask_question without (Recommended) MUST still be pending
    let state_remaining = send_http(addr, "GET", "/api/state", &[auth_header], None).await;
    assert_eq!(state_remaining.status, 200);
    let remaining_perms = state_remaining.json()["pendingPermissions"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(remaining_perms.len(), 1);
    assert_eq!(remaining_perms[0]["id"], manual_perm_id);

    // Cleanly skip remaining manual ask_question via EmbeddedServerHandle::decide_hook_permission
    assert!(
        handle
            .decide_hook_permission("hook-perm-missing", false, None, None)
            .is_err()
    );
    handle
        .decide_hook_permission(&manual_perm_id, false, None, None)
        .expect("handle.decide_hook_permission should resolve manual ask");
    let manual_resp = tokio::time::timeout(Duration::from_secs(2), manual_task)
        .await
        .expect("manual ask hook timed out")
        .unwrap();
    assert_eq!(
        manual_resp.json()["reason"],
        "User skipped the question via Agent Desk."
    );
    let _ = read_ws_until(&mut ws, |v| v["type"] != "notificationCreated").await;
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::HookPermissionResolved {
            perm_id: manual_perm_id,
            session_id: "conv-sweep-1".to_string(),
        }
    );

    // Verify EmbeddedServerHandle::broadcast_auto_approve and session scope API + sweep helper
    let session_enable = send_http(
        addr,
        "POST",
        "/api/settings/auto-approve",
        &[auth_header, ("Content-Type", "application/json")],
        Some(r#"{"scope":"session","target":"conv-sess-only","enabled":true}"#),
    )
    .await;
    assert_eq!(session_enable.status, 200);
    assert_eq!(
        session_enable.json()["autoApprove"]["sessions"]["conv-sess-only"],
        true
    );
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .unwrap();
    let _ = ui_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    let mut desktop_cfg = auto_approve.snapshot();
    desktop_cfg.global = true;
    handle.broadcast_auto_approve(desktop_cfg);
    let ws_desktop: Value = serde_json::from_str(
        &tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ws_desktop["type"], "autoApproveChanged");
    assert_eq!(ws_desktop["autoApprove"]["global"], true);

    assert_eq!(
        handle.sweep_auto_approve_pending(&auto_approve.snapshot(), &HashMap::new()),
        0
    );

    drop(ws);
    handle.shutdown();
    acp.shutdown();
}

struct ControllableAcpHarness {
    hold_prompt: Arc<(Mutex<bool>, Condvar)>,
    closed_sessions: Arc<Mutex<Vec<String>>>,
}

impl ControllableAcpHarness {
    fn new(initially_held: bool) -> Self {
        Self {
            hold_prompt: Arc::new((Mutex::new(initially_held), Condvar::new())),
            closed_sessions: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn set_held(&self, held: bool) {
        let (lock, cvar) = &*self.hold_prompt;
        let mut guard = lock.lock().unwrap();
        *guard = held;
        cvar.notify_all();
    }

    fn closed_sessions(&self) -> Vec<String> {
        self.closed_sessions.lock().unwrap().clone()
    }
}

struct ControllableAcpStarter {
    session_id: String,
    reply_text: String,
    hold_prompt: Arc<(Mutex<bool>, Condvar)>,
    closed_sessions: Arc<Mutex<Vec<String>>>,
}

impl AcpStarter for ControllableAcpStarter {
    fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
        let session_id = self.session_id.clone();
        let reply_text = self.reply_text.clone();
        let hold_prompt = Arc::clone(&self.hold_prompt);
        let hold_prompt_shutdown = Arc::clone(&self.hold_prompt);
        let closed_sessions = Arc::clone(&self.closed_sessions);
        let out_tx_shutdown = out_tx.clone();
        let shutdown_guard: Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>> =
            Arc::new(Mutex::new(Some(out_tx_shutdown)));
        let shutdown_guard_for_cb = Arc::clone(&shutdown_guard);
        let next_session_seq = AtomicUsize::new(0);

        std::thread::spawn(move || {
            let mut reader = BufReader::new(PipeReader::new(in_rx));
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let id = msg.get("id").cloned();

                match method {
                    "initialize" => {
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "protocolVersion": 1 }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    "session/new" => {
                        if let Some(id) = id {
                            let seq = next_session_seq.fetch_add(1, Ordering::Relaxed);
                            let issued_sid = if seq == 0 {
                                session_id.clone()
                            } else {
                                format!("{session_id}-{}", seq + 1)
                            };
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "sessionId": issued_sid,
                                    "models": {
                                        "availableModels": [
                                            { "modelId": "claude-sonnet", "name": "Claude Sonnet" }
                                        ],
                                        "currentModelId": "claude-sonnet"
                                    }
                                }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    "session/prompt" => {
                        {
                            let (lock, cvar) = &*hold_prompt;
                            let mut guard = lock.lock().unwrap();
                            while *guard {
                                guard = cvar.wait(guard).unwrap();
                            }
                        }
                        let sid = msg
                            .pointer("/params/sessionId")
                            .and_then(Value::as_str)
                            .unwrap_or(&session_id);
                        let notif = json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": sid,
                                "update": {
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": reply_text }
                                }
                            }
                        });
                        let _ = out_tx.send(format!("{notif}\n").into_bytes());
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "end_turn" }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    "session/close" => {
                        if let Some(sid) = msg.pointer("/params/sessionId").and_then(Value::as_str)
                        {
                            closed_sessions.lock().unwrap().push(sid.to_string());
                        }
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {}
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    _ => {
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {}
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                }
            }
            if let Ok(mut guard) = shutdown_guard.lock() {
                guard.take();
            }
        });

        Ok(AcpTransport {
            stdin: Box::new(PipeWriter { tx: in_tx }),
            stdout: Box::new(PipeReader::new(out_rx)),
            stderr: Some(Box::new(Cursor::new(Vec::<u8>::new()))),
            pid: None,
            shutdown: Box::new(move || {
                let (lock, cvar) = &*hold_prompt_shutdown;
                if let Ok(mut guard) = lock.lock() {
                    *guard = false;
                    cvar.notify_all();
                }
                if let Ok(mut guard) = shutdown_guard_for_cb.lock() {
                    guard.take();
                }
            }),
        })
    }
}

fn make_controllable_acp(
    session_id: &str,
    reply_text: &str,
    initially_held: bool,
) -> (Arc<AgentRuntime>, Arc<ControllableAcpHarness>) {
    let harness = Arc::new(ControllableAcpHarness::new(initially_held));
    let starter = Arc::new(ControllableAcpStarter {
        session_id: session_id.to_string(),
        reply_text: reply_text.to_string(),
        hold_prompt: Arc::clone(&harness.hold_prompt),
        closed_sessions: Arc::clone(&harness.closed_sessions),
    });
    let cfg = AcpConfig {
        home_dir: None,
        binary_path: Some(PathBuf::from("fake-agy")),
        app_data_dir: "antigravity".to_string(),
        disable_sandbox: true,
        agent_type: AgentType::Antigravity,
        starter,
    };
    let (mgr, _rx) = AgentRuntime::new(cfg);
    (Arc::new(mgr), harness)
}

async fn read_ws_until<F>(ws: &mut RawWsClient, mut pred: F) -> Value
where
    F: FnMut(&Value) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for expected WS frame"
        );
        let raw = tokio::time::timeout(remaining, ws.read_text_frame())
            .await
            .expect("timed out reading WS frame");
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        if pred(&parsed) {
            return parsed;
        }
    }
}

fn recv_ui_until<F>(ui_rx: &mpsc::Receiver<ServerUiEvent>, mut pred: F) -> ServerUiEvent
where
    F: FnMut(&ServerUiEvent) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut last_seen: Option<ServerUiEvent> = None;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for expected ServerUiEvent (last seen: {last_seen:?})"
        );
        match ui_rx.recv_timeout(remaining) {
            Ok(ev) => {
                if pred(&ev) {
                    return ev;
                }
                if matches!(
                    ev,
                    ServerUiEvent::AgentTurnNotify { .. }
                        | ServerUiEvent::NotificationCreated { .. }
                ) {
                    last_seen = Some(ev);
                    continue;
                }
                panic!("unexpected ServerUiEvent while waiting for match: {ev:?}");
            }
            Err(err) => {
                panic!(
                    "timed out waiting for expected ServerUiEvent ({err}; last seen: {last_seen:?})"
                );
            }
        }
    }
}

#[tokio::test]
async fn labels_crud_api_seeds_defaults_enforces_validation_and_cascades_delete() {
    let temp = TempDir::new("labels-crud-api");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_dir = temp.path().join("repos").join("Alpha");
    std::fs::create_dir_all(&proj_dir).unwrap();

    {
        let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
        hub_store
            .set_kv(
                "project",
                "p-alpha",
                &json!({
                    "id": "p-alpha",
                    "name": "Alpha",
                    "path": proj_dir.display().to_string(),
                    "nodeId": "n1",
                    "source": "local"
                })
                .to_string(),
            )
            .unwrap();
        hub_store
            .set_kv(
                "session",
                "s-label-1",
                &json!({
                    "id": "s-label-1",
                    "agentType": "opencode",
                    "workspacePath": proj_dir.display().to_string(),
                    "projectName": "Alpha",
                    "title": "Label Target Session",
                    "updatedAt": 1_796_815_800
                })
                .to_string(),
            )
            .unwrap();
    }

    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let acp = make_fake_acp("s-unused", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("lbl-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer lbl-pin");
    let json_ct = ("Content-Type", "application/json");
    let ui_rx = handle.subscribe_ui_events();

    let mut ws = RawWsClient::connect(addr, "/ws?token=lbl-pin")
        .await
        .expect("ws handshake should succeed");
    let _hello = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .expect("timed out waiting for hello");

    // 1. GET /api/labels and GET /api/state both return the 4 seeded default labels
    let labels_resp = send_http(addr, "GET", "/api/labels", &[auth_header], None).await;
    assert_eq!(labels_resp.status, 200);
    let seeded_labels = labels_resp.json()["labels"].as_array().unwrap().clone();
    let seeded_names: Vec<&str> = seeded_labels
        .iter()
        .map(|l| l["name"].as_str().unwrap())
        .collect();
    assert_eq!(seeded_names, vec!["Bug", "Feature", "Research", "Work"]);

    let state_resp = send_http(addr, "GET", "/api/state", &[auth_header], None).await;
    assert_eq!(state_resp.status, 200);
    assert_eq!(state_resp.json()["labels"], json!(seeded_labels));

    // 2. POST /api/labels without color auto-picks least-used color ("amber") -> 201 + Resync + UI event
    let created_resp = send_http(
        addr,
        "POST",
        "/api/labels",
        &[auth_header, json_ct],
        Some(r#"{"name":"  Urgent  "}"#),
    )
    .await;
    assert_eq!(created_resp.status, 201);
    let created = created_resp.json();
    let created_id = created["id"].as_str().unwrap().to_string();
    assert!(created_id.starts_with("lbl_"));
    assert_eq!(created["name"], "Urgent");
    assert_eq!(created["color"], "amber");

    let ws_resync = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    assert_eq!(ws_resync["type"], "resync");
    assert_eq!(
        ui_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        ServerUiEvent::WorkspaceMetadataChanged
    );

    // 3. Validation & duplicate detection
    let dup_resp = send_http(
        addr,
        "POST",
        "/api/labels",
        &[auth_header, json_ct],
        Some(r#"{"name":"urgent","color":"teal"}"#),
    )
    .await;
    assert_eq!(dup_resp.status, 409);
    assert_eq!(dup_resp.json()["code"], "duplicate_label");

    let bad_color_resp = send_http(
        addr,
        "POST",
        "/api/labels",
        &[auth_header, json_ct],
        Some(r#"{"name":"Other","color":"neon"}"#),
    )
    .await;
    assert_eq!(bad_color_resp.status, 400);
    assert_eq!(bad_color_resp.json()["code"], "invalid_label");

    // 4. PUT /api/labels/{id} updates name and color -> 200 + Resync + UI event
    let updated_resp = send_http(
        addr,
        "PUT",
        &format!("/api/labels/{created_id}"),
        &[auth_header, json_ct],
        Some(r#"{"name":"Hotfix","color":"pink"}"#),
    )
    .await;
    assert_eq!(updated_resp.status, 200);
    assert_eq!(updated_resp.json()["id"], created_id);
    assert_eq!(updated_resp.json()["name"], "Hotfix");
    assert_eq!(updated_resp.json()["color"], "pink");
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::WorkspaceMetadataChanged
    );

    let missing_update = send_http(
        addr,
        "PUT",
        "/api/labels/lbl_missing",
        &[auth_header, json_ct],
        Some(r#"{"name":"Missing","color":"blue"}"#),
    )
    .await;
    assert_eq!(missing_update.status, 404);
    assert_eq!(missing_update.json()["code"], "label_not_found");

    // 5. Assign label to session, then DELETE /api/labels/{id} cascades removal + emits Resync & UI event
    let assign_resp = send_http(
        addr,
        "PUT",
        "/api/sessions/s-label-1/labels",
        &[auth_header, json_ct],
        Some(&json!({ "labelIds": [created_id] }).to_string()),
    )
    .await;
    assert_eq!(assign_resp.status, 200);
    assert_eq!(assign_resp.json()["labelIds"], json!([created_id]));
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::WorkspaceMetadataChanged
    );

    let delete_resp = send_http(
        addr,
        "DELETE",
        &format!("/api/labels/{created_id}"),
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(delete_resp.status, 200);
    assert_eq!(delete_resp.json()["ok"], true);
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::WorkspaceMetadataChanged
    );

    let after_del_state = send_http(addr, "GET", "/api/state", &[auth_header], None).await;
    assert_eq!(after_del_state.status, 200);
    let after_json = after_del_state.json();
    assert!(
        after_json["labels"]
            .as_array()
            .unwrap()
            .iter()
            .all(|l| l["id"] != created_id)
    );
    let sess = after_json["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "s-label-1")
        .unwrap();
    assert_eq!(sess["labelIds"], json!([]));

    drop(ws);
    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn session_metadata_apis_persist_to_state_db_sync_synthetic_and_leave_hub_untouched() {
    let temp = TempDir::new("session-metadata-apis");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_a = temp.path().join("repos").join("ProjA");
    let proj_b = temp.path().join("repos").join("ProjB");
    std::fs::create_dir_all(&proj_a).unwrap();
    std::fs::create_dir_all(&proj_b).unwrap();

    {
        let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
        hub_store
            .set_kv(
                "project",
                "p-a",
                &json!({
                    "id": "p-a",
                    "name": "ProjA",
                    "path": proj_a.display().to_string(),
                    "nodeId": "n1",
                    "source": "local"
                })
                .to_string(),
            )
            .unwrap();
        hub_store
            .set_kv(
                "project",
                "p-b",
                &json!({
                    "id": "p-b",
                    "name": "ProjB",
                    "path": proj_b.display().to_string(),
                    "nodeId": "n1",
                    "source": "local"
                })
                .to_string(),
            )
            .unwrap();
        for i in 1..=11 {
            hub_store
                .set_kv(
                    "session_label_def",
                    &format!("lbl_{i}"),
                    &json!({
                        "id": format!("lbl_{i}"),
                        "name": format!("Label {i}"),
                        "color": "blue"
                    })
                    .to_string(),
                )
                .unwrap();
        }
        hub_store
            .set_kv(
                "session",
                "s-hub-1",
                &json!({
                    "id": "s-hub-1",
                    "agentType": "opencode",
                    "workspacePath": proj_a.display().to_string(),
                    "projectName": "ProjA",
                    "title": "Original Hub Base Title",
                    "updatedAt": 1_796_815_800
                })
                .to_string(),
            )
            .unwrap();
        hub_store
            .set_kv(
                "session_title",
                "s-hub-1",
                r#"{"title":"Hub Override Title"}"#,
            )
            .unwrap();
        hub_store
            .set_kv("session_pin", "s-hub-1", r#"{"pinnedAt":1796815100}"#)
            .unwrap();
        hub_store
            .set_kv("session_lifecycle", "s-hub-1", r#"{"state":"on_hold"}"#)
            .unwrap();
        hub_store
            .set_kv(
                "session_labels",
                "s-hub-1",
                r#"{"labelIds":["lbl_1","lbl_2"]}"#,
            )
            .unwrap();
        hub_store
            .set_kv("session_group", "s-hub-1", r#"{"groupId":"grp-1"}"#)
            .unwrap();
    }

    let hub_bytes_before = std::fs::read(&paths.hub_db).unwrap();
    let hub_mtime_before = std::fs::metadata(&paths.hub_db)
        .unwrap()
        .modified()
        .unwrap();

    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let acp = make_fake_acp("s-synth-meta", "synth reply");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("meta-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths.clone(),
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer meta-pin");
    let json_ct = ("Content-Type", "application/json");

    let mut ws = RawWsClient::connect(addr, "/ws?token=meta-pin")
        .await
        .expect("ws handshake should succeed");
    let _hello = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .expect("timed out waiting for hello");

    // 1. Title override + reset with "" restoring base title (not hub override) + >200 char rejection
    let too_long_title = "x".repeat(201);
    let long_resp = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-1/title",
        &[auth_header, json_ct],
        Some(&json!({ "title": too_long_title }).to_string()),
    )
    .await;
    assert_eq!(long_resp.status, 400);
    assert_eq!(long_resp.json()["code"], "invalid_title");

    let rename_resp = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-1/title",
        &[auth_header, json_ct],
        Some(r#"{"title":"  Custom Rust Title  "}"#),
    )
    .await;
    assert_eq!(rename_resp.status, 200);
    assert_eq!(rename_resp.json()["title"], "Custom Rust Title");

    let reset_title_resp = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-1/title",
        &[auth_header, json_ct],
        Some(r#"{"title":""}"#),
    )
    .await;
    assert_eq!(reset_title_resp.status, 200);
    assert_eq!(reset_title_resp.json()["title"], "Original Hub Base Title");

    // 2. Pin / unpin + pin idempotency
    let unpin_resp = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-1/pin",
        &[auth_header, json_ct],
        Some(r#"{"pinned":false}"#),
    )
    .await;
    assert_eq!(unpin_resp.status, 200);
    assert!(unpin_resp.json()["pinnedAt"].is_null());

    let pin_resp = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-1/pin",
        &[auth_header, json_ct],
        Some(r#"{"pinned":true}"#),
    )
    .await;
    assert_eq!(pin_resp.status, 200);
    let first_pin_ts = pin_resp.json()["pinnedAt"].as_i64().unwrap();
    assert!(first_pin_ts > 0);

    tokio::time::sleep(Duration::from_millis(5)).await;
    let pin_again_resp = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-1/pin",
        &[auth_header, json_ct],
        Some(r#"{"pinned":true}"#),
    )
    .await;
    assert_eq!(pin_again_resp.status, 200);
    assert_eq!(
        pin_again_resp.json()["pinnedAt"].as_i64(),
        Some(first_pin_ts)
    );

    // 3. Lifecycle validation, update, and "" reset shadowing hub.db
    let bad_lc = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-1/lifecycle",
        &[auth_header, json_ct],
        Some(r#"{"state":"bogus_state"}"#),
    )
    .await;
    assert_eq!(bad_lc.status, 400);
    assert_eq!(bad_lc.json()["code"], "invalid_lifecycle");

    let complete_lc = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-1/lifecycle",
        &[auth_header, json_ct],
        Some(r#"{"state":"complete"}"#),
    )
    .await;
    assert_eq!(complete_lc.status, 200);
    assert_eq!(complete_lc.json()["lifecycleState"], "complete");

    let reset_lc = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-1/lifecycle",
        &[auth_header, json_ct],
        Some(r#"{"state":""}"#),
    )
    .await;
    assert_eq!(reset_lc.status, 200);
    assert!(reset_lc.json()["lifecycleState"].is_null());

    // 4. Labels validation (>10, unknown) & assignment
    let eleven: Vec<String> = (1..=11).map(|i| format!("lbl_{i}")).collect();
    let too_many_lbl = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-1/labels",
        &[auth_header, json_ct],
        Some(&json!({ "labelIds": eleven }).to_string()),
    )
    .await;
    assert_eq!(too_many_lbl.status, 400);
    assert_eq!(too_many_lbl.json()["code"], "too_many_labels");

    let unknown_lbl = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-1/labels",
        &[auth_header, json_ct],
        Some(r#"{"labelIds":["lbl_does_not_exist"]}"#),
    )
    .await;
    assert_eq!(unknown_lbl.status, 400);
    assert_eq!(unknown_lbl.json()["code"], "unknown_label");

    let set_lbl = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-1/labels",
        &[auth_header, json_ct],
        Some(r#"{"labelIds":["lbl_3","lbl_1","lbl_3"]}"#),
    )
    .await;
    assert_eq!(set_lbl.status, 200);
    assert_eq!(set_lbl.json()["labelIds"], json!(["lbl_3", "lbl_1"]));

    // 5. Project move (valid & invalid_project)
    let bad_proj = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-1/project",
        &[auth_header, json_ct],
        Some(r#"{"workspacePath":"/definitely/not/a/real/project"}"#),
    )
    .await;
    assert_eq!(bad_proj.status, 400);
    assert_eq!(bad_proj.json()["code"], "invalid_project");

    let move_proj = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-1/project",
        &[auth_header, json_ct],
        Some(&json!({ "workspacePath": proj_b.display().to_string() }).to_string()),
    )
    .await;
    assert_eq!(move_proj.status, 200);
    assert_eq!(
        move_proj.json()["workspacePath"],
        proj_b.display().to_string()
    );
    assert_eq!(move_proj.json()["projectName"], "ProjB");
    assert_eq!(move_proj.json()["groupId"], "");

    // 6. Create a brand new synthetic session and verify state.db overrides apply to it in GET /api/state
    let create_synth = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_a.display().to_string(),
                "prompt": "Initial Synth Prompt"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(create_synth.status, 202);
    let _ = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent"
            && v["event"]["kind"] == "turnCompleted"
            && v["event"]["data"]["sessionId"] == "s-synth-meta"
    })
    .await;

    assert_eq!(
        send_http(
            addr,
            "PUT",
            "/api/sessions/s-synth-meta/title",
            &[auth_header, json_ct],
            Some(r#"{"title":"Synth Custom"}"#),
        )
        .await
        .status,
        200
    );
    assert_eq!(
        send_http(
            addr,
            "PUT",
            "/api/sessions/s-synth-meta/pin",
            &[auth_header, json_ct],
            Some(r#"{"pinned":true}"#),
        )
        .await
        .status,
        200
    );
    assert_eq!(
        send_http(
            addr,
            "PUT",
            "/api/sessions/s-synth-meta/lifecycle",
            &[auth_header, json_ct],
            Some(r#"{"state":"dropped"}"#),
        )
        .await
        .status,
        200
    );
    assert_eq!(
        send_http(
            addr,
            "PUT",
            "/api/sessions/s-synth-meta/labels",
            &[auth_header, json_ct],
            Some(r#"{"labelIds":["lbl_2"]}"#),
        )
        .await
        .status,
        200
    );
    assert_eq!(
        send_http(
            addr,
            "PUT",
            "/api/sessions/s-synth-meta/project",
            &[auth_header, json_ct],
            Some(r#"{"projectId":"p-b"}"#),
        )
        .await
        .status,
        200
    );

    let state_with_synth = send_http(addr, "GET", "/api/state", &[auth_header], None).await;
    assert_eq!(state_with_synth.status, 200);
    let state_json = state_with_synth.json();
    let synth_entry = state_json["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "s-synth-meta")
        .expect("synthetic session should be returned in /api/state");
    assert_eq!(synth_entry["title"], "Synth Custom");
    assert!(synth_entry["pinnedAt"].as_i64().is_some());
    assert_eq!(synth_entry["lifecycleState"], "dropped");
    assert_eq!(synth_entry["labelIds"], json!(["lbl_2"]));
    assert_eq!(synth_entry["workspacePath"], proj_b.display().to_string());
    assert_eq!(synth_entry["projectName"], "ProjB");

    // Resetting synthetic session title restores original prompt title
    let reset_synth_title = send_http(
        addr,
        "PUT",
        "/api/sessions/s-synth-meta/title",
        &[auth_header, json_ct],
        Some(r#"{"title":""}"#),
    )
    .await;
    assert_eq!(reset_synth_title.status, 200);
    assert_eq!(reset_synth_title.json()["title"], "Initial Synth Prompt");

    // 7. Original hub.db remained completely untouched on disk
    assert_eq!(std::fs::read(&paths.hub_db).unwrap(), hub_bytes_before);
    assert_eq!(
        std::fs::metadata(&paths.hub_db)
            .unwrap()
            .modified()
            .unwrap(),
        hub_mtime_before
    );

    drop(ws);
    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn session_move_project_and_delete_enforce_active_and_queue_blockers_and_cleanup() {
    let temp = TempDir::new("session-blockers-cleanup");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_a = temp.path().join("repos").join("ProjA");
    let proj_b = temp.path().join("repos").join("ProjB");
    std::fs::create_dir_all(&proj_a).unwrap();
    std::fs::create_dir_all(&proj_b).unwrap();

    {
        let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
        hub_store
            .set_kv(
                "project",
                "p-a",
                &json!({
                    "id": "p-a",
                    "name": "ProjA",
                    "path": proj_a.display().to_string(),
                    "nodeId": "n1",
                    "source": "local"
                })
                .to_string(),
            )
            .unwrap();
        hub_store
            .set_kv(
                "project",
                "p-b",
                &json!({
                    "id": "p-b",
                    "name": "ProjB",
                    "path": proj_b.display().to_string(),
                    "nodeId": "n1",
                    "source": "local"
                })
                .to_string(),
            )
            .unwrap();
    }

    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let (acp, harness) = make_controllable_acp("s-ctrl-1", "done", true);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("blk-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer blk-pin");
    let json_ct = ("Content-Type", "application/json");
    let ui_rx = handle.subscribe_ui_events();

    let mut ws = RawWsClient::connect(addr, "/ws?token=blk-pin")
        .await
        .expect("ws handshake should succeed");
    let _hello = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .expect("timed out waiting for hello");

    // 1. Start a session whose prompt turn stays streaming -> 409 session_active on move & delete
    let start_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_a.display().to_string(),
                "prompt": "Streaming turn"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(start_resp.status, 202);
    let _ = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent"
            && v["event"]["kind"] == "sessionCreated"
            && v["event"]["data"]["sessionId"] == "s-ctrl-1"
    })
    .await;

    let active_move = send_http(
        addr,
        "PUT",
        "/api/sessions/s-ctrl-1/project",
        &[auth_header, json_ct],
        Some(r#"{"projectId":"p-b"}"#),
    )
    .await;
    assert_eq!(active_move.status, 409);
    assert_eq!(active_move.json()["code"], "session_active");

    let active_delete = send_http(
        addr,
        "DELETE",
        "/api/sessions/s-ctrl-1",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(active_delete.status, 409);
    assert_eq!(active_delete.json()["code"], "session_active");

    // Release streaming turn so session returns to Idle
    harness.set_held(false);
    let _ = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent"
            && v["event"]["kind"] == "turnCompleted"
            && v["event"]["data"]["sessionId"] == "s-ctrl-1"
    })
    .await;

    // 2. Enable remoteIntercept and queue a hook permission on s-ctrl-1 -> 409 session_active
    assert_eq!(
        send_http(
            addr,
            "POST",
            "/api/settings/remote-intercept",
            &[auth_header, json_ct],
            Some(r#"{"enabled":true}"#),
        )
        .await
        .status,
        200
    );
    let _ = read_ws_until(&mut ws, |v| v["type"] == "remoteInterceptChanged").await;

    let hook_payload = json!({
        "conversationId": "s-ctrl-1",
        "workspacePaths": [proj_a.display().to_string()],
        "hookEventName": "PreToolUse",
        "toolCall": { "name": "run_command", "args": { "BypassSandbox": true, "CommandLine": "ls" } }
    })
    .to_string();
    let hook_task = tokio::spawn(async move {
        send_http(
            addr,
            "POST",
            "/hook/PreToolUse",
            &[json_ct],
            Some(&hook_payload),
        )
        .await
    });
    let hook_req_ws = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent"
            && v["event"]["kind"] == "permissionRequested"
            && v["event"]["data"]["sessionId"] == "s-ctrl-1"
    })
    .await;
    let hook_perm_id = hook_req_ws["event"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    recv_ui_until(
        &ui_rx,
        |ev| matches!(ev, ServerUiEvent::HookPermissionRequested(info) if info.id == hook_perm_id),
    );

    let hook_active_move = send_http(
        addr,
        "PUT",
        "/api/sessions/s-ctrl-1/project",
        &[auth_header, json_ct],
        Some(r#"{"projectId":"p-b"}"#),
    )
    .await;
    assert_eq!(hook_active_move.status, 409);
    assert_eq!(hook_active_move.json()["code"], "session_active");

    let hook_active_del = send_http(
        addr,
        "DELETE",
        "/api/sessions/s-ctrl-1",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(hook_active_del.status, 409);
    assert_eq!(hook_active_del.json()["code"], "session_active");

    assert_eq!(
        send_http(
            addr,
            "POST",
            &format!("/api/permissions/{hook_perm_id}/decide"),
            &[auth_header, json_ct],
            Some(r#"{"allow":true}"#),
        )
        .await
        .status,
        200
    );
    let _ = tokio::time::timeout(Duration::from_secs(2), hook_task)
        .await
        .unwrap()
        .unwrap();
    let _ = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent" && v["event"]["kind"] == "permissionResolved"
    })
    .await;
    recv_ui_until(&ui_rx, |ev| {
        matches!(
            ev,
            ServerUiEvent::HookPermissionResolved { perm_id, .. } if perm_id == &hook_perm_id
        )
    });

    // 3. Queue blocker via handle.set_queued_sessions -> 409 session_has_queue on move project
    handle.set_queued_sessions(HashSet::from(["s-ctrl-1".to_string()]));
    let queued_move = send_http(
        addr,
        "PUT",
        "/api/sessions/s-ctrl-1/project",
        &[auth_header, json_ct],
        Some(r#"{"projectId":"p-b"}"#),
    )
    .await;
    assert_eq!(queued_move.status, 409);
    assert_eq!(queued_move.json()["code"], "session_has_queue");

    // Clearing queue unblocks move project and invalidates cached ACP session
    handle.set_queued_sessions(HashSet::new());
    let move_ok = send_http(
        addr,
        "PUT",
        "/api/sessions/s-ctrl-1/project",
        &[auth_header, json_ct],
        Some(r#"{"projectId":"p-b"}"#),
    )
    .await;
    assert_eq!(move_ok.status, 200);
    assert_eq!(move_ok.json()["projectName"], "ProjB");
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    recv_ui_until(&ui_rx, |ev| {
        matches!(ev, ServerUiEvent::WorkspaceMetadataChanged)
    });
    assert!(harness.closed_sessions().contains(&"s-ctrl-1".to_string()));

    // 4. Enable session auto-approve on s-ctrl-1, then DELETE /api/sessions/s-ctrl-1
    let aa_resp = send_http(
        addr,
        "POST",
        "/api/settings/auto-approve",
        &[auth_header, json_ct],
        Some(r#"{"scope":"session","target":"s-ctrl-1","enabled":true}"#),
    )
    .await;
    assert_eq!(aa_resp.status, 200);
    assert_eq!(aa_resp.json()["autoApprove"]["sessions"]["s-ctrl-1"], true);
    let _ = read_ws_until(&mut ws, |v| v["type"] == "autoApproveChanged").await;
    assert!(matches!(
        ui_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        ServerUiEvent::AutoApproveChanged(_)
    ));

    let del_resp = send_http(
        addr,
        "DELETE",
        "/api/sessions/s-ctrl-1",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(del_resp.status, 200);
    assert_eq!(del_resp.json()["ok"], true);
    assert_eq!(del_resp.json()["deletedSessionId"], "s-ctrl-1");

    let mut saw_aa_cleared_ws = false;
    let mut saw_resync_ws = false;
    for _ in 0..2 {
        let frame = read_ws_until(&mut ws, |v| {
            v["type"] == "autoApproveChanged" || v["type"] == "resync"
        })
        .await;
        match frame["type"].as_str() {
            Some("autoApproveChanged") => {
                assert!(frame["autoApprove"]["sessions"]["s-ctrl-1"].is_null());
                saw_aa_cleared_ws = true;
            }
            Some("resync") => saw_resync_ws = true,
            other => panic!("unexpected ws frame: {other:?}"),
        }
    }
    assert!(saw_aa_cleared_ws && saw_resync_ws);

    let mut saw_aa_cleared_ui = false;
    let mut saw_meta_changed_ui = false;
    for _ in 0..2 {
        match ui_rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            ServerUiEvent::AutoApproveChanged(cfg) => {
                assert!(!cfg.sessions.contains_key("s-ctrl-1"));
                saw_aa_cleared_ui = true;
            }
            ServerUiEvent::WorkspaceMetadataChanged => saw_meta_changed_ui = true,
            other => panic!("unexpected UI event: {other:?}"),
        }
    }
    assert!(saw_aa_cleared_ui && saw_meta_changed_ui);

    // Deleted synthetic session and its auto-approve key are gone from state and state.db
    let state_after = send_http(addr, "GET", "/api/state", &[auth_header], None).await;
    assert_eq!(state_after.status, 200);
    let state_json = state_after.json();
    assert!(
        state_json["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["id"] != "s-ctrl-1")
    );
    assert!(state_json["autoApprove"]["sessions"]["s-ctrl-1"].is_null());
    assert!(
        !store
            .get_auto_approve_config()
            .unwrap()
            .sessions
            .contains_key("s-ctrl-1")
    );

    // Verify EmbeddedServerHandle::broadcast_resync and prune_deleted_session work end-to-end
    handle.broadcast_resync();
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;

    let synth2_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_a.display().to_string(),
                "prompt": "Second synthetic session"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(synth2_resp.status, 202);
    let _ = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent"
            && v["event"]["kind"] == "turnCompleted"
            && v["event"]["data"]["sessionId"] == "s-ctrl-1-2"
    })
    .await;
    let before_prune = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    assert!(
        before_prune["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == "s-ctrl-1-2")
    );
    handle.prune_deleted_session("s-ctrl-1-2");
    let after_prune = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    assert!(
        after_prune["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["id"] != "s-ctrl-1-2")
    );

    drop(ws);
    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn metadata_routes_require_auth_and_return_503_without_store() {
    let temp = TempDir::new("metadata-auth-503");
    let paths = WorkspacePaths::from_home(temp.path());
    let acp = make_fake_acp("s-503", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("auth-503-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        None,
        make_default_auto_approve(),
    )
    .expect("server should start without settings store");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer auth-503-pin");
    let json_ct = ("Content-Type", "application/json");

    let cases: [(&str, &str, Option<&str>); 10] = [
        ("GET", "/api/labels", None),
        ("POST", "/api/labels", Some(r#"{"name":"Work"}"#)),
        (
            "PUT",
            "/api/labels/lbl_1",
            Some(r#"{"name":"Work","color":"blue"}"#),
        ),
        ("DELETE", "/api/labels/lbl_1", None),
        (
            "PUT",
            "/api/sessions/s-1/title",
            Some(r#"{"title":"New Title"}"#),
        ),
        ("PUT", "/api/sessions/s-1/pin", Some(r#"{"pinned":true}"#)),
        (
            "PUT",
            "/api/sessions/s-1/lifecycle",
            Some(r#"{"state":"on_hold"}"#),
        ),
        (
            "PUT",
            "/api/sessions/s-1/labels",
            Some(r#"{"labelIds":[]}"#),
        ),
        (
            "PUT",
            "/api/sessions/s-1/project",
            Some(r#"{"projectId":"p-1"}"#),
        ),
        ("DELETE", "/api/sessions/s-1", None),
    ];

    for (method, path, body) in cases {
        let headers_no_auth: Vec<(&str, &str)> = if body.is_some() {
            vec![json_ct]
        } else {
            vec![]
        };
        let unauth_resp = send_http(addr, method, path, &headers_no_auth, body).await;
        assert_eq!(
            unauth_resp.status, 401,
            "expected 401 without PIN for {method} {path}"
        );

        let headers_with_auth: Vec<(&str, &str)> = if body.is_some() {
            vec![auth_header, json_ct]
        } else {
            vec![auth_header]
        };
        let no_store_resp = send_http(addr, method, path, &headers_with_auth, body).await;
        assert_eq!(
            no_store_resp.status, 503,
            "expected 503 without settings_store for {method} {path}"
        );
    }

    handle.shutdown();
    acp.shutdown();
}

type RecordedPrompts = Arc<Mutex<Vec<(String, String)>>>;

struct RecordingAcpStarter {
    session_prefix: String,
    reply_text: String,
    recorded_prompts: RecordedPrompts,
}

impl RecordingAcpStarter {
    fn new(session_prefix: &str, reply_text: &str) -> (Self, RecordedPrompts) {
        let recorded_prompts = Arc::new(Mutex::new(Vec::new()));
        let starter = Self {
            session_prefix: session_prefix.to_string(),
            reply_text: reply_text.to_string(),
            recorded_prompts: Arc::clone(&recorded_prompts),
        };
        (starter, recorded_prompts)
    }
}

impl AcpStarter for RecordingAcpStarter {
    fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
        let session_prefix = self.session_prefix.clone();
        let reply_text = self.reply_text.clone();
        let recorded_prompts = Arc::clone(&self.recorded_prompts);
        let out_tx_shutdown = out_tx.clone();
        let shutdown_guard: Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>> =
            Arc::new(Mutex::new(Some(out_tx_shutdown)));
        let shutdown_guard_for_cb = Arc::clone(&shutdown_guard);
        let next_session_seq = AtomicUsize::new(0);

        std::thread::spawn(move || {
            let mut reader = BufReader::new(PipeReader::new(in_rx));
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let id = msg.get("id").cloned();

                match method {
                    "initialize" => {
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "protocolVersion": 1 }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    "session/new" => {
                        if let Some(id) = id {
                            let seq = next_session_seq.fetch_add(1, Ordering::Relaxed) + 1;
                            let issued_sid = format!("{session_prefix}-{seq}");
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "sessionId": issued_sid,
                                    "models": {
                                        "availableModels": [
                                            { "modelId": "claude-sonnet", "name": "Claude Sonnet" }
                                        ],
                                        "currentModelId": "claude-sonnet"
                                    }
                                }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    "session/prompt" => {
                        let sid = msg
                            .pointer("/params/sessionId")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let prompt_text = msg
                            .pointer("/params/prompt")
                            .and_then(Value::as_array)
                            .map(|items| {
                                items
                                    .iter()
                                    .filter_map(|item| item.get("text").and_then(Value::as_str))
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .unwrap_or_default();
                        recorded_prompts
                            .lock()
                            .unwrap()
                            .push((sid.clone(), prompt_text));

                        let notif = json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": sid,
                                "update": {
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": reply_text }
                                }
                            }
                        });
                        let _ = out_tx.send(format!("{notif}\n").into_bytes());
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "end_turn" }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    _ => {
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {}
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                }
            }
            if let Ok(mut guard) = shutdown_guard.lock() {
                guard.take();
            }
        });

        Ok(AcpTransport {
            stdin: Box::new(PipeWriter { tx: in_tx }),
            stdout: Box::new(PipeReader::new(out_rx)),
            stderr: Some(Box::new(Cursor::new(Vec::<u8>::new()))),
            pid: None,
            shutdown: Box::new(move || {
                if let Ok(mut guard) = shutdown_guard_for_cb.lock() {
                    guard.take();
                }
            }),
        })
    }
}

fn make_recording_acp(
    session_prefix: &str,
    reply_text: &str,
) -> (Arc<AgentRuntime>, RecordedPrompts) {
    let (starter, recorded_prompts) = RecordingAcpStarter::new(session_prefix, reply_text);
    let cfg = AcpConfig {
        home_dir: None,
        binary_path: Some(PathBuf::from("fake-agy")),
        app_data_dir: "antigravity".to_string(),
        disable_sandbox: true,
        agent_type: AgentType::Antigravity,
        starter: Arc::new(starter),
    };
    let (mgr, _rx) = AgentRuntime::new(cfg);
    (Arc::new(mgr), recorded_prompts)
}

#[tokio::test]
async fn groups_and_parent_routes_enforce_auth_503_validation_and_emit_resync() {
    // 1. Verify all 7 new routes return 401 without PIN and 503 when settings_store is None.
    let temp_503 = TempDir::new("groups-auth-503");
    let paths_503 = WorkspacePaths::from_home(temp_503.path());
    let acp_503 = make_fake_acp("s-503-grp", "noop");
    let (keep_awake_503, _) = make_fake_keep_awake();
    let cfg_503 = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("grp-pin-503".to_string()),
        home_dir: Some(temp_503.path().to_path_buf()),
        ..Default::default()
    };
    let handle_503 = start_embedded_server_on_ephemeral_port(
        cfg_503,
        paths_503,
        Arc::clone(&acp_503),
        AppInfo::default(),
        keep_awake_503,
        None,
        make_default_auto_approve(),
    )
    .expect("503 test server should start");
    let addr_503 = handle_503.local_addr();
    let auth_503 = ("Authorization", "Bearer grp-pin-503");
    let json_ct = ("Content-Type", "application/json");

    let cases: [(&str, &str, Option<&str>); 7] = [
        ("GET", "/api/groups", None),
        (
            "POST",
            "/api/groups",
            Some(r#"{"projectId":"p-a","name":"Sprint"}"#),
        ),
        ("PUT", "/api/groups/grp_1", Some(r#"{"name":"Renamed"}"#)),
        ("DELETE", "/api/groups/grp_1", None),
        (
            "PUT",
            "/api/groups/grp_1/sessions",
            Some(r#"{"sessionIds":["s-1"]}"#),
        ),
        (
            "PUT",
            "/api/sessions/s-1/group",
            Some(r#"{"groupId":"grp_1"}"#),
        ),
        (
            "PUT",
            "/api/sessions/s-1/parent",
            Some(r#"{"parentSessionId":"s-2"}"#),
        ),
    ];

    for (method, path, body) in cases {
        let headers_no_auth: Vec<(&str, &str)> = if body.is_some() {
            vec![json_ct]
        } else {
            vec![]
        };
        let unauth = send_http(addr_503, method, path, &headers_no_auth, body).await;
        assert_eq!(
            unauth.status, 401,
            "expected 401 without PIN for {method} {path}"
        );

        let headers_auth: Vec<(&str, &str)> = if body.is_some() {
            vec![auth_503, json_ct]
        } else {
            vec![auth_503]
        };
        let no_store = send_http(addr_503, method, path, &headers_auth, body).await;
        assert_eq!(
            no_store.status, 503,
            "expected 503 without settings_store for {method} {path}"
        );
    }

    for payload in [
        r#"{"branchFromSessionId":"s-1","branchFromStepIndex":1,"prompt":"Branch"}"#,
        r#"{"workspacePath":"/tmp","parentSessionId":"s-1","prompt":"Child"}"#,
        r#"{"workspacePath":"/tmp","groupId":"grp_1","prompt":"Grouped"}"#,
    ] {
        let no_store = send_http(
            addr_503,
            "POST",
            "/api/sessions",
            &[auth_503, json_ct],
            Some(payload),
        )
        .await;
        assert_eq!(
            no_store.status, 503,
            "expected 503 without settings_store for POST /api/sessions {payload}"
        );
    }

    handle_503.shutdown();
    acp_503.shutdown();

    // 2. Full CRUD, 1-level hierarchy validation, synthetic session support, Resync + UI event, and read-only hub.db.
    let temp = TempDir::new("groups-parent-crud");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_a = temp.path().join("repos").join("ProjA");
    let proj_b = temp.path().join("repos").join("ProjB");
    std::fs::create_dir_all(&proj_a).unwrap();
    std::fs::create_dir_all(&proj_b).unwrap();

    {
        let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
        hub_store
            .set_kv(
                "project",
                "p-a",
                &json!({
                    "id": "p-a",
                    "name": "ProjA",
                    "path": proj_a.display().to_string(),
                    "nodeId": "n1",
                    "source": "local"
                })
                .to_string(),
            )
            .unwrap();
        hub_store
            .set_kv(
                "project",
                "p-b",
                &json!({
                    "id": "p-b",
                    "name": "ProjB",
                    "path": proj_b.display().to_string(),
                    "nodeId": "n1",
                    "source": "local"
                })
                .to_string(),
            )
            .unwrap();
        hub_store
            .set_kv(
                "session_group_def",
                "grp-hub",
                &json!({
                    "id": "grp-hub",
                    "projectId": "p-a",
                    "name": "Hub Group"
                })
                .to_string(),
            )
            .unwrap();
        for (sid, pname, ws, title, ts) in [
            (
                "s-root-a",
                "ProjA",
                proj_a.display().to_string(),
                "Root A",
                1_796_815_800i64,
            ),
            (
                "s-hub-child",
                "ProjA",
                proj_a.display().to_string(),
                "Hub Child A",
                1_796_815_810i64,
            ),
            (
                "s-other-a",
                "ProjA",
                proj_a.display().to_string(),
                "Other A",
                1_796_815_820i64,
            ),
            (
                "s-b",
                "ProjB",
                proj_b.display().to_string(),
                "Session B",
                1_796_815_830i64,
            ),
        ] {
            hub_store
                .set_kv(
                    "session",
                    sid,
                    &json!({
                        "id": sid,
                        "agentType": "opencode",
                        "workspacePath": ws,
                        "projectName": pname,
                        "title": title,
                        "updatedAt": ts
                    })
                    .to_string(),
                )
                .unwrap();
        }
        hub_store
            .set_kv(
                "session_parent",
                "s-hub-child",
                r#"{"parentSessionId":"s-root-a"}"#,
            )
            .unwrap();
        hub_store
            .set_kv("session_group", "s-other-a", r#"{"groupId":"grp-hub"}"#)
            .unwrap();
    }

    let hub_bytes_before = std::fs::read(&paths.hub_db).unwrap();
    let hub_mtime_before = std::fs::metadata(&paths.hub_db)
        .unwrap()
        .modified()
        .unwrap();

    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let (acp, _) = make_recording_acp("s-synth-grp", "ok");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("grp-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths.clone(),
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer grp-pin");
    let ui_rx = handle.subscribe_ui_events();

    let mut ws = RawWsClient::connect(addr, "/ws?token=grp-pin")
        .await
        .expect("ws handshake should succeed");
    let _hello = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .expect("timed out waiting for hello");

    // Create a synthetic session in ProjA so we verify group/parent APIs also work seamlessly with synthetic sessions.
    let create_synth = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_a.display().to_string(),
                "prompt": "Synthetic A"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(create_synth.status, 202);
    let _ = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent"
            && v["event"]["kind"] == "turnCompleted"
            && v["event"]["data"]["sessionId"] == "s-synth-grp-1"
    })
    .await;

    // GET /api/groups & GET /api/state expose hub.db groups.
    let initial_groups = send_http(addr, "GET", "/api/groups", &[auth_header], None).await;
    assert_eq!(initial_groups.status, 200);
    assert_eq!(
        initial_groups.json()["groups"],
        json!([{ "id": "grp-hub", "projectId": "p-a", "name": "Hub Group" }])
    );

    let initial_state = send_http(addr, "GET", "/api/state", &[auth_header], None).await;
    assert_eq!(initial_state.status, 200);
    assert_eq!(
        initial_state.json()["groups"],
        initial_groups.json()["groups"]
    );

    // POST /api/groups creates a group, resolves child `s-hub-child` -> root `s-root-a`, assigns synthetic session, and emits Resync + UI event.
    let create_grp = send_http(
        addr,
        "POST",
        "/api/groups",
        &[auth_header, json_ct],
        Some(
            &json!({
                "projectId": "p-a",
                "name": "  Sprint 1  ",
                "sessionIds": ["s-hub-child", "s-synth-grp-1"]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(create_grp.status, 201);
    let grp_json = create_grp.json();
    let gid = grp_json["id"].as_str().unwrap().to_string();
    assert!(gid.starts_with("grp_"));
    assert_eq!(grp_json["projectId"], "p-a");
    assert_eq!(grp_json["name"], "Sprint 1");
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    recv_ui_until(&ui_rx, |ev| {
        matches!(ev, ServerUiEvent::WorkspaceMetadataChanged)
    });

    let after_create_state = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    let sessions_arr = after_create_state["sessions"].as_array().unwrap();
    let find_sess = |sid: &str| {
        sessions_arr
            .iter()
            .find(|s| s["id"] == sid)
            .cloned()
            .unwrap()
    };
    assert_eq!(find_sess("s-root-a")["groupId"], gid);
    assert_eq!(find_sess("s-hub-child")["groupId"], "");
    assert_eq!(find_sess("s-synth-grp-1")["groupId"], gid);

    // Validation errors on POST /api/groups.
    let dup_grp = send_http(
        addr,
        "POST",
        "/api/groups",
        &[auth_header, json_ct],
        Some(r#"{"projectId":"p-a","name":"sprint 1"}"#),
    )
    .await;
    assert_eq!(dup_grp.status, 409);
    assert_eq!(dup_grp.json()["code"], "duplicate_group");

    let mismatch_grp = send_http(
        addr,
        "POST",
        "/api/groups",
        &[auth_header, json_ct],
        Some(r#"{"projectId":"p-a","name":"Wrong Proj","sessionIds":["s-b"]}"#),
    )
    .await;
    assert_eq!(mismatch_grp.status, 400);
    assert_eq!(mismatch_grp.json()["code"], "session_project_mismatch");

    let too_long_name = "x".repeat(49);
    let bad_name_grp = send_http(
        addr,
        "POST",
        "/api/groups",
        &[auth_header, json_ct],
        Some(&json!({ "projectId": "p-a", "name": too_long_name }).to_string()),
    )
    .await;
    assert_eq!(bad_name_grp.status, 400);
    assert_eq!(bad_name_grp.json()["code"], "invalid_group");

    // PUT /api/groups/{id} renames even hub.db group and emits Resync + UI event.
    let rename_hub_grp = send_http(
        addr,
        "PUT",
        "/api/groups/grp-hub",
        &[auth_header, json_ct],
        Some(r#"{"name":"Renamed Hub Group"}"#),
    )
    .await;
    assert_eq!(rename_hub_grp.status, 200);
    assert_eq!(rename_hub_grp.json()["name"], "Renamed Hub Group");
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::WorkspaceMetadataChanged
    );

    // PUT /api/groups/{id}/sessions replaces membership and blocks project mismatch.
    let bad_members = send_http(
        addr,
        "PUT",
        &format!("/api/groups/{gid}/sessions"),
        &[auth_header, json_ct],
        Some(r#"{"sessionIds":["s-b"]}"#),
    )
    .await;
    assert_eq!(bad_members.status, 400);
    assert_eq!(bad_members.json()["code"], "session_project_mismatch");

    let set_members = send_http(
        addr,
        "PUT",
        &format!("/api/groups/{gid}/sessions"),
        &[auth_header, json_ct],
        Some(r#"{"sessionIds":["s-root-a"]}"#),
    )
    .await;
    assert_eq!(set_members.status, 200);
    assert_eq!(set_members.json()["group"]["id"], gid);
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::WorkspaceMetadataChanged
    );

    // PUT /api/sessions/{id}/group resolves child `s-hub-child` -> returns updated root `s-root-a` `Session`.
    let clear_via_child = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-child/group",
        &[auth_header, json_ct],
        Some(r#"{"groupId":""}"#),
    )
    .await;
    assert_eq!(clear_via_child.status, 200);
    assert_eq!(clear_via_child.json()["id"], "s-root-a");
    assert_eq!(clear_via_child.json()["groupId"], "");
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::WorkspaceMetadataChanged
    );

    let assign_synth = send_http(
        addr,
        "PUT",
        "/api/sessions/s-synth-grp-1/group",
        &[auth_header, json_ct],
        Some(&json!({ "groupId": gid }).to_string()),
    )
    .await;
    assert_eq!(assign_synth.status, 200);
    assert_eq!(assign_synth.json()["id"], "s-synth-grp-1");
    assert_eq!(assign_synth.json()["groupId"], gid);
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::WorkspaceMetadataChanged
    );

    let mismatch_assign = send_http(
        addr,
        "PUT",
        "/api/sessions/s-b/group",
        &[auth_header, json_ct],
        Some(&json!({ "groupId": gid }).to_string()),
    )
    .await;
    assert_eq!(mismatch_assign.status, 400);
    assert_eq!(mismatch_assign.json()["code"], "session_project_mismatch");

    // PUT /api/sessions/{id}/parent enforces 1-level invariant (self, under child, parent-with-children).
    let self_parent = send_http(
        addr,
        "PUT",
        "/api/sessions/s-other-a/parent",
        &[auth_header, json_ct],
        Some(r#"{"parentSessionId":"s-other-a"}"#),
    )
    .await;
    assert_eq!(self_parent.status, 400);
    assert_eq!(self_parent.json()["code"], "invalid_session_parent");

    let two_level_under_child = send_http(
        addr,
        "PUT",
        "/api/sessions/s-other-a/parent",
        &[auth_header, json_ct],
        Some(r#"{"parentSessionId":"s-hub-child"}"#),
    )
    .await;
    assert_eq!(two_level_under_child.status, 400);
    assert_eq!(
        two_level_under_child.json()["code"],
        "invalid_session_parent"
    );

    let attach_parent_with_children = send_http(
        addr,
        "PUT",
        "/api/sessions/s-root-a/parent",
        &[auth_header, json_ct],
        Some(r#"{"parentSessionId":"s-other-a"}"#),
    )
    .await;
    assert_eq!(attach_parent_with_children.status, 400);
    assert_eq!(
        attach_parent_with_children.json()["code"],
        "invalid_session_parent"
    );

    // Attaching `s-synth-a` under `s-root-a` clears its `groupId`.
    let attach_synth = send_http(
        addr,
        "PUT",
        "/api/sessions/s-synth-grp-1/parent",
        &[auth_header, json_ct],
        Some(r#"{"parentSessionId":"s-root-a"}"#),
    )
    .await;
    assert_eq!(attach_synth.status, 200);
    assert_eq!(attach_synth.json()["parentSessionId"], "s-root-a");
    assert_eq!(attach_synth.json()["groupId"], "");
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::WorkspaceMetadataChanged
    );

    // Detaching `hub.db` child `s-hub-child` shadows `hub.db` with `parentSessionId: ""`.
    let detach_hub_child = send_http(
        addr,
        "PUT",
        "/api/sessions/s-hub-child/parent",
        &[auth_header, json_ct],
        Some(r#"{"parentSessionId":""}"#),
    )
    .await;
    assert_eq!(detach_hub_child.status, 200);
    assert_eq!(detach_hub_child.json()["parentSessionId"], "");
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::WorkspaceMetadataChanged
    );

    // Detach synthetic session `s-synth-grp-1` back to root, then attach disk session `s-other-a`
    // under live synthetic session `s-synth-grp-1` and verify both PUT and GET /api/state preserve it.
    let detach_synth = send_http(
        addr,
        "PUT",
        "/api/sessions/s-synth-grp-1/parent",
        &[auth_header, json_ct],
        Some(r#"{"parentSessionId":""}"#),
    )
    .await;
    assert_eq!(detach_synth.status, 200);
    assert_eq!(detach_synth.json()["parentSessionId"], "");
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::WorkspaceMetadataChanged
    );

    let attach_disk_to_synth = send_http(
        addr,
        "PUT",
        "/api/sessions/s-other-a/parent",
        &[auth_header, json_ct],
        Some(r#"{"parentSessionId":"s-synth-grp-1"}"#),
    )
    .await;
    assert_eq!(attach_disk_to_synth.status, 200);
    assert_eq!(
        attach_disk_to_synth.json()["parentSessionId"],
        "s-synth-grp-1"
    );
    assert_eq!(attach_disk_to_synth.json()["groupId"], "");
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::WorkspaceMetadataChanged
    );

    let state_disk_under_synth = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    let other_under_synth = state_disk_under_synth["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "s-other-a")
        .unwrap();
    assert_eq!(other_under_synth["parentSessionId"], "s-synth-grp-1");
    assert_eq!(other_under_synth["groupId"], "");

    // DELETE /api/groups/{id} deletes `grp-hub` (from hub.db) and clears member `s-other-a`.
    let del_hub_grp = send_http(addr, "DELETE", "/api/groups/grp-hub", &[auth_header], None).await;
    assert_eq!(del_hub_grp.status, 200);
    assert_eq!(del_hub_grp.json()["ok"], true);
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::WorkspaceMetadataChanged
    );

    let final_state = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    assert_eq!(
        final_state["groups"],
        json!([{ "id": gid, "projectId": "p-a", "name": "Sprint 1" }])
    );
    let final_other = final_state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "s-other-a")
        .unwrap();
    assert_eq!(final_other["groupId"], "");

    // Original hub.db remained completely untouched on disk.
    assert_eq!(std::fs::read(&paths.hub_db).unwrap(), hub_bytes_before);
    assert_eq!(
        std::fs::metadata(&paths.hub_db)
            .unwrap()
            .modified()
            .unwrap(),
        hub_mtime_before
    );

    drop(ws);
    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn create_session_supports_subconversation_group_and_branching_with_state_db_snapshots() {
    let temp = TempDir::new("create-session-branch");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_a = temp.path().join("repos").join("ProjA");
    let proj_b = temp.path().join("repos").join("ProjB");
    std::fs::create_dir_all(&proj_a).unwrap();
    std::fs::create_dir_all(&proj_b).unwrap();

    {
        let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
        hub_store
            .set_kv(
                "project",
                "p-a",
                &json!({
                    "id": "p-a",
                    "name": "ProjA",
                    "path": proj_a.display().to_string(),
                    "nodeId": "n1",
                    "source": "local"
                })
                .to_string(),
            )
            .unwrap();
        hub_store
            .set_kv(
                "project",
                "p-b",
                &json!({
                    "id": "p-b",
                    "name": "ProjB",
                    "path": proj_b.display().to_string(),
                    "nodeId": "n1",
                    "source": "local"
                })
                .to_string(),
            )
            .unwrap();
        hub_store
            .set_kv(
                "session_group_def",
                "grp-a",
                &json!({
                    "id": "grp-a",
                    "projectId": "p-a",
                    "name": "Feature A"
                })
                .to_string(),
            )
            .unwrap();
        hub_store
            .set_kv(
                "session",
                "s-hub-root",
                &json!({
                    "id": "s-hub-root",
                    "agentType": "opencode",
                    "workspacePath": proj_a.display().to_string(),
                    "projectName": "ProjA",
                    "title": "Hub Root",
                    "updatedAt": 1_796_815_800
                })
                .to_string(),
            )
            .unwrap();
        hub_store
            .set_kv(
                "session",
                "s-hub-child",
                &json!({
                    "id": "s-hub-child",
                    "agentType": "opencode",
                    "workspacePath": proj_a.display().to_string(),
                    "projectName": "ProjA",
                    "title": "Hub Child",
                    "parentSessionId": "s-hub-root",
                    "updatedAt": 1_796_815_850
                })
                .to_string(),
            )
            .unwrap();
        hub_store
            .set_kv(
                "session_parent",
                "s-hub-child",
                r#"{"parentSessionId":"s-hub-root"}"#,
            )
            .unwrap();
        hub_store
            .set_kv(
                "message",
                "s-hub-child:1",
                &json!({
                    "id": "s-hub-child:1",
                    "sessionId": "s-hub-child",
                    "stepIndex": 1,
                    "role": "user",
                    "agentType": "opencode",
                    "content": "Phân tích module cũ tiếng Việt",
                    "createdAt": 1_796_815_851
                })
                .to_string(),
            )
            .unwrap();
        hub_store
            .set_kv(
                "message",
                "s-hub-child:2",
                &json!({
                    "id": "s-hub-child:2",
                    "sessionId": "s-hub-child",
                    "stepIndex": 2,
                    "role": "assistant",
                    "agentType": "opencode",
                    "content": "Tin nhắn bước 2 không nằm trong nhánh bước 1",
                    "toolName": "edit_file",
                    "toolArgs": "{\"Path\":\"src/main.rs\"}",
                    "createdAt": 1_796_815_852
                })
                .to_string(),
            )
            .unwrap();
    }

    let hub_bytes_before = std::fs::read(&paths.hub_db).unwrap();
    let hub_mtime_before = std::fs::metadata(&paths.hub_db)
        .unwrap()
        .modified()
        .unwrap();

    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let (acp, recorded_prompts) = make_recording_acp("s-br", "Branch reply");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("br-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths.clone(),
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer br-pin");
    let json_ct = ("Content-Type", "application/json");
    let ui_rx = handle.subscribe_ui_events();

    let mut ws = RawWsClient::connect(addr, "/ws?token=br-pin")
        .await
        .expect("ws handshake should succeed");
    let _hello = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .expect("timed out waiting for hello");

    // 1. Validation rejections on POST /api/sessions
    let missing_step = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(r#"{"branchFromSessionId":"s-hub-child","prompt":"Branch without step"}"#),
    )
    .await;
    assert_eq!(missing_step.status, 400);
    assert_eq!(missing_step.json()["code"], "invalid_branch");

    let unsupported_agent = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_a.display().to_string(),
                "prompt": "Try bogus",
                "agentType": "bogus"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(unsupported_agent.status, 400);
    assert_eq!(unsupported_agent.json()["code"], "unsupported_agent");

    let empty_snapshot = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "branchFromSessionId": "s-hub-child",
                "branchFromStepIndex": 0,
                "prompt": "No messages at step 0"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(empty_snapshot.status, 400);
    assert_eq!(empty_snapshot.json()["code"], "empty_branch_snapshot");

    let wrong_ws_branch = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_b.display().to_string(),
                "branchFromSessionId": "s-hub-child",
                "branchFromStepIndex": 1,
                "prompt": "Mismatched workspace"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(wrong_ws_branch.status, 400);
    assert_eq!(wrong_ws_branch.json()["code"], "invalid_project");

    let mismatch_group = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_b.display().to_string(),
                "groupId": "grp-a",
                "prompt": "Wrong workspace for group"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(mismatch_group.status, 400);
    assert_eq!(mismatch_group.json()["code"], "session_project_mismatch");

    let missing_branch_src = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(r#"{"branchFromSessionId":"s-missing","branchFromStepIndex":1,"prompt":"Branch"}"#),
    )
    .await;
    assert_eq!(missing_branch_src.status, 404);
    assert_eq!(missing_branch_src.json()["code"], "session_not_found");

    let missing_parent = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_a.display().to_string(),
                "parentSessionId": "s-missing",
                "prompt": "Sub"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(missing_parent.status, 404);
    assert_eq!(missing_parent.json()["code"], "session_not_found");

    let missing_group = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_a.display().to_string(),
                "groupId": "grp_missing",
                "prompt": "Grouped"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(missing_group.status, 404);
    assert_eq!(missing_group.json()["code"], "group_not_found");

    let branch_unsupported_agent = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            r#"{"branchFromSessionId":"s-hub-child","branchFromStepIndex":1,"agentType":"opencode","prompt":"Branch"}"#,
        ),
    )
    .await;
    assert_eq!(branch_unsupported_agent.status, 400);
    assert_eq!(branch_unsupported_agent.json()["code"], "unsupported_agent");

    // 2. Valid branch from `s-hub-child` (whose root is `s-hub-root`) at step 1
    let clean_prompt = "Thử hướng tiếp cận mới";
    let branch_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "branchFromSessionId": "s-hub-child",
                "branchFromStepIndex": 1,
                "prompt": clean_prompt
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(branch_resp.status, 202);
    assert_eq!(branch_resp.json()["accepted"], true);

    let mut saw_resync = false;
    let mut saw_session_created = false;
    let mut saw_turn_completed = false;
    while !(saw_resync && saw_session_created && saw_turn_completed) {
        let frame = read_ws_until(&mut ws, |_| true).await;
        match frame["type"].as_str() {
            Some("resync") => saw_resync = true,
            Some("acpEvent") if frame["event"]["kind"] == "sessionCreated" => {
                assert_eq!(frame["event"]["data"]["sessionId"], "s-br-1");
                assert_eq!(frame["event"]["data"]["prompt"], clean_prompt);
                assert!(
                    !frame["event"]["data"]["prompt"]
                        .as_str()
                        .unwrap()
                        .contains("[AGENT_MANAGER_HANDOFF_START]")
                );
                saw_session_created = true;
            }
            Some("acpEvent")
                if frame["event"]["kind"] == "turnCompleted"
                    && frame["event"]["data"]["sessionId"] == "s-br-1" =>
            {
                saw_turn_completed = true;
            }
            _ => {}
        }
    }
    recv_ui_until(&ui_rx, |ev| {
        matches!(ev, ServerUiEvent::WorkspaceMetadataChanged)
    });

    // Fake ACP subprocess received handoff context in dispatched_prompt.
    {
        let prompts = recorded_prompts.lock().unwrap();
        let (sid, sent_prompt) = prompts
            .iter()
            .find(|(sid, _)| sid == "s-br-1")
            .expect("recorded ACP prompt for s-br-1");
        assert_eq!(sid, "s-br-1");
        assert!(sent_prompt.contains("[AGENT_MANAGER_HANDOFF_START]"));
        assert!(sent_prompt.contains("[AGENT_MANAGER_HANDOFF_END]"));
        assert!(sent_prompt.contains("Phân tích module cũ tiếng Việt"));
        assert!(!sent_prompt.contains("Tin nhắn bước 2 không nằm trong nhánh bước 1"));
        assert!(sent_prompt.contains(clean_prompt));
    }

    // GET /api/state shows s-br-1 with parentSessionId = s-hub-root and branchOrigin.
    let state_after_branch = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    let branch_sess = state_after_branch["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "s-br-1")
        .expect("s-br-1 should be present in /api/state");
    assert_eq!(branch_sess["parentSessionId"], "s-hub-root");
    assert_eq!(branch_sess["groupId"], "");
    assert_eq!(
        branch_sess["branchOrigin"]["sourceSessionId"],
        "s-hub-child"
    );
    assert_eq!(branch_sess["branchOrigin"]["sourceStepIndex"], 1);
    assert_eq!(branch_sess["branchOrigin"]["snapshotCount"], 1);

    // GET /api/sessions/s-br-1/messages immediately returns state.db branch snapshots without transcript.jsonl.
    let branch_msgs_resp = send_http(
        addr,
        "GET",
        "/api/sessions/s-br-1/messages",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(branch_msgs_resp.status, 200);
    let branch_msgs_json = branch_msgs_resp.json();
    assert_eq!(branch_msgs_json["session"]["id"], "s-br-1");
    let msgs_arr = branch_msgs_json["messages"].as_array().unwrap();
    assert_eq!(msgs_arr.len(), 1);
    assert_eq!(msgs_arr[0]["isBranchContext"], true);
    assert_eq!(msgs_arr[0]["stepIndex"], -1);
    assert_eq!(msgs_arr[0]["content"], "Phân tích module cũ tiếng Việt");

    // 3. POST /api/sessions with parentSessionId pointing to a child auto-resolves to root `s-hub-root`.
    let sub_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_a.display().to_string(),
                "parentSessionId": "s-hub-child",
                "prompt": "Subconversation prompt"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(sub_resp.status, 202);
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    let _ = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent"
            && v["event"]["kind"] == "turnCompleted"
            && v["event"]["data"]["sessionId"] == "s-br-2"
    })
    .await;
    recv_ui_until(&ui_rx, |ev| {
        matches!(ev, ServerUiEvent::WorkspaceMetadataChanged)
    });

    // 4. POST /api/sessions with groupId attaches new session to `grp-a`.
    let grp_sess_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_a.display().to_string(),
                "groupId": "grp-a",
                "prompt": "Grouped session prompt"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(grp_sess_resp.status, 202);
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    let _ = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent"
            && v["event"]["kind"] == "turnCompleted"
            && v["event"]["data"]["sessionId"] == "s-br-3"
    })
    .await;
    recv_ui_until(&ui_rx, |ev| {
        matches!(ev, ServerUiEvent::WorkspaceMetadataChanged)
    });

    let final_state = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    let final_sessions = final_state["sessions"].as_array().unwrap();
    let sub_sess = final_sessions.iter().find(|s| s["id"] == "s-br-2").unwrap();
    assert_eq!(sub_sess["parentSessionId"], "s-hub-root");
    assert_eq!(sub_sess["groupId"], "");

    let grouped_sess = final_sessions.iter().find(|s| s["id"] == "s-br-3").unwrap();
    assert_eq!(grouped_sess["groupId"], "grp-a");
    assert_eq!(grouped_sess["parentSessionId"], "");

    // 5. Branching from synthetic branch session `s-br-1` at negative inherited step `-1`
    //    resolves root to `s-hub-root`, preserves inherited snapshot, and avoids nested markers.
    let rebranch_prompt = "Nhánh cấp 2 từ synthetic snapshot";
    let rebranch_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "branchFromSessionId": "s-br-1",
                "branchFromStepIndex": -1,
                "prompt": rebranch_prompt
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(rebranch_resp.status, 202);
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    let _ = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent"
            && v["event"]["kind"] == "turnCompleted"
            && v["event"]["data"]["sessionId"] == "s-br-4"
    })
    .await;
    recv_ui_until(&ui_rx, |ev| {
        matches!(ev, ServerUiEvent::WorkspaceMetadataChanged)
    });

    let rebranch_state = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    let rebranch_sess = rebranch_state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "s-br-4")
        .unwrap();
    assert_eq!(rebranch_sess["parentSessionId"], "s-hub-root");
    assert_eq!(rebranch_sess["branchOrigin"]["sourceSessionId"], "s-br-1");
    assert_eq!(rebranch_sess["branchOrigin"]["sourceStepIndex"], -1);
    assert_eq!(rebranch_sess["branchOrigin"]["snapshotCount"], 1);

    let rebranch_msgs = send_http(
        addr,
        "GET",
        "/api/sessions/s-br-4/messages",
        &[auth_header],
        None,
    )
    .await
    .json();
    assert_eq!(rebranch_msgs["messages"].as_array().unwrap().len(), 1);
    assert_eq!(rebranch_msgs["messages"][0]["isBranchContext"], true);
    assert_eq!(
        rebranch_msgs["messages"][0]["content"],
        "Phân tích module cũ tiếng Việt"
    );

    // Original hub.db remained completely untouched on disk.
    assert_eq!(std::fs::read(&paths.hub_db).unwrap(), hub_bytes_before);
    assert_eq!(
        std::fs::metadata(&paths.hub_db)
            .unwrap()
            .modified()
            .unwrap(),
        hub_mtime_before
    );

    drop(ws);
    handle.shutdown();
    acp.shutdown();
}

static LS_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct LsEnvGuard {
    prev_addr: Option<std::ffi::OsString>,
    prev_csrf: Option<std::ffi::OsString>,
}

impl LsEnvGuard {
    fn set(addr: &str, csrf: &str) -> Self {
        let prev_addr = std::env::var_os("ANTIGRAVITY_LS_ADDRESS");
        let prev_csrf = std::env::var_os("ANTIGRAVITY_CSRF_TOKEN");
        // SAFETY: callers hold `LS_ENV_LOCK` across the entire test, serializing process env access.
        unsafe {
            std::env::set_var("ANTIGRAVITY_LS_ADDRESS", addr);
            std::env::set_var("ANTIGRAVITY_CSRF_TOKEN", csrf);
        }
        agent_desk_core::antigravity_ls::invalidate_ls_discovery_cache();
        Self {
            prev_addr,
            prev_csrf,
        }
    }
}

impl Drop for LsEnvGuard {
    fn drop(&mut self) {
        // SAFETY: callers hold `LS_ENV_LOCK` for the guard's lifetime.
        unsafe {
            match &self.prev_addr {
                Some(v) => std::env::set_var("ANTIGRAVITY_LS_ADDRESS", v),
                None => std::env::remove_var("ANTIGRAVITY_LS_ADDRESS"),
            }
            match &self.prev_csrf {
                Some(v) => std::env::set_var("ANTIGRAVITY_CSRF_TOKEN", v),
                None => std::env::remove_var("ANTIGRAVITY_CSRF_TOKEN"),
            }
        }
        agent_desk_core::antigravity_ls::invalidate_ls_discovery_cache();
    }
}

fn seed_antigravity_summaries_db(db_path: &Path, inserts_sql: &str) {
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let full_sql = format!(
        "CREATE TABLE IF NOT EXISTS conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT,
            workspace_uris TEXT,
            status TEXT,
            project_id TEXT,
            parent_conversation_id TEXT,
            nesting_depth INTEGER,
            not_fully_idle INTEGER,
            killed INTEGER,
            last_modified_time
        );\n{inserts_sql}"
    );
    let mut child = Command::new("sqlite3")
        .arg(db_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("sqlite3 should spawn");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(full_sql.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "sqlite3 failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn write_brain_transcript(paths: &WorkspacePaths, conversation_id: &str, lines: &[String]) {
    let dir = paths
        .antigravity_brain_dir
        .join(conversation_id)
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&dir).unwrap();
    let mut body = lines.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    std::fs::write(dir.join("transcript.jsonl"), body).unwrap();
}

async fn spawn_mock_ls_server(
    expected_csrf: &str,
) -> (
    SocketAddr,
    Arc<Mutex<Vec<(String, String)>>>,
    tokio::task::JoinHandle<()>,
) {
    let calls: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_ref = Arc::clone(&calls);
    let expected = expected_csrf.to_string();

    let router = Router::new().route(
        "/exa.language_server_pb.LanguageServerService/{method}",
        post(
            move |axum::extract::Path(method): axum::extract::Path<String>,
                  headers: HeaderMap,
                  body: Bytes| {
                let calls_ref = Arc::clone(&calls_ref);
                let expected = expected.clone();
                async move {
                    let got_csrf = headers
                        .get("x-codeium-csrf-token")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if got_csrf != expected {
                        return (
                            StatusCode::FORBIDDEN,
                            axum::Json(json!({"error":"bad csrf"})),
                        );
                    }
                    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let cascade_id = parsed
                        .get("cascadeId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    calls_ref.lock().unwrap().push((method, cascade_id));
                    (StatusCode::OK, axum::Json(json!({"cancelledByMock": true})))
                }
            },
        ),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (addr, calls, task)
}

#[tokio::test]
async fn subagent_state_and_messages_api_enforces_auth_ownership_and_pagination() {
    let _env_lock = LS_ENV_LOCK.lock().await;
    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let _ls_guard = LsEnvGuard::set(&format!("127.0.0.1:{closed_port}"), "unused-csrf");

    let temp = TempDir::new("subagent-state-messages");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_dir = temp.path().join("repos").join("DemoSub");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let ws_uris = serde_json::to_string(&vec![format!("file://{}", proj_dir.display())]).unwrap();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;

    let sub_active_uuid = "11111111-2222-3333-4444-555555555501";
    let sub_other_uuid = "11111111-2222-3333-4444-555555555502";

    let mut sql = format!(
        "INSERT INTO conversation_summaries VALUES ('root-a', 'Root A', '{ws_uris}', 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 1, 0, {});\n\
         INSERT INTO conversation_summaries VALUES ('root-b', 'Root B', '{ws_uris}', 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 0, 0, {});\n\
         INSERT INTO conversation_summaries VALUES ('{sub_active_uuid}', 'Fallback Title', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'root-a', 1, 0, 0, {});\n\
         INSERT INTO conversation_summaries VALUES ('{sub_other_uuid}', 'Other Sub', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'root-b', 1, 0, 0, {});\n",
        now_ms - 1_000,
        now_ms - 2_000,
        now_ms - 500,
        now_ms - 600,
    );
    for idx in 1..=11 {
        let sub_id = format!("sub-idle-{idx:02}");
        sql.push_str(&format!(
            "INSERT INTO conversation_summaries VALUES ('{sub_id}', 'Idle Sub {idx:02}', '[]', 'CASCADE_RUN_STATUS_IDLE', 'p1', 'root-a', 1, 0, 0, {});\n",
            now_ms - 10_000 + (idx as i64 * 100)
        ));
    }
    seed_antigravity_summaries_db(&paths.antigravity_summaries_db, &sql);

    write_brain_transcript(
        &paths,
        "root-a",
        &[
            json!({
                "step_index": 1,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "tool_calls": [{
                    "name": "invoke_subagent",
                    "args": { "Role": "Code Auditor", "TypeName": "research", "Prompt": "Check auth" }
                }]
            })
            .to_string(),
            json!({
                "step_index": 2,
                "source": "SYSTEM",
                "type": "GENERIC",
                "content": format!("Spawned subagent conversationId: {sub_active_uuid}")
            })
            .to_string(),
        ],
    );

    write_brain_transcript(
        &paths,
        sub_active_uuid,
        &[
            json!({
                "step_index": 1,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "content": "<SYSTEM_MESSAGE>timestamp=2026-12-15 content=Check auth flow carefully</SYSTEM_MESSAGE>"
            })
            .to_string(),
            json!({
                "step_index": 2,
                "source": "USER_EXPLICIT",
                "type": "USER_INPUT",
                "content": "<USER_REQUEST>Start audit</USER_REQUEST>"
            })
            .to_string(),
            json!({
                "step_index": 3,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "content": "Inspecting routes"
            })
            .to_string(),
            json!({
                "step_index": 4,
                "source": "MODEL",
                "type": "PLANNER_RESPONSE",
                "content": "Audit step 4 complete"
            })
            .to_string(),
        ],
    );

    let db_bytes_before = std::fs::read(&paths.antigravity_summaries_db).unwrap();
    let db_mtime_before = std::fs::metadata(&paths.antigravity_summaries_db)
        .unwrap()
        .modified()
        .unwrap();

    let store =
        Arc::new(SettingsStore::open(temp.path().join(".agent-desk").join("state.db")).unwrap());
    let acp = make_fake_acp("s-sub-api", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("sub-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths.clone(),
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer sub-pin");

    // 1. GET /api/state returns sessions[].subagents (1 active + 10 idle cap) & waitingSubagents.
    let state_resp = send_http(addr, "GET", "/api/state", &[auth_header], None).await;
    assert_eq!(state_resp.status, 200);
    let state_json = state_resp.json();
    let root_a = state_json["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "root-a")
        .expect("root-a in /api/state");
    assert_eq!(root_a["status"], "running");
    assert_eq!(root_a["waitingSubagents"], true);
    let subagents = root_a["subagents"].as_array().unwrap();
    assert_eq!(subagents.len(), 11);
    assert_eq!(subagents[0]["id"], sub_active_uuid);
    assert_eq!(subagents[0]["name"], "Code Auditor");
    assert_eq!(subagents[0]["role"], "research");
    assert_eq!(subagents[0]["status"], "running");

    // 2. Auth enforcement on subagent messages endpoint.
    let unauth = send_http(
        addr,
        "GET",
        &format!("/api/sessions/root-a/subagents/{sub_active_uuid}/messages"),
        &[],
        None,
    )
    .await;
    assert_eq!(unauth.status, 401);

    // 3. Ownership & path traversal checks -> 404.
    for bad_sub in ["..%2Fsecret", ".", sub_other_uuid] {
        let bad_resp = send_http(
            addr,
            "GET",
            &format!("/api/sessions/root-a/subagents/{bad_sub}/messages"),
            &[auth_header],
            None,
        )
        .await;
        assert_eq!(bad_resp.status, 404, "expected 404 for {bad_sub}");
        assert_eq!(bad_resp.json()["code"], "subagent_not_found");
    }

    let missing_parent = send_http(
        addr,
        "GET",
        &format!("/api/sessions/missing-parent/subagents/{sub_active_uuid}/messages"),
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(missing_parent.status, 404);
    assert_eq!(missing_parent.json()["code"], "session_not_found");

    // 4. Pagination & role="system" task message.
    let page1 = send_http(
        addr,
        "GET",
        &format!("/api/sessions/root-a/subagents/{sub_active_uuid}/messages?limit=2"),
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(page1.status, 200);
    let p1 = page1.json();
    assert_eq!(p1["parentSession"]["id"], "root-a");
    assert_eq!(p1["subagent"]["id"], sub_active_uuid);
    assert_eq!(p1["subagent"]["name"], "Code Auditor");
    assert_eq!(p1["hasMore"], true);
    assert_eq!(p1["nextBeforeStep"], 3);
    let m1 = p1["messages"].as_array().unwrap();
    assert_eq!(m1.len(), 2);
    assert_eq!(m1[0]["stepIndex"], 3);
    assert_eq!(m1[1]["stepIndex"], 4);

    let page2 = send_http(
        addr,
        "GET",
        &format!("/api/sessions/root-a/subagents/{sub_active_uuid}/messages?limit=2&beforeStep=3"),
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(page2.status, 200);
    let p2 = page2.json();
    assert_eq!(p2["hasMore"], false);
    assert_eq!(p2["nextBeforeStep"], 1);
    let m2 = p2["messages"].as_array().unwrap();
    assert_eq!(m2.len(), 2);
    assert_eq!(m2[0]["role"], "system");
    assert!(
        m2[0]["content"]
            .as_str()
            .unwrap()
            .contains("Check auth flow carefully")
    );
    assert_eq!(m2[1]["role"], "user");

    // 5. Fallback lineage works even for idle subagent outside top-10 cap (sub-idle-01),
    //    and reflects live stopped overlay when stopped!
    let outside_cap = send_http(
        addr,
        "GET",
        "/api/sessions/root-a/subagents/sub-idle-01/messages",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(outside_cap.status, 200);
    assert_eq!(outside_cap.json()["subagent"]["id"], "sub-idle-01");
    assert_eq!(outside_cap.json()["messages"], json!([]));

    let stop_outside = send_http(
        addr,
        "POST",
        "/api/sessions/root-a/subagents/sub-idle-01/stop",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(stop_outside.status, 200);
    let outside_after_stop = send_http(
        addr,
        "GET",
        "/api/sessions/root-a/subagents/sub-idle-01/messages",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(outside_after_stop.status, 200);
    assert_eq!(outside_after_stop.json()["subagent"]["status"], "idle");
    assert_eq!(
        outside_after_stop.json()["subagent"]["summary"],
        "Stopped by user"
    );

    // Verify conversation_summaries.db remained strictly read-only.
    assert_eq!(
        std::fs::read(&paths.antigravity_summaries_db).unwrap(),
        db_bytes_before
    );
    assert_eq!(
        std::fs::metadata(&paths.antigravity_summaries_db)
            .unwrap()
            .modified()
            .unwrap(),
        db_mtime_before
    );

    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn stop_subagent_api_denies_hook_permission_demotes_parent_and_clears_409_conflict() {
    let _env_lock = LS_ENV_LOCK.lock().await;
    // Bind and immediately drop a loopback listener so LS calls fail fast deterministically
    // without touching any host Antigravity process.
    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let _ls_guard = LsEnvGuard::set(&format!("127.0.0.1:{closed_port}"), "unused-csrf");

    let temp = TempDir::new("stop-subagent-api");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_a = temp.path().join("repos").join("ProjA");
    let proj_b = temp.path().join("repos").join("ProjB");
    std::fs::create_dir_all(&proj_a).unwrap();
    std::fs::create_dir_all(&proj_b).unwrap();
    let ws_a = serde_json::to_string(&vec![format!("file://{}", proj_a.display())]).unwrap();

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;

    let sql = format!(
        "INSERT INTO conversation_summaries VALUES ('parent-idle-wait', 'Parent Idle Wait', '{ws_a}', 'CASCADE_RUN_STATUS_IDLE', 'p-a', '', 0, 1, 0, {now_ms});\n\
         INSERT INTO conversation_summaries VALUES ('sub-hook-wait', 'Sub Hook Wait', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p-a', 'parent-idle-wait', 1, 0, 0, {now_ms});\n\
         INSERT INTO conversation_summaries VALUES ('parent-raw-run', 'Parent Raw Run', '{ws_a}', 'CASCADE_RUN_STATUS_RUNNING', 'p-a', '', 0, 0, 0, {});\n\
         INSERT INTO conversation_summaries VALUES ('sub-under-raw', 'Sub Under Raw', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p-a', 'parent-raw-run', 1, 0, 0, {});\n",
        now_ms - 100,
        now_ms - 50,
    );
    seed_antigravity_summaries_db(&paths.antigravity_summaries_db, &sql);

    let store =
        Arc::new(SettingsStore::open(temp.path().join(".agent-desk").join("state.db")).unwrap());
    let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
    hub_store
        .set_kv(
            "project",
            "p-b",
            &json!({ "id": "p-b", "name": "ProjB", "path": proj_b.display().to_string() })
                .to_string(),
        )
        .unwrap();
    drop(hub_store);

    let acp = make_fake_acp("s-stop-sub", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("stop-sub-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths.clone(),
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer stop-sub-pin");
    let json_ct = ("Content-Type", "application/json");
    let ui_rx = handle.subscribe_ui_events();

    let mut ws = RawWsClient::connect(addr, "/ws?token=stop-sub-pin")
        .await
        .expect("ws connect");
    let _hello = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .unwrap();

    // Enable remoteIntercept and queue PreToolUse hook permission for sub-hook-wait.
    assert_eq!(
        send_http(
            addr,
            "POST",
            "/api/settings/remote-intercept",
            &[auth_header, json_ct],
            Some(r#"{"enabled":true}"#),
        )
        .await
        .status,
        200
    );
    let _ = read_ws_until(&mut ws, |v| v["type"] == "remoteInterceptChanged").await;

    let hook_payload = json!({
        "conversationId": "sub-hook-wait",
        "workspacePaths": [proj_a.display().to_string()],
        "hookEventName": "PreToolUse",
        "toolCall": {
            "name": "run_command",
            "args": { "BypassSandbox": true, "CommandLine": "rm -rf build" }
        }
    })
    .to_string();
    let hook_task = tokio::spawn(async move {
        send_http(
            addr,
            "POST",
            "/hook/PreToolUse",
            &[json_ct],
            Some(&hook_payload),
        )
        .await
    });

    let perm_ws = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent" && v["event"]["kind"] == "permissionRequested"
    })
    .await;
    assert_eq!(perm_ws["event"]["data"]["sessionId"], "sub-hook-wait");
    assert_eq!(
        perm_ws["event"]["data"]["parentSessionId"],
        "parent-idle-wait"
    );
    assert!(matches!(
        ui_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        ServerUiEvent::HookPermissionRequested(_)
    ));

    // Parent must reject PUT /project and DELETE with 409 session_active while child waits.
    let active_move = send_http(
        addr,
        "PUT",
        "/api/sessions/parent-idle-wait/project",
        &[auth_header, json_ct],
        Some(r#"{"projectId":"p-b"}"#),
    )
    .await;
    assert_eq!(active_move.status, 409);
    assert_eq!(active_move.json()["code"], "session_active");

    let active_del = send_http(
        addr,
        "DELETE",
        "/api/sessions/parent-idle-wait",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(active_del.status, 409);
    assert_eq!(active_del.json()["code"], "session_active");

    // Cross-owner or traversal stop returns 404 subagent_not_found.
    let wrong_stop = send_http(
        addr,
        "POST",
        "/api/sessions/parent-idle-wait/subagents/sub-under-raw/stop",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(wrong_stop.status, 404);
    assert_eq!(wrong_stop.json()["code"], "subagent_not_found");

    // Stop sub-hook-wait -> 200 OK even when LS is offline, denies hook, emits Resync, demotes parent.
    let stop_resp = send_http(
        addr,
        "POST",
        "/api/sessions/parent-idle-wait/subagents/sub-hook-wait/stop",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(stop_resp.status, 200);
    let stop_json = stop_resp.json();
    assert_eq!(stop_json["ok"], true);
    assert_eq!(stop_json["subagentId"], "sub-hook-wait");
    assert_eq!(stop_json["lsCancelled"], false);
    assert!(stop_json["warning"].as_str().is_some());

    let hook_resp = tokio::time::timeout(Duration::from_secs(2), hook_task)
        .await
        .expect("hook should return after subagent stop")
        .unwrap();
    assert_eq!(hook_resp.status, 200);
    assert_eq!(hook_resp.json()["decision"], "deny");
    assert_eq!(hook_resp.json()["reason"], "Stopped by user");

    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;

    let state_after = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    let demoted_parent = state_after["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "parent-idle-wait")
        .unwrap();
    assert_eq!(demoted_parent["status"], "idle");
    assert_ne!(demoted_parent["waitingSubagents"], true);
    assert_eq!(demoted_parent["subagents"][0]["status"], "idle");
    assert_eq!(demoted_parent["subagents"][0]["summary"], "Stopped by user");

    // Immediately deleting parent-idle-wait succeeds 200 OK (no 409 session_active!).
    let del_ok = send_http(
        addr,
        "DELETE",
        "/api/sessions/parent-idle-wait",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(del_ok.status, 200, "body={}", del_ok.body);
    assert_eq!(del_ok.json()["ok"], true);

    // Stopping sub-under-raw keeps parent-raw-run in Running because parent itself is CASCADE_RUN_STATUS_RUNNING.
    let stop_raw_sub = send_http(
        addr,
        "POST",
        "/api/sessions/parent-raw-run/subagents/sub-under-raw/stop",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(stop_raw_sub.status, 200);
    let state_raw = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    let parent_raw = state_raw["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "parent-raw-run")
        .unwrap();
    assert_eq!(parent_raw["status"], "running");
    assert_ne!(parent_raw["waitingSubagents"], true);

    drop(ws);
    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn stop_parent_session_api_cancels_child_hooks_and_subagents_without_ls_cancelling_parent() {
    let _env_lock = LS_ENV_LOCK.lock().await;
    let (ls_addr, ls_calls, ls_task) = spawn_mock_ls_server("mock-ls-csrf").await;
    let _ls_guard = LsEnvGuard::set(&ls_addr.to_string(), "mock-ls-csrf");

    let temp = TempDir::new("stop-parent-session");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_dir = temp.path().join("repos").join("ProjStop");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let ws_uri = serde_json::to_string(&vec![format!("file://{}", proj_dir.display())]).unwrap();

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let sql = format!(
        "INSERT INTO conversation_summaries VALUES ('parent-stop', 'Parent Stop', '{ws_uri}', 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 1, 0, {now_ms});\n\
         INSERT INTO conversation_summaries VALUES ('sub-active-1', 'Sub Active 1', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'parent-stop', 1, 0, 0, {now_ms});\n\
         INSERT INTO conversation_summaries VALUES ('sub-idle-2', 'Sub Idle 2', '[]', 'CASCADE_RUN_STATUS_IDLE', 'p1', 'parent-stop', 1, 0, 0, {});\n",
        now_ms - 1_000,
    );
    seed_antigravity_summaries_db(&paths.antigravity_summaries_db, &sql);

    let store =
        Arc::new(SettingsStore::open(temp.path().join(".agent-desk").join("state.db")).unwrap());
    let acp = make_fake_acp("parent-stop", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("stop-parent-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer stop-parent-pin");
    let json_ct = ("Content-Type", "application/json");

    let mut ws = RawWsClient::connect(addr, "/ws?token=stop-parent-pin")
        .await
        .expect("ws connect");
    let _hello = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .unwrap();

    assert_eq!(
        send_http(
            addr,
            "POST",
            "/api/settings/remote-intercept",
            &[auth_header, json_ct],
            Some(r#"{"enabled":true}"#),
        )
        .await
        .status,
        200
    );
    let _ = read_ws_until(&mut ws, |v| v["type"] == "remoteInterceptChanged").await;

    // Queue pending hook permission on child `sub-active-1`.
    let hook_payload = json!({
        "conversationId": "sub-active-1",
        "workspacePaths": [proj_dir.display().to_string()],
        "hookEventName": "PreToolUse",
        "toolCall": {
            "name": "run_command",
            "args": { "BypassSandbox": true, "CommandLine": "npm test" }
        }
    })
    .to_string();
    let hook_task = tokio::spawn(async move {
        send_http(
            addr,
            "POST",
            "/hook/PreToolUse",
            &[json_ct],
            Some(&hook_payload),
        )
        .await
    });
    let _perm_ws = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent" && v["event"]["kind"] == "permissionRequested"
    })
    .await;

    // Stop parent session -> denies child hook, cancels active child via LS, NEVER LS-cancels `parent-stop`.
    let stop_resp = send_http(
        addr,
        "POST",
        "/api/sessions/parent-stop/stop",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(stop_resp.status, 200);
    assert_eq!(stop_resp.json()["ok"], true);

    let hook_resp = tokio::time::timeout(Duration::from_secs(2), hook_task)
        .await
        .expect("child hook should return denied")
        .unwrap();
    assert_eq!(hook_resp.json()["decision"], "deny");
    assert_eq!(hook_resp.json()["reason"], "Stopped by user");

    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;

    let recorded_ls_calls = ls_calls.lock().unwrap().clone();
    let cancelled_ids: Vec<&str> = recorded_ls_calls
        .iter()
        .map(|(_, id)| id.as_str())
        .collect();
    assert!(
        cancelled_ids.contains(&"sub-active-1"),
        "expected sub-active-1 to be LS-cancelled, got {recorded_ls_calls:?}"
    );
    assert!(
        !cancelled_ids.contains(&"parent-stop"),
        "parent-stop MUST NOT be LS-cancelled, got {recorded_ls_calls:?}"
    );
    assert!(
        !cancelled_ids.contains(&"sub-idle-2"),
        "already-idle subagent should not be LS-cancelled, got {recorded_ls_calls:?}"
    );

    let state_after = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    let parent = state_after["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "parent-stop")
        .unwrap();
    assert_eq!(parent["status"], "idle");
    assert_ne!(parent["waitingSubagents"], true);

    ls_task.abort();
    drop(ws);
    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn pre_tool_use_subagent_hook_inherits_parent_auto_approve_checks_deleted_and_deep_links_push()
 {
    let _env_lock = LS_ENV_LOCK.lock().await;
    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let _ls_guard = LsEnvGuard::set(&format!("127.0.0.1:{closed_port}"), "unused-csrf");

    let temp = TempDir::new("subagent-hook-routing");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_dir = temp.path().join("repos").join("ProjHook");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let ws_uri = serde_json::to_string(&vec![format!("file://{}", proj_dir.display())]).unwrap();

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let sql = format!(
        "INSERT INTO conversation_summaries VALUES ('parent-acp', 'Parent ACP', '{ws_uri}', 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 1, 0, {now_ms});\n\
         INSERT INTO conversation_summaries VALUES ('sub-hook-1', 'Hook Worker', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'parent-acp', 1, 0, 0, {now_ms});\n\
         INSERT INTO conversation_summaries VALUES ('sub-deleted-raw', 'Deleted Raw', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'parent-acp', 1, 0, 0, {});\n",
        now_ms - 10,
    );
    seed_antigravity_summaries_db(&paths.antigravity_summaries_db, &sql);

    let store =
        Arc::new(SettingsStore::open(temp.path().join(".agent-desk").join("state.db")).unwrap());

    // Mock Web Push gateway to verify decrypted deep-link URL and title.
    let captured_push: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let push_cap_ref = Arc::clone(&captured_push);
    let push_gw = Router::new().route(
        "/push/sub",
        post(move |body: Bytes| {
            let push_cap_ref = Arc::clone(&push_cap_ref);
            async move {
                push_cap_ref.lock().unwrap().push(body.to_vec());
                StatusCode::CREATED
            }
        }),
    );
    let gw_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_task = tokio::spawn(async move {
        let _ = axum::serve(gw_listener, push_gw).await;
    });

    let (acp, harness) = make_controllable_acp("parent-acp", "done", true);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("hook-sub-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer hook-sub-pin");
    let json_ct = ("Content-Type", "application/json");
    let ui_rx = handle.subscribe_ui_events();

    let mut ws = RawWsClient::connect(addr, "/ws?token=hook-sub-pin")
        .await
        .expect("ws connect");
    let _hello = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .unwrap();

    // Subscribe UA for encrypted push delivery.
    let (ua_secret, ua_pub, ua_auth, p256dh_b64, auth_b64) = make_test_ua_keys();
    let push_endpoint = format!("http://{gw_addr}/push/sub");
    assert_eq!(
        send_http(
            addr,
            "POST",
            "/api/push/subscribe",
            &[auth_header, json_ct],
            Some(
                &json!({
                    "endpoint": push_endpoint,
                    "keys": { "p256dh": p256dh_b64, "auth": auth_b64 }
                })
                .to_string(),
            ),
        )
        .await
        .status,
        200
    );

    // 1. Start ACP turn on `parent-acp` while `remoteIntercept == false`.
    let start_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_dir.display().to_string(),
                "prompt": "Run background subagent"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(start_resp.status, 202);
    let _ = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent"
            && v["event"]["kind"] == "sessionCreated"
            && v["event"]["data"]["sessionId"] == "parent-acp"
    })
    .await;

    // 2. Direct `PreToolUse` on `parent-acp` (`is_acp_direct == true`) passes through `"ask"` for `run_command`.
    let direct_ask = send_http(
        addr,
        "POST",
        "/hook/PreToolUse",
        &[json_ct],
        Some(
            &json!({
                "conversationId": "parent-acp",
                "hookEventName": "PreToolUse",
                "toolCall": {
                    "name": "run_command",
                    "args": { "BypassSandbox": true, "CommandLine": "echo direct" }
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(direct_ask.status, 200);
    assert_eq!(direct_ask.json()["decision"], "ask");

    // 3. `PreToolUse` on `sub-hook-1` (`is_acp_direct == false && is_acp_parent == true`)
    //    MUST intercept even with `remoteIntercept == false`, attribute parent/name, and push deep-link URL!
    let sub_hook_payload = json!({
        "conversationId": "sub-hook-1",
        "workspacePaths": [proj_dir.display().to_string()],
        "hookEventName": "PreToolUse",
        "toolCall": {
            "name": "run_command",
            "args": { "BypassSandbox": true, "CommandLine": "git status" }
        }
    })
    .to_string();
    let sub_hook_task = tokio::spawn(async move {
        send_http(
            addr,
            "POST",
            "/hook/PreToolUse",
            &[json_ct],
            Some(&sub_hook_payload),
        )
        .await
    });

    let perm_ws = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent" && v["event"]["kind"] == "permissionRequested"
    })
    .await;
    let perm_id = perm_ws["event"]["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(perm_ws["event"]["data"]["sessionId"], "sub-hook-1");
    assert_eq!(perm_ws["event"]["data"]["parentSessionId"], "parent-acp");
    assert_eq!(perm_ws["event"]["data"]["subagentName"], "Hook Worker");
    assert!(matches!(
        ui_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        ServerUiEvent::HookPermissionRequested(ref p)
            if p.id == perm_id
                && p.parent_session_id.as_deref() == Some("parent-acp")
                && p.subagent_name.as_deref() == Some("Hook Worker")
    ));

    // Wait briefly for encrypted Web Push delivery and verify deep-link URL + title + sessionId.
    let push_deadline = Instant::now() + Duration::from_secs(3);
    while captured_push.lock().unwrap().is_empty() {
        assert!(
            Instant::now() < push_deadline,
            "timed out waiting for subagent push delivery"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let encrypted_push = captured_push.lock().unwrap()[0].clone();
    let decrypted = decrypt_aes128gcm_for_test(&ua_secret, &ua_pub, &ua_auth, &encrypted_push);
    let push_json: Value = serde_json::from_slice(&decrypted).unwrap();
    assert_eq!(
        push_json["title"],
        "Approval needed · Hook Worker • ProjHook"
    );
    assert!(
        push_json["tag"]
            .as_str()
            .is_some_and(|t| t.starts_with("perm:hook-perm-")),
        "unexpected push tag: {push_json}"
    );
    assert_eq!(
        push_json["url"],
        "/#/session/parent-acp/subagent/sub-hook-1"
    );
    assert_eq!(push_json["sessionId"], "parent-acp");

    // Decide permission -> emits permissionResolved + resync (and WorkspaceMetadataChanged).
    assert_eq!(
        send_http(
            addr,
            "POST",
            &format!("/api/permissions/{perm_id}/decide"),
            &[auth_header, json_ct],
            Some(r#"{"allow":true}"#),
        )
        .await
        .status,
        200
    );
    let hook_ok = tokio::time::timeout(Duration::from_secs(2), sub_hook_task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hook_ok.json()["decision"], "allow");
    let _ = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent" && v["event"]["kind"] == "permissionResolved"
    })
    .await;
    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;

    let mut saw_perm_resolved_ui = false;
    let mut saw_meta_ui = false;
    for _ in 0..2 {
        match recv_ui_until(&ui_rx, |ev| {
            !matches!(ev, ServerUiEvent::NotificationCreated { .. })
        }) {
            ServerUiEvent::HookPermissionResolved { perm_id: pid, .. } if pid == perm_id => {
                saw_perm_resolved_ui = true;
            }
            ServerUiEvent::WorkspaceMetadataChanged => saw_meta_ui = true,
            other => panic!("unexpected UI event: {other:?}"),
        }
    }
    assert!(saw_perm_resolved_ui && saw_meta_ui);

    // 4. Enable Auto-Approve on parent session (and test project-scope fallback without workspacePaths) -> subagent `sub-hook-1` inherits it!
    assert_eq!(
        send_http(
            addr,
            "POST",
            "/api/settings/auto-approve",
            &[auth_header, json_ct],
            Some(r#"{"scope":"project","target":"ProjHook","enabled":true}"#),
        )
        .await
        .status,
        200
    );
    let _ = read_ws_until(&mut ws, |v| v["type"] == "autoApproveChanged").await;
    let _ = ui_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    let inherited_proj_aa = send_http(
        addr,
        "POST",
        "/hook/PreToolUse",
        &[json_ct],
        Some(
            &json!({
                "conversationId": "sub-hook-1",
                "hookEventName": "PreToolUse",
                "toolCall": {
                    "name": "run_command",
                    "args": { "BypassSandbox": true, "CommandLine": "git diff" }
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(inherited_proj_aa.status, 200);
    assert_eq!(inherited_proj_aa.json()["decision"], "allow");
    assert_eq!(
        inherited_proj_aa.json()["reason"],
        "Auto-approved by Agent Desk"
    );

    assert_eq!(
        send_http(
            addr,
            "POST",
            "/api/settings/auto-approve",
            &[auth_header, json_ct],
            Some(r#"{"scope":"project","target":"ProjHook","enabled":false}"#),
        )
        .await
        .status,
        200
    );
    let _ = read_ws_until(&mut ws, |v| v["type"] == "autoApproveChanged").await;
    let _ = ui_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    // Minor 2: Explicit `session_project` override in `state.db` must always be consulted and
    // preferred over `workspacePaths` in the PreToolUse payload for Project auto-approve.
    let proj_moved = temp.path().join("repos").join("ProjMoved");
    std::fs::create_dir_all(&proj_moved).unwrap();
    store
        .set_kv(
            "session_project",
            "parent-acp",
            &json!({
                "workspacePath": proj_moved.display().to_string(),
                "projectName": "ProjMoved"
            })
            .to_string(),
        )
        .unwrap();
    assert_eq!(
        send_http(
            addr,
            "POST",
            "/api/settings/auto-approve",
            &[auth_header, json_ct],
            Some(r#"{"scope":"project","target":"ProjMoved","enabled":true}"#),
        )
        .await
        .status,
        200
    );
    let _ = read_ws_until(&mut ws, |v| v["type"] == "autoApproveChanged").await;
    let _ = ui_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    let moved_proj_aa = send_http(
        addr,
        "POST",
        "/hook/PreToolUse",
        &[json_ct],
        Some(
            &json!({
                "conversationId": "sub-hook-1",
                "hookEventName": "PreToolUse",
                "workspacePaths": [proj_dir.display().to_string()],
                "toolCall": {
                    "name": "run_command",
                    "args": { "BypassSandbox": true, "CommandLine": "git status" }
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(moved_proj_aa.status, 200);
    assert_eq!(moved_proj_aa.json()["decision"], "allow");
    assert_eq!(
        moved_proj_aa.json()["reason"],
        "Auto-approved by Agent Desk"
    );

    assert_eq!(
        send_http(
            addr,
            "POST",
            "/api/settings/auto-approve",
            &[auth_header, json_ct],
            Some(r#"{"scope":"project","target":"ProjMoved","enabled":false}"#),
        )
        .await
        .status,
        200
    );
    let _ = read_ws_until(&mut ws, |v| v["type"] == "autoApproveChanged").await;
    let _ = ui_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    store.delete_kv("session_project", "parent-acp").unwrap();

    assert_eq!(
        send_http(
            addr,
            "POST",
            "/api/settings/auto-approve",
            &[auth_header, json_ct],
            Some(r#"{"scope":"session","target":"parent-acp","enabled":true}"#),
        )
        .await
        .status,
        200
    );
    let _ = read_ws_until(&mut ws, |v| v["type"] == "autoApproveChanged").await;
    let _ = ui_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    let inherited_aa = send_http(
        addr,
        "POST",
        "/hook/PreToolUse",
        &[json_ct],
        Some(
            &json!({
                "conversationId": "sub-hook-1",
                "hookEventName": "PreToolUse",
                "toolCall": {
                    "name": "run_command",
                    "args": { "BypassSandbox": true, "CommandLine": "cargo check" }
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(inherited_aa.status, 200);
    assert_eq!(inherited_aa.json()["decision"], "allow");
    assert_eq!(inherited_aa.json()["reason"], "Auto-approved by Agent Desk");

    // 5. Stop/PostToolUse/SessionStart hooks with non-empty conversationId emit Resync.
    for (event, body) in [
        ("Stop", json!({"conversationId": "sub-hook-1"})),
        ("PostToolUse", json!({"conversationId": "sub-hook-1"})),
        ("SessionStart", json!({"conversationId": "sub-hook-1"})),
    ] {
        let resp = send_http(
            addr,
            "POST",
            &format!("/hook/{event}"),
            &[json_ct],
            Some(&body.to_string()),
        )
        .await;
        assert_eq!(resp.status, 200);
        let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
        assert_eq!(
            ui_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            ServerUiEvent::WorkspaceMetadataChanged
        );
    }

    // 6. Deleted session tombstones on either `raw_sid` or `effective_sid` return `ask` immediately!
    store
        .set_kv("deleted_session", "sub-deleted-raw", r#"{"deletedAt":1}"#)
        .unwrap();
    let raw_deleted_resp = send_http(
        addr,
        "POST",
        "/hook/PreToolUse",
        &[json_ct],
        Some(
            &json!({
                "conversationId": "sub-deleted-raw",
                "hookEventName": "PreToolUse",
                "toolCall": {
                    "name": "run_command",
                    "args": { "BypassSandbox": true, "CommandLine": "ls" }
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(raw_deleted_resp.status, 200);
    assert_eq!(raw_deleted_resp.json()["decision"], "ask");

    // Release parent ACP turn, stop sub-hook-1, delete parent-acp, and confirm child `sub-hook-1` returns `ask`.
    harness.set_held(false);
    let _ = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent"
            && v["event"]["kind"] == "turnCompleted"
            && v["event"]["data"]["sessionId"] == "parent-acp"
    })
    .await;

    assert_eq!(
        send_http(
            addr,
            "POST",
            "/api/sessions/parent-acp/subagents/sub-hook-1/stop",
            &[auth_header],
            None,
        )
        .await
        .status,
        200
    );
    let del_parent = send_http(
        addr,
        "DELETE",
        "/api/sessions/parent-acp",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(del_parent.status, 200);

    let parent_deleted_resp = send_http(
        addr,
        "POST",
        "/hook/PreToolUse",
        &[json_ct],
        Some(
            &json!({
                "conversationId": "sub-hook-1",
                "hookEventName": "PreToolUse",
                "toolCall": {
                    "name": "run_command",
                    "args": { "BypassSandbox": true, "CommandLine": "cargo test" }
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(parent_deleted_resp.status, 200);
    assert_eq!(parent_deleted_resp.json()["decision"], "ask");

    gw_task.abort();
    drop(ws);
    handle.shutdown();
    acp.shutdown();
}

struct SubagentAcpPermissionStarter;

impl AcpStarter for SubagentAcpPermissionStarter {
    fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
        let shutdown_guard: Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>> =
            Arc::new(Mutex::new(Some(out_tx.clone())));
        let shutdown_guard_for_cb = Arc::clone(&shutdown_guard);

        std::thread::spawn(move || {
            let mut reader = BufReader::new(PipeReader::new(in_rx));
            let mut line = String::new();
            let mut pending_prompt_id: Option<Value> = None;
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let id = msg.get("id").cloned();

                match method {
                    "initialize" => {
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "protocolVersion": 1 }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    "session/new" => {
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "sessionId": "acp-parent-live",
                                    "models": {
                                        "availableModels": [
                                            { "modelId": "claude-sonnet", "name": "Claude Sonnet" }
                                        ],
                                        "currentModelId": "claude-sonnet"
                                    }
                                }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    "session/prompt" => {
                        pending_prompt_id = id;
                        // Emit a permission request originating from child subagent `acp-sub-live`
                        // while `acp-parent-live` has an active uncancelled turn.
                        let perm_req = json!({
                            "jsonrpc": "2.0",
                            "id": 777,
                            "method": "session/request_permission",
                            "params": {
                                "sessionId": "acp-sub-live",
                                "toolCall": {
                                    "toolCallId": "tc-sub-1",
                                    "title": "run_command",
                                    "rawInput": { "command": "cargo check" }
                                },
                                "options": [
                                    { "optionId": "allow-once", "name": "Allow", "kind": "allow_once" },
                                    { "optionId": "deny-once", "name": "Deny", "kind": "reject_once" }
                                ]
                            }
                        });
                        let _ = out_tx.send(format!("{perm_req}\n").into_bytes());
                    }
                    "" if id == Some(json!(777)) => {
                        if let Some(prompt_id) = pending_prompt_id.take() {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": prompt_id,
                                "result": { "stopReason": "end_turn" }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    _ => {
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {}
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                }
            }
            if let Ok(mut guard) = shutdown_guard.lock() {
                guard.take();
            }
        });

        Ok(AcpTransport {
            stdin: Box::new(PipeWriter { tx: in_tx }),
            stdout: Box::new(PipeReader::new(out_rx)),
            stderr: Some(Box::new(Cursor::new(Vec::<u8>::new()))),
            pid: None,
            shutdown: Box::new(move || {
                if let Ok(mut guard) = shutdown_guard_for_cb.lock() {
                    guard.take();
                }
            }),
        })
    }
}

#[tokio::test]
async fn acp_subagent_permission_wired_by_start_inner_resyncs_on_decide() {
    let temp = TempDir::new("acp-subagent-resolver");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_dir = temp.path().join("repos").join("ProjAcpSub");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let ws_uri = serde_json::to_string(&vec![format!("file://{}", proj_dir.display())]).unwrap();

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let sql = format!(
        "INSERT INTO conversation_summaries VALUES ('acp-parent-live', 'ACP Parent', '{ws_uri}', 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 1, 0, {now_ms});\n\
         INSERT INTO conversation_summaries VALUES ('acp-sub-live', 'ACP Worker', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'acp-parent-live', 1, 0, 0, {now_ms});\n",
    );
    seed_antigravity_summaries_db(&paths.antigravity_summaries_db, &sql);

    let acp_cfg = AcpConfig {
        home_dir: None,
        binary_path: Some(PathBuf::from("fake-agy")),
        app_data_dir: "antigravity".to_string(),
        disable_sandbox: true,
        agent_type: AgentType::Antigravity,
        starter: Arc::new(SubagentAcpPermissionStarter),
    };
    let (acp, _rx) = AgentRuntime::new(acp_cfg);
    let acp = Arc::new(acp);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("acp-sub-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        None,
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer acp-sub-pin");
    let json_ct = ("Content-Type", "application/json");
    let ui_rx = handle.subscribe_ui_events();

    let mut ws = RawWsClient::connect(addr, "/ws?token=acp-sub-pin")
        .await
        .expect("ws connect");
    let _hello = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .unwrap();

    let start_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_dir.display().to_string(),
                "prompt": "Trigger ACP subagent permission"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(start_resp.status, 202);

    // start_inner wired AcpManager::set_subagent_resolver, so `acp-sub-live` permission stays pending
    // (not auto-cancelled) and carries parentSessionId + subagentName!
    let perm_ws = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent" && v["event"]["kind"] == "permissionRequested"
    })
    .await;
    let perm_id = perm_ws["event"]["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(perm_ws["event"]["data"]["sessionId"], "acp-sub-live");
    assert_eq!(
        perm_ws["event"]["data"]["parentSessionId"],
        "acp-parent-live"
    );
    assert_eq!(perm_ws["event"]["data"]["subagentName"], "ACP Worker");

    // Deciding ACP subagent permission resolves turn AND emits Resync + WorkspaceMetadataChanged.
    let decide_resp = send_http(
        addr,
        "POST",
        &format!("/api/permissions/{perm_id}/decide"),
        &[auth_header, json_ct],
        Some(r#"{"allow":true}"#),
    )
    .await;
    assert_eq!(decide_resp.status, 200);

    let _ = read_ws_until(&mut ws, |v| v["type"] == "resync").await;
    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::WorkspaceMetadataChanged
    );
    let _ = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent"
            && v["event"]["kind"] == "turnCompleted"
            && v["event"]["data"]["sessionId"] == "acp-parent-live"
    })
    .await;

    drop(ws);
    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn desktop_acp_decide_subagent_permission_emits_resync_and_workspace_metadata_changed() {
    let temp = TempDir::new("desktop-acp-subagent-resync");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_dir = temp.path().join("repos").join("ProjDesktopAcpSub");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let ws_uri = serde_json::to_string(&vec![format!("file://{}", proj_dir.display())]).unwrap();

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let sql = format!(
        "INSERT INTO conversation_summaries VALUES ('acp-parent-live', 'ACP Parent', '{ws_uri}', 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 1, 0, {now_ms});\n\
         INSERT INTO conversation_summaries VALUES ('acp-sub-live', 'ACP Worker', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'acp-parent-live', 1, 0, 0, {now_ms});\n",
    );
    seed_antigravity_summaries_db(&paths.antigravity_summaries_db, &sql);

    let acp_cfg = AcpConfig {
        home_dir: None,
        binary_path: Some(PathBuf::from("fake-agy")),
        app_data_dir: "antigravity".to_string(),
        disable_sandbox: true,
        agent_type: AgentType::Antigravity,
        starter: Arc::new(SubagentAcpPermissionStarter),
    };
    let (acp, _rx) = AgentRuntime::new(acp_cfg);
    let acp = Arc::new(acp);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("desktop-sub-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        None,
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer desktop-sub-pin");
    let json_ct = ("Content-Type", "application/json");
    let ui_rx = handle.subscribe_ui_events();

    let mut ws = RawWsClient::connect(addr, "/ws?token=desktop-sub-pin")
        .await
        .expect("ws connect");
    let _hello = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .unwrap();

    let start_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_dir.display().to_string(),
                "prompt": "Trigger desktop ACP subagent permission"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(start_resp.status, 202);

    let perm_ws = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent" && v["event"]["kind"] == "permissionRequested"
    })
    .await;
    let perm_id = perm_ws["event"]["data"]["id"].as_str().unwrap().to_string();

    // Simulate Desktop GPUI calling `acp.decide_permission` directly (bypassing HTTP decide).
    acp.decide_permission(&perm_id, true)
        .expect("desktop acp decide_permission should succeed");

    let mut saw_perm_resolved = false;
    let mut saw_resync_after_perm = false;
    let mut saw_turn_completed = false;
    let _ = read_ws_until(&mut ws, |v| {
        if v["type"] == "acpEvent"
            && v["event"]["kind"] == "permissionResolved"
            && v["event"]["data"]["permId"] == perm_id
        {
            saw_perm_resolved = true;
        } else if v["type"] == "resync" {
            assert!(
                saw_perm_resolved,
                "permissionResolved must arrive before resync"
            );
            saw_resync_after_perm = true;
        } else if v["type"] == "acpEvent"
            && v["event"]["kind"] == "turnCompleted"
            && v["event"]["data"]["sessionId"] == "acp-parent-live"
        {
            saw_turn_completed = true;
        }
        saw_perm_resolved && saw_resync_after_perm && saw_turn_completed
    })
    .await;

    assert_eq!(
        recv_ui_until(&ui_rx, |ev| !matches!(
            ev,
            ServerUiEvent::NotificationCreated { .. }
        )),
        ServerUiEvent::WorkspaceMetadataChanged
    );

    drop(ws);
    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn workflow_templates_and_runs_crud_enforce_auth_limits_and_state_response() {
    let temp = TempDir::new("wf-crud-api");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_a = temp.path().join("repos").join("ProjWfCrudA");
    let proj_b = temp.path().join("repos").join("ProjWfCrudB");
    std::fs::create_dir_all(&proj_a).unwrap();
    std::fs::create_dir_all(&proj_b).unwrap();
    let store =
        Arc::new(SettingsStore::open(temp.path().join(".agent-desk").join("state.db")).unwrap());
    let acp = make_fake_acp("s-wf-crud", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("wf-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg.clone(),
        paths.clone(),
        Arc::clone(&acp),
        AppInfo::default(),
        Arc::clone(&keep_awake),
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer wf-pin");
    let json_ct = ("Content-Type", "application/json");

    // 1. Auth enforcement on workflow endpoints.
    for (method, path) in [
        ("GET", "/api/workflows/templates"),
        ("POST", "/api/workflows/templates"),
        ("GET", "/api/workflows/runs"),
        ("POST", "/api/workflows/runs"),
    ] {
        let unauth = send_http(addr, method, path, &[], None).await;
        assert_eq!(unauth.status, 401, "{method} {path} should require auth");
    }

    // 2. Reject `existing` step in reusable template (400), and > 1 MiB body (413).
    let bad_tpl = send_http(
        addr,
        "POST",
        "/api/workflows/templates",
        &[auth_header, json_ct],
        Some(
            &json!({
                "name": "Bad Template",
                "steps": [{
                    "kind": "agent_prompt",
                    "sessionMode": "existing",
                    "targetSessionId": "s-1",
                    "prompt": "do it"
                }]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(bad_tpl.status, 400, "body={}", bad_tpl.body);

    let big_prompt = "x".repeat(1024 * 1024 + 128);
    let too_large_body = json!({
        "name": "Huge",
        "steps": [{ "kind": "agent_prompt", "prompt": big_prompt }]
    })
    .to_string();
    let too_large = send_http(
        addr,
        "POST",
        "/api/workflows/templates",
        &[auth_header, json_ct],
        Some(&too_large_body),
    )
    .await;
    assert_eq!(too_large.status, 413, "body={}", too_large.body);

    // 3. Template CRUD.
    let created_tpl_resp = send_http(
        addr,
        "POST",
        "/api/workflows/templates",
        &[auth_header, json_ct],
        Some(
            &json!({
                "name": "Code & Check",
                "description": "Two step template",
                "defaultProjectName": "ProjWfCrudA",
                "autoApprove": false,
                "steps": [
                    { "title": "Inspect", "kind": "agent_prompt", "sessionMode": "new", "prompt": "Inspect {{title}}" },
                    { "title": "Approve", "kind": "checkpoint" }
                ]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(
        created_tpl_resp.status, 201,
        "body={}",
        created_tpl_resp.body
    );
    let tpl_json = created_tpl_resp.json();
    let tpl_id = tpl_json["id"].as_str().unwrap().to_string();
    assert!(tpl_json["createdAt"].as_i64().unwrap() >= 1_700_000_000_000);

    let list_tpl_resp = send_http(
        addr,
        "GET",
        "/api/workflows/templates",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(list_tpl_resp.status, 200);
    assert_eq!(list_tpl_resp.json()["templates"][0]["id"], tpl_id);

    let patch_tpl_resp = send_http(
        addr,
        "PATCH",
        &format!("/api/workflows/templates/{tpl_id}"),
        &[auth_header, json_ct],
        Some(
            &json!({
                "name": "Code & Check v2",
                "description": "Updated",
                "steps": [
                    { "title": "Inspect", "kind": "agent_prompt", "sessionMode": "new", "prompt": "Inspect {{title}}" },
                    { "title": "Approve", "kind": "checkpoint" }
                ]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(patch_tpl_resp.status, 200, "body={}", patch_tpl_resp.body);
    assert_eq!(patch_tpl_resp.json()["name"], "Code & Check v2");

    // 4. Start run from template + check GET /api/state + run queries + patch project/steps + delete guards.
    let start_run_resp = send_http(
        addr,
        "POST",
        "/api/workflows/runs",
        &[auth_header, json_ct],
        Some(
            &json!({
                "name": "Run One",
                "templateId": tpl_id,
                "workspacePath": proj_a.display().to_string(),
                "inputTitle": "Fix edge"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(start_run_resp.status, 201, "body={}", start_run_resp.body);
    let run_id = start_run_resp.json()["id"].as_str().unwrap().to_string();

    let state_resp = send_http(addr, "GET", "/api/state", &[auth_header], None).await;
    assert_eq!(state_resp.status, 200);
    let state_json = state_resp.json();
    assert_eq!(state_json["workflowTemplates"][0]["id"], tpl_id);
    assert_eq!(state_json["workflowRuns"][0]["id"], run_id);

    let filtered_runs = send_http(
        addr,
        "GET",
        "/api/workflows/runs?status=active&project=ProjWfCrudA",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(filtered_runs.status, 200);
    assert_eq!(filtered_runs.json()["runs"][0]["id"], run_id);

    let patch_proj = send_http(
        addr,
        "PATCH",
        &format!("/api/workflows/runs/{run_id}"),
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_b.display().to_string(),
                "projectName": "ProjWfCrudB"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(patch_proj.status, 200, "body={}", patch_proj.body);
    assert_eq!(patch_proj.json()["projectName"], "ProjWfCrudB");

    let patch_steps = send_http(
        addr,
        "PATCH",
        &format!("/api/workflows/runs/{run_id}/steps"),
        &[auth_header, json_ct],
        Some(
            &json!({
                "steps": [
                    { "title": "Edited Tail", "kind": "checkpoint" }
                ]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(patch_steps.status, 200, "body={}", patch_steps.body);

    let del_active = send_http(
        addr,
        "DELETE",
        &format!("/api/workflows/runs/{run_id}"),
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(del_active.status, 409, "body={}", del_active.body);

    let cancel_resp = send_http(
        addr,
        "POST",
        &format!("/api/workflows/runs/{run_id}/cancel"),
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(cancel_resp.status, 200, "body={}", cancel_resp.body);
    assert_eq!(cancel_resp.json()["status"], "cancelled");

    let del_done = send_http(
        addr,
        "DELETE",
        &format!("/api/workflows/runs/{run_id}"),
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(del_done.status, 200, "body={}", del_done.body);
    assert_eq!(
        send_http(
            addr,
            "GET",
            &format!("/api/workflows/runs/{run_id}"),
            &[auth_header],
            None,
        )
        .await
        .status,
        404
    );

    let del_tpl = send_http(
        addr,
        "DELETE",
        &format!("/api/workflows/templates/{tpl_id}"),
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(del_tpl.status, 200);
    assert_eq!(
        send_http(
            addr,
            "GET",
            &format!("/api/workflows/templates/{tpl_id}"),
            &[auth_header],
            None,
        )
        .await
        .status,
        404
    );

    // 5. Missing settings_store returns 503 on workflow endpoints.
    let handle_503 = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        None,
        make_default_auto_approve(),
    )
    .expect("503 server should start");
    let unavail = send_http(
        handle_503.local_addr(),
        "GET",
        "/api/workflows/templates",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(unavail.status, 503, "body={}", unavail.body);
    handle_503.shutdown();

    handle.shutdown();
    acp.shutdown();
}

struct RecordingWorkflowAcpStarter {
    session_id: String,
    step_replies: Arc<Mutex<Vec<String>>>,
    captured_prompts: Arc<Mutex<Vec<String>>>,
}

impl AcpStarter for RecordingWorkflowAcpStarter {
    fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
        let session_id = self.session_id.clone();
        let step_replies = Arc::clone(&self.step_replies);
        let captured_prompts = Arc::clone(&self.captured_prompts);
        let out_tx_shutdown = out_tx.clone();
        let shutdown_guard: Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>> =
            Arc::new(Mutex::new(Some(out_tx_shutdown)));
        let shutdown_guard_for_cb = Arc::clone(&shutdown_guard);
        let prompt_idx = AtomicUsize::new(0);

        std::thread::spawn(move || {
            let mut reader = BufReader::new(PipeReader::new(in_rx));
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let id = msg.get("id").cloned();

                match method {
                    "initialize" => {
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "protocolVersion": 1 }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    "session/new" => {
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "sessionId": session_id }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    "session/prompt" => {
                        let sid = msg
                            .pointer("/params/sessionId")
                            .and_then(Value::as_str)
                            .unwrap_or(&session_id);
                        let text = msg
                            .pointer("/params/prompt/0/text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        captured_prompts.lock().unwrap().push(text);

                        let idx = prompt_idx.fetch_add(1, Ordering::Relaxed);
                        let reply = {
                            let replies = step_replies.lock().unwrap();
                            replies
                                .get(idx)
                                .cloned()
                                .unwrap_or_else(|| format!("reply-{idx}"))
                        };
                        let notif = json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": sid,
                                "update": {
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": reply }
                                }
                            }
                        });
                        let _ = out_tx.send(format!("{notif}\n").into_bytes());
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "end_turn" }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    _ => {
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {}
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                }
            }
            if let Ok(mut guard) = shutdown_guard.lock() {
                guard.take();
            }
        });

        Ok(AcpTransport {
            stdin: Box::new(PipeWriter { tx: in_tx }),
            stdout: Box::new(PipeReader::new(out_rx)),
            stderr: Some(Box::new(Cursor::new(Vec::<u8>::new()))),
            pid: None,
            shutdown: Box::new(move || {
                if let Ok(mut guard) = shutdown_guard_for_cb.lock() {
                    guard.take();
                }
            }),
        })
    }
}

#[tokio::test]
async fn workflow_multi_step_advances_on_acp_turn_completed_uses_live_output_and_pushes_checkpoint()
{
    let temp = TempDir::new("wf-multi-step");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_dir = temp.path().join("repos").join("ProjWfMulti");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let store =
        Arc::new(SettingsStore::open(temp.path().join(".agent-desk").join("state.db")).unwrap());

    let captured_pushes: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let push_cap = Arc::clone(&captured_pushes);
    let gw_router = Router::new().route(
        "/push/wf",
        post(move |body: Bytes| {
            let push_cap = Arc::clone(&push_cap);
            async move {
                push_cap.lock().unwrap().push(body.to_vec());
                StatusCode::CREATED
            }
        }),
    );
    let gw_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_addr = gw_listener.local_addr().unwrap();
    let gw_task = tokio::spawn(async move {
        let _ = axum::serve(gw_listener, gw_router).await;
    });

    let captured_prompts = Arc::new(Mutex::new(Vec::new()));
    let step_replies = Arc::new(Mutex::new(vec![
        "First draft live output".to_string(),
        "Step 0 live output after retry".to_string(),
        "Final step 2 output".to_string(),
    ]));
    let acp_cfg = AcpConfig {
        home_dir: None,
        binary_path: Some(PathBuf::from("fake-agy")),
        app_data_dir: "antigravity".to_string(),
        disable_sandbox: true,
        agent_type: AgentType::Antigravity,
        starter: Arc::new(RecordingWorkflowAcpStarter {
            session_id: "s-wf-multi".to_string(),
            step_replies,
            captured_prompts: Arc::clone(&captured_prompts),
        }),
    };
    let (acp, _rx) = AgentRuntime::new(acp_cfg);
    let acp = Arc::new(acp);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("wf-multi-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer wf-multi-pin");
    let json_ct = ("Content-Type", "application/json");

    let (ua_secret, ua_pub, ua_auth, p256dh_b64, auth_b64) = make_test_ua_keys();
    let sub_resp = send_http(
        addr,
        "POST",
        "/api/push/subscribe",
        &[auth_header, json_ct],
        Some(
            &json!({
                "endpoint": format!("http://{gw_addr}/push/wf"),
                "keys": { "p256dh": p256dh_b64, "auth": auth_b64 }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(sub_resp.status, 200);

    // No transcript.jsonl exists on disk: Step 2 must read `{{prev_output}}` from `last_completed_outputs`.
    let start_resp = send_http(
        addr,
        "POST",
        "/api/workflows/runs",
        &[auth_header, json_ct],
        Some(
            &json!({
                "name": "Multi Step Run",
                "workspacePath": proj_dir.display().to_string(),
                "inputTitle": "Edge Check",
                "steps": [
                    { "title": "Draft", "kind": "agent_prompt", "sessionMode": "new", "prompt": "Write {{title}}" },
                    { "title": "Gate", "kind": "checkpoint" },
                    { "title": "Polish", "kind": "agent_prompt", "sessionMode": "continue", "prompt": "Prev={{prev_output}} Note={{checkpoint_note}}" }
                ]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(start_resp.status, 201, "body={}", start_resp.body);
    let run_id = start_resp.json()["id"].as_str().unwrap().to_string();

    // Wait until Step 1 Checkpoint reaches `waiting_checkpoint`.
    let cp_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let run_json = send_http(
            addr,
            "GET",
            &format!("/api/workflows/runs/{run_id}"),
            &[auth_header],
            None,
        )
        .await
        .json();
        if run_json["status"] == "waiting_checkpoint" {
            assert_eq!(
                run_json["steps"][0]["outputSummary"],
                "First draft live output"
            );
            break;
        }
        assert!(
            Instant::now() < cp_deadline,
            "timed out waiting for checkpoint; last={run_json}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Verify checkpoint push arrived and NO generic "done-..." push was emitted.
    let push_deadline = Instant::now() + Duration::from_secs(3);
    while captured_pushes.lock().unwrap().is_empty() {
        assert!(
            Instant::now() < push_deadline,
            "timed out waiting for checkpoint push"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let decoded_cp: Vec<Value> = captured_pushes
        .lock()
        .unwrap()
        .iter()
        .map(|raw| {
            let plain = decrypt_aes128gcm_for_test(&ua_secret, &ua_pub, &ua_auth, raw);
            serde_json::from_slice(&plain).unwrap()
        })
        .collect();
    assert!(
        decoded_cp
            .iter()
            .any(|p| p["tag"].as_str().is_some_and(|t| t.starts_with("wf-cp:"))),
        "expected wf-cp:* push, got {decoded_cp:?}"
    );
    assert!(
        !decoded_cp.iter().any(|p| p["tag"]
            .as_str()
            .is_some_and(|t| { t.starts_with("session-done:") || t.starts_with("done-") })),
        "generic completion push must be suppressed, got {decoded_cp:?}"
    );

    // Exercise `decision` alias with retry first, then `action: continue`.
    let retry_cp = send_http(
        addr,
        "POST",
        &format!("/api/workflows/runs/{run_id}/checkpoint"),
        &[auth_header, json_ct],
        Some(r#"{"decision":"retry","retrySessionMode":"reuse","note":"tighten"}"#),
    )
    .await;
    assert_eq!(retry_cp.status, 200, "body={}", retry_cp.body);

    let cp2_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let run_json = send_http(
            addr,
            "GET",
            &format!("/api/workflows/runs/{run_id}"),
            &[auth_header],
            None,
        )
        .await
        .json();
        if run_json["status"] == "waiting_checkpoint"
            && run_json["steps"][0]["attempts"].as_u64() == Some(2)
        {
            assert_eq!(
                run_json["steps"][0]["outputSummary"],
                "Step 0 live output after retry"
            );
            break;
        }
        assert!(
            Instant::now() < cp2_deadline,
            "timed out waiting for second checkpoint; last={run_json}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let approve_cp = send_http(
        addr,
        "POST",
        &format!("/api/workflows/runs/{run_id}/checkpoint"),
        &[auth_header, json_ct],
        Some(r#"{"action":"continue","note":"check edge"}"#),
    )
    .await;
    assert_eq!(approve_cp.status, 200, "body={}", approve_cp.body);

    let done_deadline = Instant::now() + Duration::from_secs(5);
    let done_json = loop {
        let run_json = send_http(
            addr,
            "GET",
            &format!("/api/workflows/runs/{run_id}"),
            &[auth_header],
            None,
        )
        .await
        .json();
        if run_json["status"] == "completed" {
            break run_json;
        }
        assert!(
            Instant::now() < done_deadline,
            "timed out waiting for completion; last={run_json}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(
        done_json["steps"][2]["outputSummary"],
        "Final step 2 output"
    );
    assert_eq!(
        done_json["steps"][2]["renderedPrompt"],
        "Prev=Step 0 live output after retry Note=check edge"
    );

    let prompts = captured_prompts.lock().unwrap().clone();
    assert_eq!(prompts.len(), 3);
    assert_eq!(
        prompts[2],
        "Prev=Step 0 live output after retry Note=check edge"
    );

    let done_push_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let decoded_all: Vec<Value> = captured_pushes
            .lock()
            .unwrap()
            .iter()
            .map(|raw| {
                let plain = decrypt_aes128gcm_for_test(&ua_secret, &ua_pub, &ua_auth, raw);
                serde_json::from_slice(&plain).unwrap()
            })
            .collect();
        if decoded_all
            .iter()
            .any(|p| p["tag"].as_str().is_some_and(|t| t.starts_with("wf-done:")))
        {
            assert!(
                !decoded_all.iter().any(|p| p["tag"]
                    .as_str()
                    .is_some_and(|t| t.starts_with("session-done:") || t.starts_with("done-"))),
                "generic completion push must remain suppressed, got {decoded_all:?}"
            );
            break;
        }
        assert!(
            Instant::now() < done_push_deadline,
            "timed out waiting for wf-done push"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    gw_task.abort();
    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn workflow_session_guards_block_manual_prompt_delete_project_and_queue_attach() {
    let temp = TempDir::new("wf-session-guards");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_a = temp.path().join("repos").join("ProjGuardA");
    let proj_b = temp.path().join("repos").join("ProjGuardB");
    std::fs::create_dir_all(&proj_a).unwrap();
    std::fs::create_dir_all(&proj_b).unwrap();

    {
        let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
        for (pid, name, dir) in [
            ("p-guard-a", "ProjGuardA", &proj_a),
            ("p-guard-b", "ProjGuardB", &proj_b),
        ] {
            hub_store
                .set_kv(
                    "project",
                    pid,
                    &json!({
                        "id": pid,
                        "name": name,
                        "path": dir.display().to_string(),
                        "nodeId": "n1",
                        "source": "local"
                    })
                    .to_string(),
                )
                .unwrap();
        }
    }

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let ext_ws = serde_json::to_string(&vec![format!("file://{}", proj_a.display())]).unwrap();
    seed_antigravity_summaries_db(
        &paths.antigravity_summaries_db,
        &format!(
            "INSERT INTO conversation_summaries VALUES ('ext-ide-busy', 'IDE Active', '{ext_ws}', 'CASCADE_RUN_STATUS_RUNNING', 'p1', '', 0, 1, 0, {now_ms});\n"
        ),
    );

    let store =
        Arc::new(SettingsStore::open(temp.path().join(".agent-desk").join("state.db")).unwrap());
    let (acp, harness) = make_controllable_acp("s-guard", "guard reply", true);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("wf-guard-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer wf-guard-pin");
    let json_ct = ("Content-Type", "application/json");

    // Start run while ACP prompt is held -> Step 0 is Running on `s-guard`.
    let start_resp = send_http(
        addr,
        "POST",
        "/api/workflows/runs",
        &[auth_header, json_ct],
        Some(
            &json!({
                "name": "Guard Run",
                "workspacePath": proj_a.display().to_string(),
                "steps": [
                    { "title": "Step 0", "kind": "agent_prompt", "sessionMode": "new", "prompt": "Run 0" },
                    { "title": "Gate", "kind": "checkpoint" },
                    { "title": "Step 2", "kind": "agent_prompt", "sessionMode": "continue", "prompt": "Run 2" }
                ]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(start_resp.status, 201, "body={}", start_resp.body);
    let run_id = start_resp.json()["id"].as_str().unwrap().to_string();

    let step0_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let r = send_http(
            addr,
            "GET",
            &format!("/api/workflows/runs/{run_id}"),
            &[auth_header],
            None,
        )
        .await
        .json();
        if r["steps"][0]["status"] == "running" && r["currentSessionId"] == "s-guard" {
            break;
        }
        assert!(Instant::now() < step0_deadline, "last={r}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 1. While Running: manual prompt -> 409 session_locked_by_workflow; delete & move -> 409 session_in_workflow.
    let prompt_locked = send_http(
        addr,
        "POST",
        "/api/sessions/s-guard/prompt",
        &[auth_header, json_ct],
        Some(r#"{"prompt":"manual"}"#),
    )
    .await;
    assert_eq!(prompt_locked.status, 409, "body={}", prompt_locked.body);
    assert_eq!(prompt_locked.json()["code"], "session_locked_by_workflow");

    let del_running = send_http(
        addr,
        "DELETE",
        "/api/sessions/s-guard",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(del_running.status, 409, "body={}", del_running.body);
    assert_eq!(del_running.json()["code"], "session_in_workflow");

    let move_running = send_http(
        addr,
        "PUT",
        "/api/sessions/s-guard/project",
        &[auth_header, json_ct],
        Some(r#"{"projectId":"p-guard-b"}"#),
    )
    .await;
    assert_eq!(move_running.status, 409, "body={}", move_running.body);
    assert_eq!(move_running.json()["code"], "session_in_workflow");

    // 2. Pause run, release prompt so run enters Paused before Step 1 -> manual prompt allowed, delete/move still blocked!
    let pause_resp = send_http(
        addr,
        "POST",
        &format!("/api/workflows/runs/{run_id}/pause"),
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(pause_resp.status, 200);
    harness.set_held(false);

    let paused_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let r = send_http(
            addr,
            "GET",
            &format!("/api/workflows/runs/{run_id}"),
            &[auth_header],
            None,
        )
        .await
        .json();
        if r["status"] == "paused" && r["steps"][0]["status"] == "completed" {
            break;
        }
        assert!(Instant::now() < paused_deadline, "last={r}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let prompt_paused = send_http(
        addr,
        "POST",
        "/api/sessions/s-guard/prompt",
        &[auth_header, json_ct],
        Some(r#"{"prompt":"manual while paused"}"#),
    )
    .await;
    assert_eq!(prompt_paused.status, 202, "body={}", prompt_paused.body);
    let idle_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let state_json = send_http(addr, "GET", "/api/state", &[auth_header], None)
            .await
            .json();
        if state_json["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == "s-guard" && s["status"] == "idle")
        {
            break;
        }
        assert!(Instant::now() < idle_deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(
        send_http(
            addr,
            "DELETE",
            "/api/sessions/s-guard",
            &[auth_header],
            None
        )
        .await
        .json()["code"],
        "session_in_workflow"
    );
    assert_eq!(
        send_http(
            addr,
            "PUT",
            "/api/sessions/s-guard/project",
            &[auth_header, json_ct],
            Some(r#"{"projectId":"p-guard-b"}"#),
        )
        .await
        .json()["code"],
        "session_in_workflow"
    );

    // 3. Resume into WaitingCheckpoint -> manual prompt allowed, delete/move still blocked!
    let resume_resp = send_http(
        addr,
        "POST",
        &format!("/api/workflows/runs/{run_id}/resume"),
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(resume_resp.status, 200, "body={}", resume_resp.body);
    assert_eq!(resume_resp.json()["status"], "waiting_checkpoint");

    let prompt_cp = send_http(
        addr,
        "POST",
        "/api/sessions/s-guard/prompt",
        &[auth_header, json_ct],
        Some(r#"{"prompt":"manual while checkpoint"}"#),
    )
    .await;
    assert_eq!(prompt_cp.status, 202, "body={}", prompt_cp.body);
    let idle2_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let state_json = send_http(addr, "GET", "/api/state", &[auth_header], None)
            .await
            .json();
        if state_json["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == "s-guard" && s["status"] == "idle")
        {
            break;
        }
        assert!(Instant::now() < idle2_deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        send_http(
            addr,
            "DELETE",
            "/api/sessions/s-guard",
            &[auth_header],
            None
        )
        .await
        .json()["code"],
        "session_in_workflow"
    );

    // Cancel workflow so `s-guard` is no longer in an active run.
    assert_eq!(
        send_http(
            addr,
            "POST",
            &format!("/api/workflows/runs/{run_id}/cancel"),
            &[auth_header],
            None,
        )
        .await
        .status,
        200
    );

    // 4. `queued_sessions` blocks attachSessionId with 409 session_has_queue; external IDE busy blocks with 409 session_active.
    handle.set_queued_sessions(HashSet::from(["s-guard".to_string()]));
    let attach_queued = send_http(
        addr,
        "POST",
        "/api/workflows/runs",
        &[auth_header, json_ct],
        Some(
            &json!({
                "name": "Attach Queued",
                "attachSessionId": "s-guard",
                "steps": [{ "kind": "agent_prompt", "prompt": "Next" }]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(attach_queued.status, 409, "body={}", attach_queued.body);
    assert_eq!(attach_queued.json()["code"], "session_has_queue");
    handle.set_queued_sessions(HashSet::new());

    let attach_ext = send_http(
        addr,
        "POST",
        "/api/workflows/runs",
        &[auth_header, json_ct],
        Some(
            &json!({
                "name": "Attach IDE Busy",
                "attachSessionId": "ext-ide-busy",
                "steps": [{ "kind": "agent_prompt", "prompt": "Next" }]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(attach_ext.status, 409, "body={}", attach_ext.body);
    assert_eq!(attach_ext.json()["code"], "session_active");

    // 5. Attach to a locally running ACP turn (`waitingCurrentTurn: true`), then stop via `/api/sessions/{id}/stop`
    //    pauses the workflow; resuming completes Step 0 (`new_sub` 1-level child with custom sessionTitle).
    harness.set_held(true);
    let manual_start = send_http(
        addr,
        "POST",
        "/api/sessions/s-guard/prompt",
        &[auth_header, json_ct],
        Some(r#"{"prompt":"Running before workflow attach"}"#),
    )
    .await;
    assert_eq!(manual_start.status, 202, "body={}", manual_start.body);

    let attach_running = send_http(
        addr,
        "POST",
        "/api/workflows/runs",
        &[auth_header, json_ct],
        Some(
            &json!({
                "name": "Attach Local Running",
                "sessionTitle": "Child Review",
                "attachSessionId": "s-guard",
                "steps": [
                    { "title": "Review Sub", "kind": "agent_prompt", "sessionMode": "new_sub", "prompt": "Review {{prev_output}}" }
                ]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(attach_running.status, 201, "body={}", attach_running.body);
    let attached_run_json = attach_running.json();
    let attached_run_id = attached_run_json["id"].as_str().unwrap().to_string();
    assert_eq!(attached_run_json["waitingCurrentTurn"], true);
    assert_eq!(attached_run_json["currentStepIndex"], -1);

    let stop_attached = send_http(
        addr,
        "POST",
        "/api/sessions/s-guard/stop",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(stop_attached.status, 200, "body={}", stop_attached.body);

    let paused_attached = send_http(
        addr,
        "GET",
        &format!("/api/workflows/runs/{attached_run_id}"),
        &[auth_header],
        None,
    )
    .await
    .json();
    assert_eq!(paused_attached["status"], "paused");

    harness.set_held(false);
    let resume_attached = send_http(
        addr,
        "POST",
        &format!("/api/workflows/runs/{attached_run_id}/resume"),
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(resume_attached.status, 200, "body={}", resume_attached.body);

    let attached_done_deadline = Instant::now() + Duration::from_secs(5);
    let attached_done = loop {
        let r = send_http(
            addr,
            "GET",
            &format!("/api/workflows/runs/{attached_run_id}"),
            &[auth_header],
            None,
        )
        .await
        .json();
        if r["status"] == "completed" {
            break r;
        }
        assert!(Instant::now() < attached_done_deadline, "last={r}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let sub_sid = attached_done["steps"][0]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let final_state = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    let child_sess = final_state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == sub_sid)
        .expect("new_sub session should appear in /api/state");
    assert_eq!(child_sess["parentSessionId"], "s-guard");
    assert_eq!(child_sess["title"], "Child Review — Review Sub");

    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn workflow_auto_approve_sweeps_pending_and_inherits_subagent_without_mutating_snapshot() {
    let _env_lock = LS_ENV_LOCK.lock().await;
    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let _ls_guard = LsEnvGuard::set(&format!("127.0.0.1:{closed_port}"), "unused-csrf");

    let temp = TempDir::new("wf-auto-approve-sweep");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_dir = temp.path().join("repos").join("ProjWfAa");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let ws_uri = serde_json::to_string(&vec![format!("file://{}", proj_dir.display())]).unwrap();

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let sql = format!(
        "INSERT INTO conversation_summaries VALUES ('acp-parent-live', 'WF Parent', '{ws_uri}', 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 1, 0, {now_ms});\n\
         INSERT INTO conversation_summaries VALUES ('acp-sub-live', 'WF ACP Sub', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'acp-parent-live', 1, 0, 0, {now_ms});\n\
         INSERT INTO conversation_summaries VALUES ('hook-sub-wf', 'WF Hook Sub', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'acp-parent-live', 1, 0, 0, {now_ms});\n"
    );
    seed_antigravity_summaries_db(&paths.antigravity_summaries_db, &sql);

    let store =
        Arc::new(SettingsStore::open(temp.path().join(".agent-desk").join("state.db")).unwrap());
    let acp_cfg = AcpConfig {
        home_dir: None,
        binary_path: Some(PathBuf::from("fake-agy")),
        app_data_dir: "antigravity".to_string(),
        disable_sandbox: true,
        agent_type: AgentType::Antigravity,
        starter: Arc::new(SubagentAcpPermissionStarter),
    };
    let (acp, _rx) = AgentRuntime::new(acp_cfg);
    let acp = Arc::new(acp);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("wf-aa-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer wf-aa-pin");
    let json_ct = ("Content-Type", "application/json");

    let mut ws = RawWsClient::connect(addr, "/ws?token=wf-aa-pin")
        .await
        .expect("ws connect");
    let _hello = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .unwrap();

    // Start a 2-step workflow (`autoApprove: false`) on `acp-parent-live` followed by a checkpoint
    // so the run stays active while we test post-sweep hook inheritance too.
    let start_resp = send_http(
        addr,
        "POST",
        "/api/workflows/runs",
        &[auth_header, json_ct],
        Some(
            &json!({
                "name": "Auto Approve Run",
                "workspacePath": proj_dir.display().to_string(),
                "autoApprove": false,
                "steps": [
                    { "title": "Step 0", "kind": "agent_prompt", "sessionMode": "new", "prompt": "Run subagent" },
                    { "title": "Hold", "kind": "checkpoint" }
                ]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(start_resp.status, 201, "body={}", start_resp.body);
    let run_id = start_resp.json()["id"].as_str().unwrap().to_string();

    // Wait for pending ACP subagent permission (`acp-sub-live` under `acp-parent-live`).
    let acp_perm_ws = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent"
            && v["event"]["kind"] == "permissionRequested"
            && v["event"]["data"]["sessionId"] == "acp-sub-live"
    })
    .await;
    assert_eq!(
        acp_perm_ws["event"]["data"]["parentSessionId"],
        "acp-parent-live"
    );

    // Send a pending Hook PreToolUse from `hook-sub-wf` (whose parent is `acp-parent-live`).
    let hook_payload = json!({
        "conversationId": "hook-sub-wf",
        "workspacePaths": [proj_dir.display().to_string()],
        "hookEventName": "PreToolUse",
        "toolCall": {
            "name": "run_command",
            "args": { "BypassSandbox": true, "CommandLine": "cargo check" }
        }
    })
    .to_string();
    let hook_task = tokio::spawn(async move {
        send_http(
            addr,
            "POST",
            "/hook/PreToolUse",
            &[json_ct],
            Some(&hook_payload),
        )
        .await
    });

    let _hook_perm_ws = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent"
            && v["event"]["kind"] == "permissionRequested"
            && v["event"]["data"]["sessionId"] == "hook-sub-wf"
    })
    .await;

    // Enable workflow run auto-approve -> sweeps BOTH ACP and Hook subagent permissions immediately!
    let aa_resp = send_http(
        addr,
        "POST",
        &format!("/api/workflows/runs/{run_id}/auto-approve"),
        &[auth_header, json_ct],
        Some(r#"{"enabled":true}"#),
    )
    .await;
    assert_eq!(aa_resp.status, 200, "body={}", aa_resp.body);
    assert_eq!(aa_resp.json()["autoApprove"], true);

    let hook_resp = tokio::time::timeout(Duration::from_secs(3), hook_task)
        .await
        .expect("pending hook should resolve on workflow auto-approve sweep")
        .unwrap();
    assert_eq!(hook_resp.status, 200);
    assert_eq!(hook_resp.json()["decision"], "allow");

    // Step 0 finishes and enters Step 1 checkpoint (`waiting_checkpoint`, still active).
    let cp_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let r = send_http(
            addr,
            "GET",
            &format!("/api/workflows/runs/{run_id}"),
            &[auth_header],
            None,
        )
        .await
        .json();
        if r["status"] == "waiting_checkpoint" {
            break;
        }
        assert!(Instant::now() < cp_deadline, "last={r}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Subsequent Hook PreToolUse on subagent `hook-sub-wf` inherits workflow autoApprove via effective_config().
    let next_hook = send_http(
        addr,
        "POST",
        "/hook/PreToolUse",
        &[json_ct],
        Some(
            &json!({
                "conversationId": "hook-sub-wf",
                "workspacePaths": [proj_dir.display().to_string()],
                "hookEventName": "PreToolUse",
                "toolCall": {
                    "name": "run_command",
                    "args": { "BypassSandbox": true, "CommandLine": "cargo test" }
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(next_hook.status, 200);
    assert_eq!(next_hook.json()["decision"], "allow");

    // Persisted AutoApprove snapshot (`GET /api/state`) MUST remain clean (`sessions` empty)!
    let state_json = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    assert_eq!(state_json["autoApprove"]["sessions"], json!({}));

    drop(ws);
    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn stop_subagent_and_parent_clear_acp_pending_permissions_synchronously() {
    let _env_lock = LS_ENV_LOCK.lock().await;
    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let _ls_guard = LsEnvGuard::set(&format!("127.0.0.1:{closed_port}"), "unused-csrf");

    let temp = TempDir::new("sync-clear-acp-perms");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_dir = temp.path().join("repos").join("ProjSyncClear");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let ws_uri = serde_json::to_string(&vec![format!("file://{}", proj_dir.display())]).unwrap();

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let sql = format!(
        "INSERT INTO conversation_summaries VALUES ('parent-race-1', 'Parent Race 1', '{ws_uri}', 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 1, 0, {now_ms});\n\
         INSERT INTO conversation_summaries VALUES ('sub-race-1', 'Sub Race 1', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'parent-race-1', 1, 0, 0, {now_ms});\n\
         INSERT INTO conversation_summaries VALUES ('parent-race-2', 'Parent Race 2', '{ws_uri}', 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 1, 0, {});\n\
         INSERT INTO conversation_summaries VALUES ('sub-race-2', 'Sub Race 2', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'parent-race-2', 1, 0, 0, {});\n",
        now_ms - 50,
        now_ms - 50,
    );
    seed_antigravity_summaries_db(&paths.antigravity_summaries_db, &sql);

    let store =
        Arc::new(SettingsStore::open(temp.path().join(".agent-desk").join("state.db")).unwrap());
    let acp = make_fake_acp("s-race", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let live = Arc::new(RwLock::new(ServerLiveState::default()));
    {
        let mut guard = live.write().unwrap();
        guard.pending_permissions.insert(
            "acp-perm-1".to_string(),
            PendingPermissionInfo {
                id: "acp-perm-1".to_string(),
                session_id: "sub-race-1".to_string(),
                tool_name: "run_command".to_string(),
                summary: "cargo check".to_string(),
                args_json: r#"{"command":"cargo check"}"#.to_string(),
                created_at_ms: now_ms,
                questions: Vec::new(),
                parent_session_id: Some("parent-race-1".to_string()),
                subagent_name: Some("Sub Race 1".to_string()),
            },
        );
        guard.pending_permissions.insert(
            "acp-perm-2".to_string(),
            PendingPermissionInfo {
                id: "acp-perm-2".to_string(),
                session_id: "sub-race-2".to_string(),
                tool_name: "run_command".to_string(),
                summary: "cargo test".to_string(),
                args_json: r#"{"command":"cargo test"}"#.to_string(),
                created_at_ms: now_ms,
                questions: Vec::new(),
                parent_session_id: Some("parent-race-2".to_string()),
                subagent_name: Some("Sub Race 2".to_string()),
            },
        );
    }

    let (ws_tx, _) = broadcast::channel::<WsServerMessage>(16);
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("sync-clear-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };
    let state_fs = Arc::new(agent_desk_core::projectfs::ProjectFsService::new(
        temp.path().to_path_buf(),
    ));
    let state_cloner = Arc::new(agent_desk_core::projectfs::ProjectCloneManager::new(
        agent_desk_core::projectfs::CloneManagerConfig {
            fs: Arc::clone(&state_fs),
            runner: None,
            timeout: None,
            on_complete: None,
            on_change: None,
        },
    ));
    let state_editors = Arc::new(agent_desk_core::editors::EditorManager::new(Arc::new(
        EmptyTestEditorEnv,
    )));
    let state_ui_event_tx = Arc::new(Mutex::new(Vec::new()));
    let state_notifications = Arc::new(agent_desk_server::ServerNotificationHub::new(
        Some(Arc::clone(&store)),
        ws_tx.clone(),
        Arc::clone(&state_ui_event_tx),
        None,
    ));
    let state = Arc::new(AppServerState {
        live_settings: Arc::new(RwLock::new(
            agent_desk_server::LiveServerSettings::from_config(&cfg, None),
        )),
        config: cfg,
        paths,
        acp: Arc::clone(&acp),
        app_info: AppInfo::default(),
        live: Arc::clone(&live),
        ws_tx,
        shutdown_rx,
        keep_awake,
        settings_store: Some(Arc::clone(&store)),
        access_urls: Arc::new(RwLock::new(Vec::new())),
        ui_event_tx: state_ui_event_tx,
        push: None,
        hook_bridge: Arc::new(HookBridge::new(true)),
        auto_approve: make_default_auto_approve(),
        queued_sessions: Arc::new(RwLock::new(HashSet::new())),
        workflow_engine: None,
        automation_engine: None,
        feature_manager: None,
        workspace_file_cache: Arc::new(agent_desk_core::workspace_files::WorkspaceFileCache::new()),
        protected_attachment_ids: Arc::new(RwLock::new(HashSet::new())),
        ls_permissions: Arc::new(agent_desk_server::LsPermissionManager::new()),
        project_fs: state_fs,
        project_cloner: state_cloner,
        editors: state_editors,
        git_forge: None,
        pr_review_runner: None,
        extensions: None,
        notifications: state_notifications,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state);
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let auth_header = ("Authorization", "Bearer sync-clear-pin");

    // Before stopping, both parents surface `waiting_permission` and reject DELETE with 409.
    let initial_state = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    let parent1_before = initial_state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "parent-race-1")
        .unwrap();
    assert_eq!(parent1_before["status"], "waiting_permission");
    assert_eq!(parent1_before["waitingSubagents"], true);

    let del1_before = send_http(
        addr,
        "DELETE",
        "/api/sessions/parent-race-1",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(del1_before.status, 409);
    assert_eq!(del1_before.json()["code"], "session_active");

    let del2_before = send_http(
        addr,
        "DELETE",
        "/api/sessions/parent-race-2",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(del2_before.status, 409);
    assert_eq!(del2_before.json()["code"], "session_active");

    // Stop sub-race-1 directly (without any PermissionResolved event arriving):
    // live.pending_permissions must clear synchronously so GET /api/state -> idle and DELETE -> 200.
    let stop_sub = send_http(
        addr,
        "POST",
        "/api/sessions/parent-race-1/subagents/sub-race-1/stop",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(stop_sub.status, 200, "body={}", stop_sub.body);
    assert_eq!(stop_sub.json()["lsCancelled"], false);

    let state_after_sub = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    let parent1_after = state_after_sub["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "parent-race-1")
        .unwrap();
    assert_eq!(parent1_after["status"], "idle");
    assert_ne!(parent1_after["waitingSubagents"], true);
    assert_eq!(parent1_after["subagents"][0]["status"], "idle");
    assert_ne!(parent1_after["subagents"][0]["hasPendingPermission"], true);

    let sub_msgs = send_http(
        addr,
        "GET",
        "/api/sessions/parent-race-1/subagents/sub-race-1/messages",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(sub_msgs.status, 200, "body={}", sub_msgs.body);
    let sub_msgs_json = sub_msgs.json();
    assert_eq!(sub_msgs_json["subagent"]["status"], "idle");
    assert_ne!(sub_msgs_json["subagent"]["hasPendingPermission"], true);
    assert_eq!(sub_msgs_json["parentSession"]["status"], "idle");
    assert_ne!(sub_msgs_json["parentSession"]["waitingSubagents"], true);

    let del1_after = send_http(
        addr,
        "DELETE",
        "/api/sessions/parent-race-1",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(del1_after.status, 200, "body={}", del1_after.body);

    // Stop parent-race-2 directly: child ACP pending permission clears synchronously too.
    let stop_parent = send_http(
        addr,
        "POST",
        "/api/sessions/parent-race-2/stop",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(stop_parent.status, 200, "body={}", stop_parent.body);

    let state_after_parent = send_http(addr, "GET", "/api/state", &[auth_header], None)
        .await
        .json();
    let parent2_after = state_after_parent["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "parent-race-2")
        .unwrap();
    assert_eq!(parent2_after["status"], "idle");
    assert_ne!(parent2_after["waitingSubagents"], true);
    assert_eq!(parent2_after["subagents"][0]["status"], "idle");
    assert_ne!(parent2_after["subagents"][0]["hasPendingPermission"], true);

    let del2_after = send_http(
        addr,
        "DELETE",
        "/api/sessions/parent-race-2",
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(del2_after.status, 200, "body={}", del2_after.body);
    assert!(live.read().unwrap().pending_permissions.is_empty());

    server_task.abort();
    acp.shutdown();
}

#[tokio::test]
async fn sweep_auto_approve_acp_subagent_permission_emits_resync() {
    let _env_lock = LS_ENV_LOCK.lock().await;
    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let _ls_guard = LsEnvGuard::set(&format!("127.0.0.1:{closed_port}"), "unused-csrf");

    let temp = TempDir::new("sweep-acp-subagent-resync");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj_dir = temp.path().join("repos").join("ProjAcpSubSweep");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let ws_uri = serde_json::to_string(&vec![format!("file://{}", proj_dir.display())]).unwrap();

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let sql = format!(
        "INSERT INTO conversation_summaries VALUES ('acp-parent-live', 'ACP Parent', '{ws_uri}', 'CASCADE_RUN_STATUS_IDLE', 'p1', '', 0, 1, 0, {now_ms});\n\
         INSERT INTO conversation_summaries VALUES ('acp-sub-live', 'ACP Worker', '[]', 'CASCADE_RUN_STATUS_RUNNING', 'p1', 'acp-parent-live', 1, 0, 0, {now_ms});\n",
    );
    seed_antigravity_summaries_db(&paths.antigravity_summaries_db, &sql);

    let acp_cfg = AcpConfig {
        home_dir: None,
        binary_path: Some(PathBuf::from("fake-agy")),
        app_data_dir: "antigravity".to_string(),
        disable_sandbox: true,
        agent_type: AgentType::Antigravity,
        starter: Arc::new(SubagentAcpPermissionStarter),
    };
    let (acp, _rx) = AgentRuntime::new(acp_cfg);
    let acp = Arc::new(acp);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("acp-sweep-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        None,
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer acp-sweep-pin");
    let json_ct = ("Content-Type", "application/json");
    let ui_rx = handle.subscribe_ui_events();

    let mut ws = RawWsClient::connect(addr, "/ws?token=acp-sweep-pin")
        .await
        .expect("ws connect");
    let _hello = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
        .await
        .unwrap();

    let start_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": proj_dir.display().to_string(),
                "prompt": "Trigger ACP subagent permission sweep"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(start_resp.status, 202);

    let perm_ws = read_ws_until(&mut ws, |v| {
        v["type"] == "acpEvent" && v["event"]["kind"] == "permissionRequested"
    })
    .await;
    let perm_id = perm_ws["event"]["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(perm_ws["event"]["data"]["sessionId"], "acp-sub-live");
    assert_eq!(
        perm_ws["event"]["data"]["parentSessionId"],
        "acp-parent-live"
    );

    // Enabling session auto-approve on parent sweeps the ACP subagent permission and must emit
    // WsServerMessage::Resync + ServerUiEvent::WorkspaceMetadataChanged alongside AutoApproveChanged.
    let aa_resp = send_http(
        addr,
        "POST",
        "/api/settings/auto-approve",
        &[auth_header, json_ct],
        Some(r#"{"scope":"session","target":"acp-parent-live","enabled":true}"#),
    )
    .await;
    assert_eq!(aa_resp.status, 200);

    let mut saw_resync = false;
    let mut saw_aa_ws = false;
    let mut saw_perm_resolved = false;
    let mut saw_turn_completed = false;
    let _ = read_ws_until(&mut ws, |v| {
        if v["type"] == "resync" {
            saw_resync = true;
        } else if v["type"] == "autoApproveChanged" {
            saw_aa_ws = true;
        } else if v["type"] == "acpEvent"
            && v["event"]["kind"] == "permissionResolved"
            && v["event"]["data"]["permId"] == perm_id
        {
            saw_perm_resolved = true;
        } else if v["type"] == "acpEvent"
            && v["event"]["kind"] == "turnCompleted"
            && v["event"]["data"]["sessionId"] == "acp-parent-live"
        {
            saw_turn_completed = true;
        }
        saw_resync && saw_aa_ws && saw_perm_resolved && saw_turn_completed
    })
    .await;

    let mut saw_meta_ui = false;
    let mut saw_aa_ui = false;
    while !(saw_meta_ui && saw_aa_ui) {
        match ui_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("expected WorkspaceMetadataChanged + AutoApproveChanged UI events")
        {
            ServerUiEvent::WorkspaceMetadataChanged => saw_meta_ui = true,
            ServerUiEvent::AutoApproveChanged(_) => saw_aa_ui = true,
            _ => {}
        }
    }

    drop(ws);
    handle.shutdown();
    acp.shutdown();
}

fn test_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[tokio::test]
async fn automations_crud_filters_state_snapshot_and_run_history() {
    let temp = TempDir::new("automations-crud");
    let proj_dir = temp.path().join("proj-crud");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let paths = WorkspacePaths::from_home(temp.path());
    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let acp = make_fake_acp("s-aut-unused", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("aut-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth = ("Authorization", "Bearer aut-pin");
    let ct = ("Content-Type", "application/json");

    // Protected route requires the PIN token.
    let unauth = send_http(addr, "GET", "/api/automations", &[], None).await;
    assert_eq!(unauth.status, 401);

    let action_json = json!({
        "kind": "session",
        "sessionMode": "new",
        "workspacePath": proj_dir.display().to_string(),
        "projectName": "ProjCrud",
        "prompt": "run the daily task"
    });

    // 1. POST disabled daily job -> 201 AutomationJob
    let created_disabled = send_http(
        addr,
        "POST",
        "/api/automations",
        &[auth, ct],
        Some(
            &json!({
                "name": "Disabled Daily",
                "enabled": false,
                "autoApprove": false,
                "schedule": { "kind": "daily", "timesOfDay": ["09:00"] },
                "action": action_json,
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(created_disabled.status, 201);
    let disabled_job = created_disabled.json();
    let disabled_id = disabled_job["id"].as_str().unwrap().to_string();
    assert!(disabled_id.starts_with("aut-"));
    assert_eq!(disabled_job["enabled"], false);
    // `importedFromHub` is skip-serialized when false, so a state.db job omits the field.
    assert!(disabled_job.get("importedFromHub").is_none());
    assert_eq!(disabled_job["action"]["projectName"], "ProjCrud");

    // 2. POST enabled one-time job scheduled one hour in the future -> 201 with nextRunAt
    let future_ms = test_now_ms() + 3_600_000;
    let created_enabled = send_http(
        addr,
        "POST",
        "/api/automations",
        &[auth, ct],
        Some(
            &json!({
                "name": "Once Future",
                "enabled": true,
                "schedule": { "kind": "once", "runAt": future_ms },
                "action": action_json,
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(created_enabled.status, 201);
    let enabled_job = created_enabled.json();
    let enabled_id = enabled_job["id"].as_str().unwrap().to_string();
    assert_eq!(enabled_job["enabled"], true);
    // `runAts` are normalized to whole-second precision, so `nextRunAt` floors `future_ms`.
    let expected_next_ms = future_ms.div_euclid(1_000) * 1_000;
    assert_eq!(enabled_job["nextRunAt"], json!(expected_next_ms));

    // 3. GET /api/automations filters by enabled + project (case-insensitive project match)
    let list_disabled = send_http(
        addr,
        "GET",
        "/api/automations?enabled=false&project=projcrud",
        &[auth],
        None,
    )
    .await;
    assert_eq!(list_disabled.status, 200);
    let disabled_jobs = list_disabled.json()["jobs"].as_array().unwrap().clone();
    assert_eq!(disabled_jobs.len(), 1);
    assert_eq!(disabled_jobs[0]["id"], disabled_id);

    let list_enabled = send_http(
        addr,
        "GET",
        "/api/automations?enabled=true&project=ProjCrud",
        &[auth],
        None,
    )
    .await;
    assert_eq!(list_enabled.status, 200);
    let enabled_jobs = list_enabled.json()["jobs"].as_array().unwrap().clone();
    assert_eq!(enabled_jobs.len(), 1);
    assert_eq!(enabled_jobs[0]["id"], enabled_id);

    let list_other_project = send_http(
        addr,
        "GET",
        "/api/automations?project=DoesNotExist",
        &[auth],
        None,
    )
    .await;
    assert_eq!(list_other_project.status, 200);
    assert!(
        list_other_project.json()["jobs"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    let bad_enabled = send_http(addr, "GET", "/api/automations?enabled=maybe", &[auth], None).await;
    assert_eq!(bad_enabled.status, 400);

    // 4. GET /api/automations/{id} returns job + runs
    let get_one = send_http(
        addr,
        "GET",
        &format!("/api/automations/{disabled_id}"),
        &[auth],
        None,
    )
    .await;
    assert_eq!(get_one.status, 200);
    assert_eq!(get_one.json()["job"]["id"], disabled_id);
    assert!(get_one.json()["runs"].as_array().unwrap().is_empty());

    let get_missing = send_http(addr, "GET", "/api/automations/aut_missing", &[auth], None).await;
    assert_eq!(get_missing.status, 404);
    assert_eq!(get_missing.json()["code"], "automation_not_found");

    // 5. PATCH /api/automations/{id} renames the job
    let patched = send_http(
        addr,
        "PATCH",
        &format!("/api/automations/{disabled_id}"),
        &[auth, ct],
        Some(r#"{"name":"Renamed Disabled"}"#),
    )
    .await;
    assert_eq!(patched.status, 200);
    assert_eq!(patched.json()["name"], "Renamed Disabled");
    assert_eq!(patched.json()["enabled"], false);

    // 6. GET /api/automations/runs?jobId=&limit= returns run history (empty so far)
    let runs = send_http(
        addr,
        "GET",
        &format!("/api/automations/runs?jobId={disabled_id}&limit=10"),
        &[auth],
        None,
    )
    .await;
    assert_eq!(runs.status, 200);
    assert!(runs.json()["runs"].as_array().unwrap().is_empty());

    let bad_limit = send_http(
        addr,
        "GET",
        "/api/automations/runs?limit=abc",
        &[auth],
        None,
    )
    .await;
    assert_eq!(bad_limit.status, 400);

    // 7. GET /api/state exposes automationJobs + automationRuns
    let state = send_http(addr, "GET", "/api/state", &[auth], None).await;
    assert_eq!(state.status, 200);
    let state_json = state.json();
    let state_jobs = state_json["automationJobs"].as_array().unwrap();
    assert!(
        state_jobs
            .iter()
            .any(|j| j["id"] == disabled_id && j["name"] == "Renamed Disabled")
    );
    assert!(
        state_jobs
            .iter()
            .any(|j| j["id"] == enabled_id && j["enabled"] == true)
    );
    assert!(state_json["automationRuns"].is_array());

    // 8. DELETE /api/automations/{id} -> 200 {ok:true}; subsequent GET -> 404
    let deleted = send_http(
        addr,
        "DELETE",
        &format!("/api/automations/{disabled_id}"),
        &[auth],
        None,
    )
    .await;
    assert_eq!(deleted.status, 200);
    assert_eq!(deleted.json()["ok"], true);

    let get_deleted = send_http(
        addr,
        "GET",
        &format!("/api/automations/{disabled_id}"),
        &[auth],
        None,
    )
    .await;
    assert_eq!(get_deleted.status, 404);

    let delete_again = send_http(
        addr,
        "DELETE",
        &format!("/api/automations/{disabled_id}"),
        &[auth],
        None,
    )
    .await;
    assert_eq!(delete_again.status, 404);
    assert_eq!(delete_again.json()["code"], "automation_not_found");

    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn delete_session_blocked_by_active_automation_and_allowed_when_disabled_or_stale_hub_run() {
    let temp = TempDir::new("automation-session-guard");
    let proj_dir = temp.path().join("proj-guard");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let paths = WorkspacePaths::from_home(temp.path());

    // Seed read-only hub.db with a project + an idle session.
    {
        let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
        hub_store
            .set_kv(
                "project",
                "p-guard",
                &json!({
                    "id": "p-guard",
                    "name": "ProjGuard",
                    "path": proj_dir.display().to_string(),
                    "nodeId": "n1",
                    "source": "local"
                })
                .to_string(),
            )
            .unwrap();
        hub_store
            .set_kv(
                "session",
                "s-guard-1",
                &json!({
                    "id": "s-guard-1",
                    "agentType": "antigravity",
                    "workspacePath": proj_dir.display().to_string(),
                    "projectName": "ProjGuard",
                    "title": "Guarded Session",
                    "status": "idle",
                    "updatedAt": test_now_ms()
                })
                .to_string(),
            )
            .unwrap();
    }

    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let acp = make_fake_acp("s-guard-acp", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths.clone(),
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let ct = ("Content-Type", "application/json");

    let future_ms = test_now_ms() + 3_600_000;
    let created = send_http(
        addr,
        "POST",
        "/api/automations",
        &[ct],
        Some(
            &json!({
                "name": "Guard Job",
                "enabled": true,
                "schedule": { "kind": "once", "runAt": future_ms },
                "action": {
                    "kind": "session",
                    "sessionMode": "existing",
                    "sessionId": "s-guard-1",
                    "prompt": "ping the session"
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(created.status, 201);
    let job_id = created.json()["id"].as_str().unwrap().to_string();

    // Enabled automation targeting the session blocks deletion with 409 session_in_automation.
    let blocked = send_http(addr, "DELETE", "/api/sessions/s-guard-1", &[], None).await;
    assert_eq!(blocked.status, 409);
    assert_eq!(blocked.json()["code"], "session_in_automation");
    assert!(
        blocked.json()["error"]
            .as_str()
            .unwrap()
            .contains("Guard Job")
    );

    // Disabling the job releases the guard.
    let disabled = send_http(
        addr,
        "PATCH",
        &format!("/api/automations/{job_id}"),
        &[ct],
        Some(r#"{"enabled":false}"#),
    )
    .await;
    assert_eq!(disabled.status, 200);
    assert_eq!(disabled.json()["enabled"], false);

    // A stale `dispatching` run left behind in read-only hub.db must NOT block deletion.
    {
        let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
        hub_store
            .set_kv(
                "automation_run",
                "aut-run-stale-1",
                &json!({
                    "id": "aut-run-stale-1",
                    "jobId": job_id,
                    "jobName": "Guard Job",
                    "triggerSource": "schedule",
                    "status": "dispatching",
                    "actionKind": "session",
                    "sessionId": "s-guard-1",
                    "startedAt": test_now_ms()
                })
                .to_string(),
            )
            .unwrap();
    }

    // The stale hub run is coerced to failed in API reads.
    let runs = send_http(
        addr,
        "GET",
        &format!("/api/automations/runs?jobId={job_id}"),
        &[],
        None,
    )
    .await;
    assert_eq!(runs.status, 200);
    let stale_run = runs.json()["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "aut-run-stale-1")
        .cloned()
        .expect("stale hub run should be listed");
    assert_eq!(stale_run["status"], "failed");

    let deleted = send_http(addr, "DELETE", "/api/sessions/s-guard-1", &[], None).await;
    assert_eq!(deleted.status, 200);
    assert_eq!(deleted.json()["ok"], true);

    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn run_now_rejects_legacy_non_antigravity_hub_job_with_400_unsupported_agent() {
    let temp = TempDir::new("automation-legacy-opencode");
    let proj_dir = temp.path().join("proj-legacy");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let paths = WorkspacePaths::from_home(temp.path());

    // Seed a legacy Go hub.db automation job targeting OpenCode.
    {
        let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
        hub_store
            .set_kv(
                "automation_job",
                "aut-legacy-oc",
                &json!({
                    "id": "aut-legacy-oc",
                    "name": "Legacy OpenCode Job",
                    "enabled": true,
                    "autoApprove": false,
                    "triggerKind": "schedule",
                    "schedule": { "kind": "daily", "timesOfDay": ["08:00"] },
                    "action": {
                        "kind": "session",
                        "sessionMode": "new",
                        "workspacePath": proj_dir.display().to_string(),
                        "projectName": "ProjLegacy",
                        "agentType": "opencode",
                        "prompt": "legacy prompt"
                    },
                    "createdAt": 1_700_000_000_000_i64,
                    "updatedAt": 1_700_000_000_000_i64
                })
                .to_string(),
            )
            .unwrap();
    }

    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let acp = make_fake_acp("s-legacy-acp", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();

    // Legacy hub.db jobs surface as disabled + importedFromHub.
    let list = send_http(addr, "GET", "/api/automations", &[], None).await;
    assert_eq!(list.status, 200);
    let jobs = list.json()["jobs"].as_array().unwrap().clone();
    let legacy = jobs
        .iter()
        .find(|j| j["id"] == "aut-legacy-oc")
        .cloned()
        .expect("legacy hub job should be listed");
    assert_eq!(legacy["enabled"], false);
    assert_eq!(legacy["importedFromHub"], true);

    // Run Now is rejected synchronously with 400 unsupported_agent and creates no run.
    let run_now = send_http(
        addr,
        "POST",
        "/api/automations/aut-legacy-oc/run",
        &[("Content-Type", "application/json")],
        None,
    )
    .await;
    assert_eq!(run_now.status, 400);
    assert_eq!(run_now.json()["code"], "unsupported_agent");

    let runs = send_http(
        addr,
        "GET",
        "/api/automations/runs?jobId=aut-legacy-oc",
        &[],
        None,
    )
    .await;
    assert_eq!(runs.status, 200);
    assert!(runs.json()["runs"].as_array().unwrap().is_empty());

    // The rejected run must not have materialized the hub job into state.db.
    let get_job = send_http(addr, "GET", "/api/automations/aut-legacy-oc", &[], None).await;
    assert_eq!(get_job.status, 200);
    assert_eq!(get_job.json()["job"]["importedFromHub"], true);

    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn dynamic_auto_approve_merges_workflow_and_automation_transient_sessions() {
    let temp = TempDir::new("automation-transient-aa");
    let proj_dir = temp.path().join("proj-aa");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let paths = WorkspacePaths::from_home(temp.path());
    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let (acp, harness) = make_controllable_acp("s-aut-aa", "done", false);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let ct = ("Content-Type", "application/json");

    // Create a real session through the fake ACP and wait until it is idle.
    let started = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[ct],
        Some(
            &json!({
                "workspacePath": proj_dir.display().to_string(),
                "prompt": "warm up"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(started.status, 202);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let state = send_http(addr, "GET", "/api/state", &[], None).await;
        assert_eq!(state.status, 200);
        let idle = state.json()["sessions"].as_array().is_some_and(|arr| {
            arr.iter()
                .any(|s| s["id"] == "s-aut-aa" && s["status"] == "idle")
        });
        if idle {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "session s-aut-aa never became idle"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Existing-session automation job with autoApprove = true (disabled; manual Run Now).
    let created = send_http(
        addr,
        "POST",
        "/api/automations",
        &[ct],
        Some(
            &json!({
                "name": "Auto Approve Ping",
                "enabled": false,
                "autoApprove": true,
                "schedule": { "kind": "daily", "timesOfDay": ["09:00"] },
                "action": {
                    "kind": "session",
                    "sessionMode": "existing",
                    "sessionId": "s-aut-aa",
                    "prompt": "auto-approved ping"
                }
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(created.status, 201);
    let job_id = created.json()["id"].as_str().unwrap().to_string();

    // Hold the ACP prompt response so the automation turn stays in-flight.
    harness.set_held(true);
    let run_now = send_http(
        addr,
        "POST",
        &format!("/api/automations/{job_id}/run"),
        &[ct],
        None,
    )
    .await;
    assert_eq!(run_now.status, 202);

    // Wait until the transient auto-approve session is registered by the engine.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if handle
            .automation_engine()
            .transient_auto_approve_sessions()
            .contains("s-aut-aa")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "transient auto-approve for s-aut-aa never registered"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // effective_config merges the transient session; persisted snapshot stays clean.
    let effective = handle.auto_approve().effective_config();
    assert_eq!(effective.sessions.get("s-aut-aa"), Some(&true));
    assert!(
        !handle
            .auto_approve()
            .snapshot()
            .sessions
            .contains_key("s-aut-aa"),
        "transient automation auto-approve must not persist into AutoApproveConfig.sessions"
    );

    // Releasing the held prompt lets TurnCompleted fire -> transient auto-approve is revoked.
    harness.set_held(false);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if !handle
            .automation_engine()
            .transient_auto_approve_sessions()
            .contains("s-aut-aa")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "transient auto-approve for s-aut-aa was not revoked after TurnCompleted"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !handle
            .auto_approve()
            .effective_config()
            .sessions
            .contains_key("s-aut-aa")
    );

    handle.shutdown();
    acp.shutdown();
}

// ---------------------------------------------------------------------------
// Stage 2E-1: prompt attachments & workspace @-mention files
// ---------------------------------------------------------------------------

/// Fake ACP starter that hands out sequential session IDs (`<prefix>-1`,
/// `<prefix>-2`, ...) so multi-session attachment flows stay deterministic.
struct SequentialAcpStarter {
    prefix: String,
    counter: Arc<AtomicUsize>,
    reply_text: String,
}

impl AcpStarter for SequentialAcpStarter {
    fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
        let prefix = self.prefix.clone();
        let counter = Arc::clone(&self.counter);
        let reply_text = self.reply_text.clone();
        let out_tx_shutdown = out_tx.clone();
        let shutdown_guard: Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>> =
            Arc::new(Mutex::new(Some(out_tx_shutdown)));
        let shutdown_guard_for_cb = Arc::clone(&shutdown_guard);

        std::thread::spawn(move || {
            let mut reader = BufReader::new(PipeReader::new(in_rx));
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let id = msg.get("id").cloned();

                match method {
                    "initialize" => {
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "protocolVersion": 1 }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    "session/new" => {
                        if let Some(id) = id {
                            let session_id = format!(
                                "{}-{}",
                                prefix,
                                counter.fetch_add(1, Ordering::SeqCst) + 1
                            );
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "sessionId": session_id,
                                    "models": {
                                        "availableModels": [
                                            { "modelId": "claude-sonnet", "name": "Claude Sonnet" }
                                        ],
                                        "currentModelId": "claude-sonnet"
                                    }
                                }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    "session/prompt" => {
                        let sid = msg
                            .pointer("/params/sessionId")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let notif = json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": sid,
                                "update": {
                                    "sessionUpdate": "agent_message_chunk",
                                    "content": { "type": "text", "text": reply_text }
                                }
                            }
                        });
                        let _ = out_tx.send(format!("{notif}\n").into_bytes());
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "end_turn" }
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                    _ => {
                        if let Some(id) = id {
                            let resp = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {}
                            });
                            let _ = out_tx.send(format!("{resp}\n").into_bytes());
                        }
                    }
                }
            }
            if let Ok(mut guard) = shutdown_guard.lock() {
                guard.take();
            }
        });

        Ok(AcpTransport {
            stdin: Box::new(PipeWriter { tx: in_tx }),
            stdout: Box::new(PipeReader::new(out_rx)),
            stderr: Some(Box::new(Cursor::new(Vec::<u8>::new()))),
            pid: None,
            shutdown: Box::new(move || {
                if let Ok(mut guard) = shutdown_guard_for_cb.lock() {
                    guard.take();
                }
            }),
        })
    }
}

fn make_sequential_fake_acp(
    prefix: &str,
    reply_text: &str,
) -> (Arc<AgentRuntime>, Arc<AtomicUsize>) {
    let counter = Arc::new(AtomicUsize::new(0));
    let cfg = AcpConfig {
        home_dir: None,
        binary_path: Some(PathBuf::from("fake-agy")),
        app_data_dir: "antigravity".to_string(),
        disable_sandbox: true,
        agent_type: AgentType::Antigravity,
        starter: Arc::new(SequentialAcpStarter {
            prefix: prefix.to_string(),
            counter: Arc::clone(&counter),
            reply_text: reply_text.to_string(),
        }),
    };
    let (mgr, _rx) = AgentRuntime::new(cfg);
    (Arc::new(mgr), counter)
}

fn png_fixture() -> Vec<u8> {
    let mut data = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    data.extend_from_slice(&[
        0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0,
    ]);
    data
}

fn build_multipart_upload(boundary: &str, disposition_params: &str, data: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"file\"; {disposition_params}\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

async fn upload_attachment_http(
    addr: SocketAddr,
    boundary: &str,
    disposition_params: &str,
    data: &[u8],
) -> HttpResponse {
    let body = build_multipart_upload(boundary, disposition_params, data);
    let content_type = format!("multipart/form-data; boundary={boundary}");
    send_http_bytes(
        addr,
        "POST",
        "/api/attachments",
        &[("Content-Type", content_type.as_str())],
        Some(&body),
    )
    .await
}

async fn wait_session_status(addr: SocketAddr, sid: &str, wanted: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let resp = send_http(addr, "GET", "/api/state", &[], None).await;
        let state = resp.json();
        let found = state
            .get("sessions")
            .and_then(Value::as_array)
            .map(|sessions| {
                sessions.iter().any(|s| {
                    s.get("id").and_then(Value::as_str) == Some(sid)
                        && s.get("status").and_then(Value::as_str) == Some(wanted)
                })
            })
            .unwrap_or(false);
        if found {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "session {sid} never reached status {wanted}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn transcript_line(step_index: i64, source: &str, kind: &str, content: &str) -> String {
    serde_json::to_string(&json!({
        "step_index": step_index,
        "source": source,
        "type": kind,
        "content": content,
    }))
    .unwrap()
}

fn user_transcript_line(step_index: i64, dispatched_content: &str) -> String {
    transcript_line(
        step_index,
        "USER_EXPLICIT",
        "USER_INPUT",
        &format!("<USER_REQUEST>{dispatched_content}</USER_REQUEST>"),
    )
}

fn assistant_transcript_line(step_index: i64, content: &str) -> String {
    transcript_line(step_index, "MODEL", "PLANNER_RESPONSE", content)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attachment_upload_content_delete_and_hub_fallback() {
    let temp = TempDir::new("attachments-api");
    let home = temp.path().to_path_buf();
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let store_path = temp.path().join(".agent-desk").join("state.db");
    std::fs::create_dir_all(store_path.parent().unwrap()).unwrap();
    let store = Arc::new(SettingsStore::open(store_path.clone()).unwrap());
    let paths = WorkspacePaths::from_home(&home);

    // Seed a legacy hub.db attachment record + file (read-only fallback path).
    let hub_db_path = paths.hub_db.clone();
    std::fs::create_dir_all(hub_db_path.parent().unwrap()).unwrap();
    let hub_store = SettingsStore::open(hub_db_path.clone()).unwrap();
    let hub_id = "att-hub-legacy-1";
    let hub_png = png_fixture();
    let hub_dir = hub_db_path
        .parent()
        .unwrap()
        .join("attachments")
        .join(hub_id);
    std::fs::create_dir_all(&hub_dir).unwrap();
    let hub_file = hub_dir.join("legacy.png");
    std::fs::write(&hub_file, &hub_png).unwrap();
    let hub_record = json!({
        "attachment": {
            "id": hub_id,
            "kind": "upload",
            "name": "legacy.png",
            "relPath": "",
            "mimeType": "image/png",
            "sizeBytes": hub_png.len(),
            "isImage": true,
        },
        "diskPath": hub_file.display().to_string(),
        "status": "draft",
        "sessionId": "",
        "workflowRunId": "",
        "createdAt": "2026-12-01T10:00:00Z",
    });
    hub_store
        .set_kv("attachment", hub_id, &hub_record.to_string())
        .unwrap();

    let acp = make_fake_acp("s-unused", "ok");
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: None,
        allowed_roots: Some(vec![temp.path().to_path_buf()]),
        home_dir: Some(home.clone()),
        ..Default::default()
    };
    let (keep_awake, _) = make_fake_keep_awake();
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();

    // 1. PNG upload with RFC 5987 filename* (Vietnamese name round-trips).
    let png = png_fixture();
    let resp = upload_attachment_http(
        addr,
        "bnd-png",
        "filename*=UTF-8''%E1%BA%A3nh%20ch%E1%BB%A5p.png",
        &png,
    )
    .await;
    assert_eq!(resp.status, 201, "body: {}", resp.body);
    let att = resp.json();
    assert_eq!(att["name"], "ảnh chụp.png");
    assert_eq!(att["kind"], "upload");
    assert_eq!(att["isImage"], true);
    assert_eq!(att["mimeType"], "image/png");
    let png_id = att["id"].as_str().unwrap().to_string();
    assert!(png_id.starts_with("att-"));

    // 2. Content round-trip: verified raster image served inline.
    let resp = send_http(
        addr,
        "GET",
        &format!("/api/attachments/{png_id}/content"),
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body_bytes, png);
    assert_eq!(
        resp.header_values("content-type")
            .first()
            .copied()
            .unwrap_or(""),
        "image/png"
    );
    let disposition = resp
        .header_values("content-disposition")
        .first()
        .copied()
        .unwrap_or("")
        .to_string();
    assert!(disposition.starts_with("inline;"), "got: {disposition}");
    assert!(disposition.contains("filename*=UTF-8''"));
    assert_eq!(
        resp.header_values("x-content-type-options")
            .first()
            .copied()
            .unwrap_or(""),
        "nosniff"
    );

    // 3. SVG upload is accepted as plain text but never served inline.
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#;
    let resp = upload_attachment_http(addr, "bnd-svg", "filename=\"icon.svg\"", svg).await;
    assert_eq!(resp.status, 201, "body: {}", resp.body);
    let svg_att = resp.json();
    assert_eq!(svg_att["isImage"], false);
    assert_eq!(svg_att["mimeType"], "text/plain; charset=utf-8");
    let svg_id = svg_att["id"].as_str().unwrap().to_string();

    let resp = send_http(
        addr,
        "GET",
        &format!("/api/attachments/{svg_id}/content"),
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body_bytes, svg.to_vec());
    assert_eq!(
        resp.header_values("content-type")
            .first()
            .copied()
            .unwrap_or(""),
        "text/plain; charset=utf-8"
    );
    let disposition = resp
        .header_values("content-disposition")
        .first()
        .copied()
        .unwrap_or("")
        .to_string();
    assert!(disposition.starts_with("attachment;"), "got: {disposition}");

    // 4. Oversized body exceeds the multipart ceiling -> 413 attachment_too_large.
    let huge = vec![b'A'; 10 * 1024 * 1024 + 512 * 1024];
    let resp = upload_attachment_http(addr, "bnd-huge", "filename=\"big.bin.txt\"", &huge).await;
    assert_eq!(resp.status, 413, "body: {}", resp.body);
    assert_eq!(resp.json()["code"], "attachment_too_large");

    // 5. Disallowed types are rejected: non-image bytes under a raster
    //    extension are refused outright, and blocked binary magic is refused.
    let fake_png_name = upload_attachment_http(
        addr,
        "bnd-fake",
        "filename=\"fake.png\"",
        b"not an image at all",
    )
    .await;
    assert_eq!(fake_png_name.status, 400, "body: {}", fake_png_name.body);
    assert_eq!(fake_png_name.json()["code"], "unsupported_attachment_type");

    let pdf =
        upload_attachment_http(addr, "bnd-pdf", "filename=\"doc.pdf\"", b"%PDF-1.4 fake").await;
    assert_eq!(pdf.status, 400, "body: {}", pdf.body);
    assert_eq!(pdf.json()["code"], "unsupported_attachment_type");

    // 6. Malformed multipart -> 400.
    let resp = send_http_bytes(
        addr,
        "POST",
        "/api/attachments",
        &[("Content-Type", "application/json")],
        Some(b"{}"),
    )
    .await;
    assert_eq!(resp.status, 400);

    // 7. Hub fallback serves the legacy record read-only.
    let resp = send_http(
        addr,
        "GET",
        &format!("/api/attachments/{hub_id}/content"),
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 200, "body: {}", resp.body);
    assert_eq!(resp.body_bytes, hub_png);
    assert_eq!(
        resp.header_values("content-type")
            .first()
            .copied()
            .unwrap_or(""),
        "image/png"
    );

    // 8. Missing attachment -> 404 attachment_not_found.
    let resp = send_http(
        addr,
        "GET",
        "/api/attachments/att-does-not-exist/content",
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 404);
    assert_eq!(resp.json()["code"], "attachment_not_found");

    // 9. Draft delete succeeds; content then 404s.
    let resp = send_http(
        addr,
        "DELETE",
        &format!("/api/attachments/{svg_id}"),
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 200, "body: {}", resp.body);
    assert_eq!(resp.json()["ok"], true);
    let resp = send_http(
        addr,
        "GET",
        &format!("/api/attachments/{svg_id}/content"),
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 404);

    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn startup_orphan_sweep_removes_old_draft_attachments() {
    let temp = TempDir::new("att-startup-sweep");
    let home = temp.path().to_path_buf();
    let store_path = temp.path().join(".agent-desk").join("state.db");
    std::fs::create_dir_all(store_path.parent().unwrap()).unwrap();
    let store = Arc::new(SettingsStore::open(store_path).unwrap());
    let paths = WorkspacePaths::from_home(&home);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;

    // Draft older than the 24h orphan threshold is swept at startup;
    // a fresh draft must survive.
    let old = save_uploaded_attachment(&store, "old.txt", b"old", now_ms - 25 * 3_600_000).unwrap();
    let fresh = save_uploaded_attachment(&store, "fresh.txt", b"fresh", now_ms).unwrap();

    let acp = make_fake_acp("s-sweep", "ok");
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: None,
        allowed_roots: Some(vec![temp.path().to_path_buf()]),
        home_dir: Some(home.clone()),
        ..Default::default()
    };
    let (keep_awake, _) = make_fake_keep_awake();
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    // The startup sweep runs before the server reports ready.
    assert!(
        get_attachment_record(&store, &old.attachment.id)
            .unwrap()
            .is_none(),
        "old draft attachment should be swept at startup"
    );
    assert!(
        get_attachment_record(&store, &fresh.attachment.id)
            .unwrap()
            .is_some(),
        "fresh draft attachment should survive the startup sweep"
    );

    handle.shutdown();
    acp.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_files_listing_and_image_endpoint_enforce_containment() {
    let temp = TempDir::new("workspace-files-api");
    let home = temp.path().to_path_buf();
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(repo.join("assets")).unwrap();
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(repo.join("src").join("main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(repo.join("README.md"), "# demo\n").unwrap();
    std::fs::write(repo.join(".env.local"), "SECRET=1\n").unwrap();
    std::fs::write(repo.join(".env.example"), "SECRET=\n").unwrap();
    let certs = repo.join("certs");
    std::fs::create_dir_all(&certs).unwrap();
    std::fs::write(certs.join("dev.key"), "KEY\n").unwrap();
    std::fs::write(repo.join("id_rsa"), "KEY\n").unwrap();
    std::fs::write(repo.join(".git").join("config"), "git\n").unwrap();
    std::fs::write(repo.join("assets").join("logo.png"), png_fixture()).unwrap();
    std::fs::write(
        repo.join("assets").join("pic.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>",
    )
    .unwrap();
    std::fs::write(temp.path().join("outside.png"), png_fixture()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        temp.path().join("outside.png"),
        repo.join("assets").join("link.png"),
    )
    .unwrap();

    let store_path = temp.path().join(".agent-desk").join("state.db");
    std::fs::create_dir_all(store_path.parent().unwrap()).unwrap();
    let store = Arc::new(SettingsStore::open(store_path.clone()).unwrap());
    let paths = WorkspacePaths::from_home(&home);

    let acp = make_fake_acp("s-ws", "ok");
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: None,
        allowed_roots: Some(vec![temp.path().to_path_buf()]),
        home_dir: Some(home.clone()),
        ..Default::default()
    };
    let (keep_awake, _) = make_fake_keep_awake();
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let repo_str = repo.to_string_lossy().into_owned();

    // Missing both workspacePath and sessionId -> 400.
    let resp = send_http(addr, "GET", "/api/workspace-files", &[], None).await;
    assert_eq!(resp.status, 400);

    // Secret files are excluded from discovery; .env.example is allowed.
    let resp = send_http(
        addr,
        "GET",
        &format!(
            "/api/workspace-files?workspacePath={}",
            urlencoding(&repo_str)
        ),
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 200, "body: {}", resp.body);
    let files = resp.json()["files"].as_array().unwrap().clone();
    let rels: Vec<&str> = files.iter().filter_map(|f| f["relPath"].as_str()).collect();
    assert!(rels.contains(&".env.example"), "rels: {rels:?}");
    assert!(!rels.contains(&".env.local"), "rels: {rels:?}");
    assert!(
        !rels.iter().any(|r| r.contains("dev.key")),
        "rels: {rels:?}"
    );
    assert!(!rels.iter().any(|r| r.contains("id_rsa")), "rels: {rels:?}");
    assert!(!rels.iter().any(|r| r.contains(".git")), "rels: {rels:?}");
    assert!(!rels.contains(&"link.png"), "rels: {rels:?}");

    // Query filtering + image flag.
    let resp = send_http(
        addr,
        "GET",
        &format!(
            "/api/workspace-files?workspacePath={}&q=logo",
            urlencoding(&repo_str)
        ),
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 200);
    let files = resp.json()["files"].as_array().unwrap().clone();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["relPath"], "assets/logo.png");
    assert_eq!(files[0]["isImage"], true);
    assert_eq!(files[0]["mimeType"], "image/png");

    // sessionId resolution: create a session then query by sessionId.
    let resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[("Content-Type", "application/json")],
        Some(
            json!({ "workspacePath": repo_str, "prompt": "hi" })
                .to_string()
                .as_str(),
        ),
    )
    .await;
    assert_eq!(resp.status, 202, "body: {}", resp.body);
    wait_session_status(addr, "s-ws", "idle").await;
    let resp = send_http(
        addr,
        "GET",
        "/api/workspace-files?sessionId=s-ws&q=main.rs",
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 200, "body: {}", resp.body);
    let files = resp.json()["files"].as_array().unwrap().clone();
    assert!(
        files.iter().any(|f| f["relPath"] == "src/main.rs"),
        "files: {files:?}"
    );

    // Unknown sessionId -> 404.
    let resp = send_http(
        addr,
        "GET",
        "/api/workspace-files?sessionId=nope",
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 404);

    // Image content endpoint serves verified raster inline.
    let resp = send_http(
        addr,
        "GET",
        &format!(
            "/api/workspace-files/content?workspacePath={}&relPath=assets/logo.png",
            urlencoding(&repo_str)
        ),
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 200, "body: {}", resp.body);
    assert_eq!(resp.body_bytes, png_fixture());
    assert_eq!(
        resp.header_values("content-type")
            .first()
            .copied()
            .unwrap_or(""),
        "image/png"
    );
    assert!(
        resp.header_values("content-disposition")
            .first()
            .copied()
            .unwrap_or("")
            .starts_with("inline;")
    );
    assert_eq!(
        resp.header_values("cache-control")
            .first()
            .copied()
            .unwrap_or(""),
        "private, no-cache"
    );

    // SVG, traversal, secrets, and symlink escapes are all rejected.
    for (label, rel) in [
        ("svg", "assets/pic.svg"),
        ("traversal", "../outside.png"),
        ("secret-env", ".env.local"),
        ("symlink-escape", "assets/link.png"),
        ("missing", "assets/nope.png"),
    ] {
        let resp = send_http(
            addr,
            "GET",
            &format!(
                "/api/workspace-files/content?workspacePath={}&relPath={}",
                urlencoding(&repo_str),
                urlencoding(rel)
            ),
            &[],
            None,
        )
        .await;
        match label {
            "svg" => assert_eq!(resp.status, 400, "{label}: {}", resp.body),
            "missing" => assert_eq!(resp.status, 404, "{label}: {}", resp.body),
            _ => assert_eq!(resp.status, 403, "{label}: {}", resp.body),
        }
    }

    handle.shutdown();
    acp.shutdown();
}

fn urlencoding(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | '/') {
                c.to_string()
            } else {
                let mut buf = [0u8; 4];
                c.encode_utf8(&mut buf)
                    .bytes()
                    .map(|b| format!("%{b:02X}"))
                    .collect()
            }
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_create_prompt_branch_rehydrate_and_delete_cleanup() {
    let temp = TempDir::new("attachments-session-flow");
    let home = temp.path().to_path_buf();
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    std::fs::write(repo.join("docs").join("guide.txt"), "guide contents\n").unwrap();
    let store_path = temp.path().join(".agent-desk").join("state.db");
    std::fs::create_dir_all(store_path.parent().unwrap()).unwrap();
    let store = Arc::new(SettingsStore::open(store_path.clone()).unwrap());
    let paths = WorkspacePaths::from_home(&home);
    let attachments_dir = store.attachments_dir();

    let (acp, _counter) = make_sequential_fake_acp("s-att", "ack");
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: None,
        allowed_roots: Some(vec![temp.path().to_path_buf()]),
        home_dir: Some(home.clone()),
        ..Default::default()
    };
    let (keep_awake, _) = make_fake_keep_awake();
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths.clone(),
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let repo_str = repo.to_string_lossy().into_owned();

    // --- Upload attachment 1 (image) -------------------------------------
    let resp = upload_attachment_http(addr, "b1", "filename=\"pixel.png\"", &png_fixture()).await;
    assert_eq!(resp.status, 201, "body: {}", resp.body);
    let att1_json = resp.json();
    let att1_id = att1_json["id"].as_str().unwrap().to_string();
    let att1_typed: PromptAttachment = serde_json::from_value(att1_json.clone()).unwrap();

    // --- POST /api/sessions with empty prompt + attachment -----------------
    let resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[("Content-Type", "application/json")],
        Some(
            json!({
                "workspacePath": repo_str,
                "prompt": "",
                "attachments": [att1_json.clone()],
            })
            .to_string()
            .as_str(),
        ),
    )
    .await;
    assert_eq!(resp.status, 202, "body: {}", resp.body);
    wait_session_status(addr, "s-att-1", "idle").await;

    // Bound uploads reject DELETE with 409 attachment_bound.
    let resp = send_http(
        addr,
        "DELETE",
        &format!("/api/attachments/{att1_id}"),
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 409, "body: {}", resp.body);
    assert_eq!(resp.json()["code"], "attachment_bound");

    // Synthetic session title falls back to the attachment name.
    let state = send_http(addr, "GET", "/api/state", &[], None).await.json();
    let sess1 = state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "s-att-1")
        .cloned()
        .expect("s-att-1 should exist");
    assert_eq!(sess1["title"], "pixel.png");

    // Seed transcript: user msg carries the dispatched ACP text.
    let resolved1 = vec![ResolvedPromptAttachment {
        attachment: att1_typed.clone(),
        abs_path: PathBuf::new(),
    }];
    let dispatched1 = build_acp_prompt_text("", &resolved1);
    assert_eq!(dispatched1, EMPTY_ATTACHMENT_PROMPT_FALLBACK);
    write_brain_transcript(
        &paths,
        "s-att-1",
        &[
            user_transcript_line(1, &dispatched1),
            assistant_transcript_line(2, "ack one"),
        ],
    );

    // Messages rehydrate: user msg gets the attachment + clean (empty) content.
    let resp = send_http(
        addr,
        "GET",
        "/api/sessions/s-att-1/messages?limit=200",
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 200, "body: {}", resp.body);
    let msgs = resp.json()["messages"].as_array().unwrap().clone();
    let user1 = msgs
        .iter()
        .find(|m| m["role"] == "user" && m["stepIndex"] == 1)
        .expect("user msg step 1");
    assert_eq!(user1["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(user1["attachments"][0]["id"], att1_id);
    assert_eq!(user1["content"], "");

    // --- POST /api/sessions/{id}/prompt with upload + workspace file ------
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    std::fs::write(repo.join("docs").join("guide.txt"), "guide contents\n").unwrap();
    let resp = upload_attachment_http(addr, "b2", "filename=\"second.png\"", &png_fixture()).await;
    assert_eq!(resp.status, 201, "body: {}", resp.body);
    let att2_json = resp.json();
    let att2_id = att2_json["id"].as_str().unwrap().to_string();
    let att2_typed: PromptAttachment = serde_json::from_value(att2_json.clone()).unwrap();
    let ws_att_json = json!({
        "id": "ws-guide-1",
        "kind": "workspace",
        "name": "guide.txt",
        "relPath": "docs/guide.txt",
        "mimeType": "",
        "sizeBytes": 0,
        "isImage": false,
    });

    let resp = send_http(
        addr,
        "POST",
        "/api/sessions/s-att-1/prompt",
        &[("Content-Type", "application/json")],
        Some(
            json!({
                "prompt": "",
                "attachments": [att2_json.clone(), ws_att_json.clone()],
            })
            .to_string()
            .as_str(),
        ),
    )
    .await;
    assert_eq!(resp.status, 202, "body: {}", resp.body);
    wait_session_status(addr, "s-att-1", "idle").await;

    let resp = send_http(
        addr,
        "DELETE",
        &format!("/api/attachments/{att2_id}"),
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 409, "body: {}", resp.body);

    // Compute the exact dispatched ACP text the agent received.
    let ws_resolved = ResolvedPromptAttachment {
        attachment: PromptAttachment {
            id: "ws-guide-1".to_string(),
            kind: "workspace".to_string(),
            name: "guide.txt".to_string(),
            rel_path: "docs/guide.txt".to_string(),
            mime_type: "text/plain; charset=utf-8".to_string(),
            size_bytes: 11,
            is_image: false,
        },
        abs_path: repo.join("docs").join("guide.txt"),
    };
    let dispatched2 = build_acp_prompt_text(
        "",
        &[
            ResolvedPromptAttachment {
                attachment: att2_typed.clone(),
                abs_path: PathBuf::new(),
            },
            ws_resolved,
        ],
    );
    assert!(dispatched2.contains("Attached workspace file(s):"));
    assert!(dispatched2.contains("- docs/guide.txt"));

    // Append the second turn to the transcript (rewrite whole file).
    write_brain_transcript(
        &paths,
        "s-att-1",
        &[
            user_transcript_line(1, &dispatched1),
            assistant_transcript_line(2, "ack one"),
            user_transcript_line(3, &dispatched2),
            assistant_transcript_line(4, "ack two"),
        ],
    );

    let resp = send_http(
        addr,
        "GET",
        "/api/sessions/s-att-1/messages?limit=200",
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 200, "body: {}", resp.body);
    let msgs = resp.json()["messages"].as_array().unwrap().clone();
    let user_msgs: Vec<&Value> = msgs.iter().filter(|m| m["role"] == "user").collect();
    assert_eq!(user_msgs.len(), 2, "msgs: {msgs:?}");
    let user3 = user_msgs
        .iter()
        .find(|m| m["stepIndex"] == 3)
        .expect("user msg step 3");
    let atts3 = user3["attachments"].as_array().unwrap();
    assert_eq!(atts3.len(), 2, "atts: {atts3:?}");
    assert!(atts3.iter().any(|a| a["id"] == att2_id));
    assert!(atts3.iter().any(|a| a["relPath"] == "docs/guide.txt"));
    assert_eq!(user3["content"], "");
    // First user message keeps its own binding (no cross-talk).
    let user1_again = user_msgs
        .iter()
        .find(|m| m["stepIndex"] == 1)
        .expect("user msg step 1");
    assert_eq!(user1_again["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(user1_again["attachments"][0]["id"], att1_id);

    // --- Branch from s-att-1 with another attachment ----------------------
    let resp = upload_attachment_http(addr, "b3", "filename=\"branch.png\"", &png_fixture()).await;
    assert_eq!(resp.status, 201, "body: {}", resp.body);
    let att3_json = resp.json();
    let att3_id = att3_json["id"].as_str().unwrap().to_string();

    // Compute the expected branch handoff from the source messages (up to
    // step 2) exactly as the server does.
    let source_msgs_resp = send_http(
        addr,
        "GET",
        "/api/sessions/s-att-1/messages?limit=200",
        &[],
        None,
    )
    .await;
    let source_msgs: Vec<ChatMessage> =
        serde_json::from_value(source_msgs_resp.json()["messages"].clone()).unwrap();
    let snapshot_msgs = filter_messages_up_to_step(&source_msgs, 2);
    let (expected_handoff, _used) =
        build_branch_handoff_prompt(AgentType::Antigravity, &snapshot_msgs, "branch prompt");
    let att3_typed: PromptAttachment = serde_json::from_value(att3_json.clone()).unwrap();
    let expected_dispatched3 = build_acp_prompt_text(
        &expected_handoff,
        &[ResolvedPromptAttachment {
            attachment: att3_typed.clone(),
            abs_path: PathBuf::new(),
        }],
    );

    let resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[("Content-Type", "application/json")],
        Some(
            json!({
                "workspacePath": repo_str,
                "prompt": "branch prompt",
                "branchFromSessionId": "s-att-1",
                "branchFromStepIndex": 2,
                "attachments": [att3_json.clone()],
            })
            .to_string()
            .as_str(),
        ),
    )
    .await;
    assert_eq!(resp.status, 202, "body: {}", resp.body);
    wait_session_status(addr, "s-att-2", "idle").await;

    // Branch session transcript: the dispatched text is the handoff prompt.
    write_brain_transcript(
        &paths,
        "s-att-2",
        &[
            user_transcript_line(1, &expected_dispatched3),
            assistant_transcript_line(2, "branch ack"),
        ],
    );

    let resp = send_http(
        addr,
        "GET",
        "/api/sessions/s-att-2/messages?limit=200",
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 200, "body: {}", resp.body);
    let msgs = resp.json()["messages"].as_array().unwrap().clone();
    // The non-branch-context user message rehydrates att3 and shows clean text.
    let branch_user = msgs
        .iter()
        .find(|m| m["role"] == "user" && m["isBranchContext"] == false)
        .expect("branch user msg");
    assert_eq!(branch_user["content"], "branch prompt");
    let branch_atts = branch_user["attachments"].as_array().unwrap();
    assert_eq!(branch_atts.len(), 1, "atts: {branch_atts:?}");
    assert_eq!(branch_atts[0]["id"], att3_id);

    let resp = send_http(
        addr,
        "DELETE",
        &format!("/api/attachments/{att3_id}"),
        &[],
        None,
    )
    .await;
    assert_eq!(resp.status, 409, "body: {}", resp.body);

    // --- Delete sessions cleans bound upload records + dirs ---------------
    let resp = send_http(addr, "DELETE", "/api/sessions/s-att-1", &[], None).await;
    assert_eq!(resp.status, 200, "body: {}", resp.body);
    for id in [&att1_id, &att2_id] {
        assert!(
            get_attachment_record(&store, id).unwrap().is_none(),
            "attachment {id} record should be removed"
        );
        assert!(
            !attachments_dir.join(id).exists(),
            "attachment {id} dir should be removed"
        );
    }
    assert!(get_attachment_record(&store, &att3_id).unwrap().is_some());
    assert!(attachments_dir.join(&att3_id).exists());

    let resp = send_http(addr, "DELETE", "/api/sessions/s-att-2", &[], None).await;
    assert_eq!(resp.status, 200, "body: {}", resp.body);
    assert!(get_attachment_record(&store, &att3_id).unwrap().is_none());
    assert!(!attachments_dir.join(&att3_id).exists());

    handle.shutdown();
    acp.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workflow_run_attachment_only_step_binds_upload_and_cleans_up_on_cancel() {
    let temp = TempDir::new("wf-attach-api");
    let home = temp.path().to_path_buf();
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let store =
        Arc::new(SettingsStore::open(temp.path().join(".agent-desk").join("state.db")).unwrap());
    let paths = WorkspacePaths::from_home(&home);
    let acp = make_fake_acp("s-wf-att", "done");
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: None,
        allowed_roots: Some(vec![temp.path().to_path_buf()]),
        home_dir: Some(home.clone()),
        ..Default::default()
    };
    let (keep_awake, _) = make_fake_keep_awake();
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let ws = repo.display().to_string();

    // 1. Upload two draft attachments.
    let up1 = upload_attachment_http(addr, "bnd-wf1", "filename=\"one.txt\"", b"one").await;
    assert_eq!(up1.status, 201, "body: {}", up1.body);
    let id1 = up1.json()["id"].as_str().unwrap().to_string();
    let up2 = upload_attachment_http(addr, "bnd-wf2", "filename=\"two.txt\"", b"two").await;
    assert_eq!(up2.status, 201, "body: {}", up2.body);
    let id2 = up2.json()["id"].as_str().unwrap().to_string();

    // 2. POST run whose first step is attachment-only (empty prompt + upload).
    let start_resp = send_http(
        addr,
        "POST",
        "/api/workflows/runs",
        &[("Content-Type", "application/json")],
        Some(
            &json!({
                "name": "WF Attach Run",
                "workspacePath": ws,
                "steps": [
                    {
                        "kind": "agent_prompt",
                        "prompt": "",
                        "attachments": [{ "kind": "upload", "id": id1, "name": "one.txt" }]
                    },
                    { "kind": "checkpoint" }
                ]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(start_resp.status, 201, "body: {}", start_resp.body);
    let run_json = start_resp.json();
    let run_id = run_json["id"].as_str().unwrap().to_string();

    // Upload is bound to the workflow run atomically during start_run.
    let rec1 = get_attachment_record(&store, &id1)
        .unwrap()
        .expect("attachment record");
    assert_eq!(rec1.workflow_run_id, run_id);
    assert_eq!(rec1.status, AttachmentStatus::Bound);

    // Wait for async dispatch: session attach + checkpoint park.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let rec = get_attachment_record(&store, &id1).unwrap().unwrap();
        let run_resp = send_http(
            addr,
            "GET",
            &format!("/api/workflows/runs/{run_id}"),
            &[],
            None,
        )
        .await;
        let waiting = run_resp
            .json()
            .get("status")
            .and_then(Value::as_str)
            .map(|s| s == "waiting_checkpoint")
            .unwrap_or(false);
        if rec.session_id == "s-wf-att" && waiting {
            break;
        }
        assert!(Instant::now() < deadline, "run never reached checkpoint");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // 3. Bound upload still serves content and refuses DELETE with 409.
    let content = send_http(
        addr,
        "GET",
        &format!("/api/attachments/{id1}/content"),
        &[],
        None,
    )
    .await;
    assert_eq!(content.status, 200, "body: {}", content.body);
    assert_eq!(content.body_bytes, b"one");

    let del = send_http(
        addr,
        "DELETE",
        &format!("/api/attachments/{id1}"),
        &[],
        None,
    )
    .await;
    assert_eq!(del.status, 409, "body: {}", del.body);
    assert!(del.body.contains("attachment_bound"), "body: {}", del.body);

    // 4. PATCH steps appends another attachment-only step -> second upload binds.
    let patch_resp = send_http(
        addr,
        "PATCH",
        &format!("/api/workflows/runs/{run_id}/steps"),
        &[("Content-Type", "application/json")],
        Some(
            &json!({
                "steps": [
                    {
                        "kind": "agent_prompt",
                        "prompt": "",
                        "attachments": [{ "kind": "upload", "id": id2, "name": "two.txt" }]
                    }
                ]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(patch_resp.status, 200, "body: {}", patch_resp.body);
    let rec2 = get_attachment_record(&store, &id2)
        .unwrap()
        .expect("attachment record 2");
    assert_eq!(rec2.workflow_run_id, run_id);
    assert_eq!(rec2.status, AttachmentStatus::Bound);

    // 5. Cancel -> never-dispatched id2 is cleaned up; session-bound id1 survives.
    let cancel_resp = send_http(
        addr,
        "POST",
        &format!("/api/workflows/runs/{run_id}/cancel"),
        &[("Content-Type", "application/json")],
        Some("{}"),
    )
    .await;
    assert_eq!(cancel_resp.status, 200, "body: {}", cancel_resp.body);

    assert!(
        get_attachment_record(&store, &id2).unwrap().is_none(),
        "unbound workflow upload should be deleted on cancel"
    );
    assert!(
        get_attachment_record(&store, &id1).unwrap().is_some(),
        "session-referenced upload must be preserved"
    );

    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn cline_sessions_create_prompt_persist_and_reject_unsupported_requests() {
    let temp = TempDir::new("cline-api");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj = temp.path().join("repos").join("ClineProj");
    std::fs::create_dir_all(&proj).unwrap();
    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let ag_starter = Arc::new(FakeAcpStarter::new("s-ag", "agy reply"));
    let cline_starter = Arc::new(FakeAcpStarter::new("raw-api", "cline reply"));
    let (runtime, _rx) = AgentRuntime::from_configs(
        AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: true,
            starter: ag_starter,
            agent_type: AgentType::Antigravity,
        },
        Some(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-cline")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter: cline_starter,
            agent_type: AgentType::Cline,
        }),
        Some(make_default_auto_approve()),
    );
    let runtime = Arc::new(runtime);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("cline-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths.clone(),
        Arc::clone(&runtime),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer cline-pin");
    let json_ct = ("Content-Type", "application/json");
    let ws_str = proj.display().to_string();

    // Unsupported agent type.
    let bad_agent = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": ws_str,
                "prompt": "hi",
                "agentType": "bogus"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(bad_agent.status, 400);
    assert_eq!(bad_agent.json()["code"], "unsupported_agent");

    // Cline rejects images.
    let image_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": ws_str,
                "prompt": "look",
                "agentType": "cline",
                "attachments": [{ "id": "att-1", "kind": "upload", "name": "x.png", "isImage": true }]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(image_resp.status, 400);
    assert_eq!(image_resp.json()["code"], "cline_image_unsupported");

    // Cline rejects parent/sub-session for now.
    let parent_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": ws_str,
                "prompt": "hi",
                "agentType": "cline",
                "parentSessionId": "s-existing"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(parent_resp.status, 400);
    assert_eq!(parent_resp.json()["code"], "unsupported_agent");

    // Create Cline session.
    let create_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": ws_str,
                "prompt": "hello cline",
                "agentType": "cline"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(create_resp.status, 202, "body: {}", create_resp.body);

    // Poll until the session record and first turn are persisted in state.db.
    let session_id = "cline-raw-api";
    let deadline = Instant::now() + Duration::from_secs(5);
    let messages = loop {
        let resp = send_http(
            addr,
            "GET",
            &format!("/api/sessions/{session_id}/messages"),
            &[auth_header],
            None,
        )
        .await;
        if resp.status == 200 {
            let msgs = resp.json()["messages"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if msgs.iter().any(|m| m["role"] == "assistant") {
                break msgs;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for Cline turn"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert!(
        messages
            .iter()
            .any(|m| m["role"] == "user" && m["content"] == "hello cline"),
        "user message missing: {messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|m| m["role"] == "assistant" && m["content"] == "cline reply"),
        "assistant message missing: {messages:?}"
    );

    // /api/state includes the persisted Cline session.
    let state_resp = send_http(addr, "GET", "/api/state", &[auth_header], None).await;
    assert_eq!(state_resp.status, 200);
    let state_json = state_resp.json();
    let sess = state_json["sessions"]
        .as_array()
        .and_then(|arr| arr.iter().find(|s| s["id"] == session_id))
        .unwrap_or_else(|| panic!("cline session missing in /api/state: {state_json}"));
    assert_eq!(sess["agentType"], "cline");
    assert_eq!(sess["title"], "hello cline");

    // Follow-up prompt routes to the Cline manager and appends messages.
    let prompt_resp = send_http(
        addr,
        "POST",
        &format!("/api/sessions/{session_id}/prompt"),
        &[auth_header, json_ct],
        Some(&json!({ "prompt": "second turn" }).to_string()),
    )
    .await;
    assert_eq!(prompt_resp.status, 202, "body: {}", prompt_resp.body);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let resp = send_http(
            addr,
            "GET",
            &format!("/api/sessions/{session_id}/messages"),
            &[auth_header],
            None,
        )
        .await;
        let msgs = resp.json()["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let has_user = msgs
            .iter()
            .any(|m| m["role"] == "user" && m["content"] == "second turn");
        let assistant_count = msgs.iter().filter(|m| m["role"] == "assistant").count();
        if has_user && assistant_count >= 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for follow-up turn"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Image prompt for a Cline session is rejected too.
    let prompt_img = send_http(
        addr,
        "POST",
        &format!("/api/sessions/{session_id}/prompt"),
        &[auth_header, json_ct],
        Some(
            &json!({
                "prompt": "img",
                "attachments": [{ "id": "att-1", "kind": "upload", "name": "x.png", "isImage": true }]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(prompt_img.status, 400);
    assert_eq!(prompt_img.json()["code"], "cline_image_unsupported");

    // Delete removes the stored Cline session and its messages.
    let del = send_http(
        addr,
        "DELETE",
        &format!("/api/sessions/{session_id}"),
        &[auth_header],
        None,
    )
    .await;
    assert_eq!(del.status, 200, "body: {}", del.body);
    assert!(
        store
            .get_kv(
                agent_desk_core::agent_store::AGENT_SESSION_BUCKET,
                session_id
            )
            .unwrap()
            .is_none()
    );

    handle.shutdown();
    runtime.shutdown();
}

#[tokio::test]
async fn cursor_and_devin_sessions_create_prompt_persist_and_allow_images() {
    let temp = TempDir::new("cursor-devin-api");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj = temp.path().join("repos").join("AppAgentProj");
    std::fs::create_dir_all(&proj).unwrap();
    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let ag_starter = Arc::new(FakeAcpStarter::new("s-ag", "agy reply"));
    let cline_starter = Arc::new(FakeAcpStarter::new("raw-api", "cline reply"));
    let cursor_starter = Arc::new(FakeAcpStarter::new("raw-api-cursor", "cursor reply"));
    let devin_starter = Arc::new(FakeAcpStarter::new("raw-api-devin", "devin reply"));
    let opencode_starter = Arc::new(FakeAcpStarter::new("raw-api-opencode", "opencode reply"));
    let (runtime, _rx) = AgentRuntime::from_all_configs(
        AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: true,
            starter: ag_starter,
            agent_type: AgentType::Antigravity,
        },
        Some(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-cline")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter: cline_starter,
            agent_type: AgentType::Cline,
        }),
        Some(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/grok")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter: cursor_starter,
            agent_type: AgentType::Cursor,
        }),
        Some(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/devin")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter: devin_starter,
            agent_type: AgentType::Devin,
        }),
        Some(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/opencode")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter: opencode_starter,
            agent_type: AgentType::OpenCode,
        }),
        None,
        Some(make_default_auto_approve()),
    );
    let runtime = Arc::new(runtime);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: None,
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths.clone(),
        Arc::clone(&runtime),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let json_ct = ("Content-Type", "application/json");
    let ws_str = proj.display().to_string();

    // Upload a real PNG so image attachments resolve for Cursor/Devin.
    let att_resp =
        upload_attachment_http(addr, "bnd-cd", "filename=\"pixel.png\"", &png_fixture()).await;
    assert_eq!(att_resp.status, 201, "body: {}", att_resp.body);
    let att_json = att_resp.json();
    assert_eq!(att_json["isImage"], true);

    // Unknown agent type is rejected.
    let bogus = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[json_ct],
        Some(
            &json!({
                "workspacePath": ws_str,
                "prompt": "hi",
                "agentType": "bogus"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(bogus.status, 400);
    assert_eq!(bogus.json()["code"], "unsupported_agent");

    // Cursor/Devin reject parent/branch requests.
    let cursor_parent = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[json_ct],
        Some(
            &json!({
                "workspacePath": ws_str,
                "prompt": "hi",
                "agentType": "cursor",
                "parentSessionId": "s-existing"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(cursor_parent.status, 400);
    assert_eq!(cursor_parent.json()["code"], "unsupported_agent");
    let devin_branch = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[json_ct],
        Some(
            &json!({
                "workspacePath": ws_str,
                "prompt": "hi",
                "agentType": "devin",
                "branchFromSessionId": "s-existing",
                "branchFromStepIndex": 0
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(devin_branch.status, 400);
    assert_eq!(devin_branch.json()["code"], "unsupported_agent");

    // Cursor accepts an image attachment and persists its session/messages.
    let cursor_create = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[json_ct],
        Some(
            &json!({
                "workspacePath": ws_str,
                "prompt": "hello cursor",
                "agentType": "cursor",
                "attachments": [att_json]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(cursor_create.status, 202, "body: {}", cursor_create.body);
    let cursor_id = "cursor-raw-api-cursor";
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let resp = send_http(
            addr,
            "GET",
            &format!("/api/sessions/{cursor_id}/messages"),
            &[],
            None,
        )
        .await;
        if resp.status == 200 {
            let msgs = resp.json()["messages"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if msgs
                .iter()
                .any(|m| m["role"] == "assistant" && m["content"] == "cursor reply")
            {
                assert!(msgs.iter().any(|m| m["role"] == "user"));
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for cursor turn"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let state_json = send_http(addr, "GET", "/api/state", &[], None).await.json();
    let cursor_sess = state_json["sessions"]
        .as_array()
        .and_then(|arr| arr.iter().find(|s| s["id"] == cursor_id))
        .unwrap_or_else(|| panic!("cursor session missing in /api/state: {state_json}"));
    assert_eq!(cursor_sess["agentType"], "cursor");
    assert_eq!(cursor_sess["title"], "hello cursor");

    // Follow-up prompt routes to the Cursor manager.
    let prompt_resp = send_http(
        addr,
        "POST",
        &format!("/api/sessions/{cursor_id}/prompt"),
        &[json_ct],
        Some(&json!({ "prompt": "second cursor" }).to_string()),
    )
    .await;
    assert_eq!(prompt_resp.status, 202, "body: {}", prompt_resp.body);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let resp = send_http(
            addr,
            "GET",
            &format!("/api/sessions/{cursor_id}/messages"),
            &[],
            None,
        )
        .await;
        let msgs = resp.json()["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let has_user = msgs
            .iter()
            .any(|m| m["role"] == "user" && m["content"] == "second cursor");
        let assistant_count = msgs.iter().filter(|m| m["role"] == "assistant").count();
        if has_user && assistant_count >= 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for cursor follow-up"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Devin session create + reply.
    let devin_create = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[json_ct],
        Some(
            &json!({
                "workspacePath": ws_str,
                "prompt": "hello devin",
                "agentType": "devin"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(devin_create.status, 202, "body: {}", devin_create.body);
    let devin_id = "devin-raw-api-devin";
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let resp = send_http(
            addr,
            "GET",
            &format!("/api/sessions/{devin_id}/messages"),
            &[],
            None,
        )
        .await;
        if resp.status == 200 {
            let msgs = resp.json()["messages"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if msgs
                .iter()
                .any(|m| m["role"] == "assistant" && m["content"] == "devin reply")
            {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for devin turn"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let state_json = send_http(addr, "GET", "/api/state", &[], None).await.json();
    let devin_sess = state_json["sessions"]
        .as_array()
        .and_then(|arr| arr.iter().find(|s| s["id"] == devin_id))
        .unwrap_or_else(|| panic!("devin session missing in /api/state: {state_json}"));
    assert_eq!(devin_sess["agentType"], "devin");

    handle.shutdown();
    runtime.shutdown();
}

#[tokio::test]
async fn opencode_sessions_create_prompt_persist_and_allow_images() {
    let temp = TempDir::new("opencode-api");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj = temp.path().join("repos").join("OpenCodeProj");
    std::fs::create_dir_all(&proj).unwrap();
    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let ag_starter = Arc::new(FakeAcpStarter::new("s-ag", "agy reply"));
    let opencode_starter = Arc::new(FakeAcpStarter::new("raw-api-oc", "opencode reply"));
    let (runtime, _rx) = AgentRuntime::from_all_configs(
        AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: true,
            starter: ag_starter,
            agent_type: AgentType::Antigravity,
        },
        None,
        None,
        None,
        Some(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("/fake/opencode")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter: opencode_starter,
            agent_type: AgentType::OpenCode,
        }),
        None,
        Some(make_default_auto_approve()),
    );
    let runtime = Arc::new(runtime);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: None,
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths.clone(),
        Arc::clone(&runtime),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let json_ct = ("Content-Type", "application/json");
    let ws_str = proj.display().to_string();

    // Upload a real PNG so image attachments resolve for OpenCode.
    let att_resp =
        upload_attachment_http(addr, "bnd-oc", "filename=\"pixel.png\"", &png_fixture()).await;
    assert_eq!(att_resp.status, 201, "body: {}", att_resp.body);
    let att_json = att_resp.json();
    assert_eq!(att_json["isImage"], true);
    let att_id = att_json["id"].as_str().expect("attachment id").to_string();

    // Branching / sub-sessions are rejected for OpenCode.
    for field in ["parentSessionId", "branchFromSessionId"] {
        let body = json!({
            "workspacePath": ws_str,
            "prompt": "hi",
            "agentType": "opencode",
            field: "some-session"
        });
        let resp = send_http(
            addr,
            "POST",
            "/api/sessions",
            &[json_ct],
            Some(&body.to_string()),
        )
        .await;
        assert_eq!(resp.status, 400, "{field}: {}", resp.body);
        assert_eq!(resp.json()["code"], "unsupported_agent", "{field}");
    }

    // Create with image attachment.
    let create_body = json!({
        "workspacePath": ws_str,
        "prompt": "hello opencode",
        "agentType": "opencode",
        "attachments": [{ "id": att_id, "name": "pixel.png", "isImage": true, "kind": "upload" }]
    });
    let create = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[json_ct],
        Some(&create_body.to_string()),
    )
    .await;
    assert_eq!(create.status, 202, "body: {}", create.body);
    let opencode_id = "opencode-raw-api-oc";
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let resp = send_http(
            addr,
            "GET",
            &format!("/api/sessions/{opencode_id}/messages"),
            &[],
            None,
        )
        .await;
        if resp.status == 200 {
            let msgs = resp.json()["messages"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if msgs
                .iter()
                .any(|m| m["role"] == "assistant" && m["content"] == "opencode reply")
            {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for opencode turn"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let state_json = send_http(addr, "GET", "/api/state", &[], None).await.json();
    let opencode_sess = state_json["sessions"]
        .as_array()
        .and_then(|arr| arr.iter().find(|s| s["id"] == opencode_id))
        .unwrap_or_else(|| panic!("opencode session missing in /api/state: {state_json}"));
    assert_eq!(opencode_sess["agentType"], "opencode");
    assert_eq!(opencode_sess["title"], "hello opencode");

    // Follow-up prompt is accepted.
    let follow = send_http(
        addr,
        "POST",
        &format!("/api/sessions/{opencode_id}/prompt"),
        &[json_ct],
        Some(&json!({ "prompt": "second opencode" }).to_string()),
    )
    .await;
    assert_eq!(follow.status, 202, "body: {}", follow.body);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let resp = send_http(
            addr,
            "GET",
            &format!("/api/sessions/{opencode_id}/messages"),
            &[],
            None,
        )
        .await;
        if resp.status == 200 {
            let msgs = resp.json()["messages"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if msgs
                .iter()
                .any(|m| m["role"] == "user" && m["content"] == "second opencode")
            {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for opencode follow-up"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Unknown agent type is rejected.
    let bogus = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[json_ct],
        Some(&json!({ "workspacePath": ws_str, "prompt": "hi", "agentType": "bogus" }).to_string()),
    )
    .await;
    assert_eq!(bogus.status, 400);
    assert_eq!(bogus.json()["code"], "unsupported_agent");

    handle.shutdown();
    runtime.shutdown();
}

#[tokio::test]
async fn codex_sessions_create_prompt_persist_and_allow_images() {
    let temp = TempDir::new("codex-api");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj = temp.path().join("repos").join("CodexProj");
    std::fs::create_dir_all(&proj).unwrap();
    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let ag_starter = Arc::new(FakeAcpStarter::new("s-ag", "agy reply"));
    let codex_starter = Arc::new(FakeCodexStarter::new("th-api", "codex reply"));
    let (runtime, _rx) = AgentRuntime::from_all_configs(
        AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: true,
            starter: ag_starter,
            agent_type: AgentType::Antigravity,
        },
        None,
        None,
        None,
        None,
        Some(CodexConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-codex")),
            starter: codex_starter.clone(),
            decision_timeout: Duration::from_secs(5),
        }),
        Some(make_default_auto_approve()),
    );
    let runtime = Arc::new(runtime);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: None,
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths.clone(),
        Arc::clone(&runtime),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let json_ct = ("Content-Type", "application/json");
    let ws_str = proj.display().to_string();

    let att_resp =
        upload_attachment_http(addr, "bnd-codex", "filename=\"pixel.png\"", &png_fixture()).await;
    assert_eq!(att_resp.status, 201, "body: {}", att_resp.body);
    let att_json = att_resp.json();
    assert_eq!(att_json["isImage"], true);
    let att_id = att_json["id"].as_str().expect("attachment id").to_string();

    // Branching / sub-sessions are rejected for Codex.
    for field in ["parentSessionId", "branchFromSessionId"] {
        let body = json!({
            "workspacePath": ws_str,
            "prompt": "hi",
            "agentType": "codex",
            field: "some-session"
        });
        let resp = send_http(
            addr,
            "POST",
            "/api/sessions",
            &[json_ct],
            Some(&body.to_string()),
        )
        .await;
        assert_eq!(resp.status, 400, "{field}: {}", resp.body);
        assert_eq!(resp.json()["code"], "unsupported_agent", "{field}");
    }

    let create_body = json!({
        "workspacePath": ws_str,
        "prompt": "hello codex",
        "agentType": "codex",
        "attachments": [{ "id": att_id, "name": "pixel.png", "isImage": true, "kind": "upload" }]
    });
    let create = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[json_ct],
        Some(&create_body.to_string()),
    )
    .await;
    assert_eq!(create.status, 202, "body: {}", create.body);
    let codex_id = "codex-th-api";
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let resp = send_http(
            addr,
            "GET",
            &format!("/api/sessions/{codex_id}/messages"),
            &[],
            None,
        )
        .await;
        if resp.status == 200 {
            let msgs = resp.json()["messages"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if msgs
                .iter()
                .any(|m| m["role"] == "assistant" && m["content"] == "codex reply")
            {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for codex turn"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let state_json = send_http(addr, "GET", "/api/state", &[], None).await.json();
    let codex_sess = state_json["sessions"]
        .as_array()
        .and_then(|arr| arr.iter().find(|s| s["id"] == codex_id))
        .unwrap_or_else(|| panic!("codex session missing in /api/state: {state_json}"));
    assert_eq!(codex_sess["agentType"], "codex");
    assert_eq!(codex_sess["title"], "hello codex");

    let follow = send_http(
        addr,
        "POST",
        &format!("/api/sessions/{codex_id}/prompt"),
        &[json_ct],
        Some(&json!({ "prompt": "second codex" }).to_string()),
    )
    .await;
    assert_eq!(follow.status, 202, "body: {}", follow.body);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let resp = send_http(
            addr,
            "GET",
            &format!("/api/sessions/{codex_id}/messages"),
            &[],
            None,
        )
        .await;
        if resp.status == 200 {
            let msgs = resp.json()["messages"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if msgs
                .iter()
                .any(|m| m["role"] == "user" && m["content"] == "second codex")
            {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for codex follow-up"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let methods = codex_starter.methods();
    assert!(methods.iter().any(|m| m == "thread/start"), "{methods:?}");
    assert!(methods.iter().any(|m| m == "turn/start"), "{methods:?}");

    let bogus = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[json_ct],
        Some(&json!({ "workspacePath": ws_str, "prompt": "hi", "agentType": "bogus" }).to_string()),
    )
    .await;
    assert_eq!(bogus.status, 400);
    assert_eq!(bogus.json()["code"], "unsupported_agent");

    handle.shutdown();
    runtime.shutdown();
}

#[tokio::test]
async fn models_refresh_endpoint_updates_state_db_ws_ui_and_forwards_models() {
    use agent_desk_core::model_catalog::load_cached_model_catalog;

    struct ModelRefreshFakeStarter {
        kind: &'static str,
        recorded: Arc<Mutex<Vec<(String, Value)>>>,
    }

    impl AcpStarter for ModelRefreshFakeStarter {
        fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
            let (client_in, server_in) =
                UnixStream::pair().map_err(|err| CoreError::Acp(format!("stdin pair: {err}")))?;
            let (server_out, client_out) =
                UnixStream::pair().map_err(|err| CoreError::Acp(format!("stdout pair: {err}")))?;
            let in_shutdown = client_in
                .try_clone()
                .map_err(|err| CoreError::Acp(format!("stdin clone: {err}")))?;
            let out_shutdown = client_out
                .try_clone()
                .map_err(|err| CoreError::Acp(format!("stdout clone: {err}")))?;
            let kind = self.kind;
            let recorded = Arc::clone(&self.recorded);

            std::thread::spawn(move || {
                let mut reader = BufReader::new(server_in);
                let mut writer = server_out;
                let mut line = String::new();
                while let Ok(n) = reader.read_line(&mut line) {
                    if n == 0 {
                        break;
                    }
                    let trimmed = line.trim().to_string();
                    line.clear();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(&trimmed) else {
                        continue;
                    };
                    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    let id = msg.get("id").cloned();
                    recorded
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push((method.to_string(), params.clone()));
                    let mut send = |value: Value| {
                        let _ = writer.write_all(format!("{value}\n").as_bytes());
                        let _ = writer.flush();
                    };
                    match (kind, method) {
                        (_, "initialize") => {
                            if let Some(id) = id {
                                send(
                                    json!({ "jsonrpc": "2.0", "id": id, "result": { "protocolVersion": 1 } }),
                                );
                            }
                        }
                        ("cursor", "cursor/list_available_models") => {
                            if let Some(id) = id {
                                send(json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "models": [
                                            { "value": "default", "name": "Auto" },
                                            { "value": "grok-4", "name": "Grok 4" }
                                        ]
                                    }
                                }));
                            }
                        }
                        ("cursor", "session/new") => {
                            if let Some(id) = id {
                                send(json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "sessionId": "raw-cur-1",
                                        "configOptions": [{
                                            "id": "model",
                                            "currentValue": "default",
                                            "options": [
                                                { "value": "default", "name": "Auto" },
                                                { "value": "grok-4", "name": "Grok 4" }
                                            ]
                                        }]
                                    }
                                }));
                            }
                        }
                        ("cursor", "session/prompt") => {
                            if let Some(id) = id {
                                send(
                                    json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": "end_turn" } }),
                                );
                            }
                        }
                        ("codex", "model/list") => {
                            if let Some(id) = id {
                                send(json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "data": [
                                            { "model": "gpt-5-codex", "displayName": "GPT-5 Codex", "isDefault": true },
                                            { "model": "gpt-5-mini", "displayName": "GPT-5 Mini" }
                                        ]
                                    }
                                }));
                            }
                        }
                        ("codex", "thread/start") | ("codex", "thread/resume") => {
                            if let Some(id) = id {
                                let m = params
                                    .get("model")
                                    .and_then(Value::as_str)
                                    .unwrap_or("gpt-5-codex");
                                send(
                                    json!({ "jsonrpc": "2.0", "id": id, "result": { "thread": { "id": "th-m", "model": m } } }),
                                );
                            }
                        }
                        ("codex", "turn/start") => {
                            if let Some(id) = id {
                                send(
                                    json!({ "jsonrpc": "2.0", "id": id, "result": { "turn": { "id": "turn-m" } } }),
                                );
                            }
                            send(json!({
                                "jsonrpc": "2.0",
                                "method": "turn/completed",
                                "params": { "threadId": "th-m", "turn": { "id": "turn-m", "status": "completed" } }
                            }));
                        }
                        _ => {
                            if let Some(id) = id {
                                send(json!({ "jsonrpc": "2.0", "id": id, "result": {} }));
                            }
                        }
                    }
                }
            });

            Ok(AcpTransport {
                stdin: Box::new(client_in),
                stdout: Box::new(client_out),
                stderr: None,
                pid: None,
                shutdown: Box::new(move || {
                    let _ = in_shutdown.shutdown(std::net::Shutdown::Both);
                    let _ = out_shutdown.shutdown(std::net::Shutdown::Both);
                }),
            })
        }
    }

    let temp = TempDir::new("models-refresh-api");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj = temp.path().join("repos").join("ModelsProj");
    std::fs::create_dir_all(&proj).unwrap();
    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let cursor_calls = Arc::new(Mutex::new(Vec::new()));
    let codex_calls = Arc::new(Mutex::new(Vec::new()));
    let (runtime, _rx) = AgentRuntime::from_all_configs(
        AcpConfig {
            home_dir: None,
            binary_path: None,
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: true,
            starter: Arc::new(FakeAcpStarter::new("s-unused", "unused")),
            agent_type: AgentType::Antigravity,
        },
        None,
        Some(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-grok")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter: Arc::new(ModelRefreshFakeStarter {
                kind: "cursor",
                recorded: Arc::clone(&cursor_calls),
            }),
            agent_type: AgentType::Cursor,
        }),
        None,
        None,
        Some(CodexConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-codex")),
            starter: Arc::new(ModelRefreshFakeStarter {
                kind: "codex",
                recorded: Arc::clone(&codex_calls),
            }),
            decision_timeout: Duration::from_secs(5),
        }),
        Some(make_default_auto_approve()),
    );
    let runtime = Arc::new(runtime);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("secret-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&runtime),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let ui_rx = handle.subscribe_ui_events();
    let auth = ("Authorization", "Bearer secret-pin");
    let json_ct = ("Content-Type", "application/json");

    // 401 without PIN token, 405 for GET.
    let unauth = send_http(addr, "POST", "/api/models/refresh", &[], None).await;
    assert_eq!(unauth.status, 401);
    let wrong_method = send_http(addr, "GET", "/api/models/refresh", &[auth], None).await;
    assert_eq!(wrong_method.status, 405);

    // Connect WS and consume initial hello frame.
    let mut ws = RawWsClient::connect(addr, "/ws?token=secret-pin")
        .await
        .expect("ws should connect");
    let hello: Value = serde_json::from_str(&ws.read_text_frame().await).expect("hello json");
    assert_eq!(hello["type"], "hello");
    assert!(hello.get("modelsCatalog").is_some());

    // Authorized POST /api/models/refresh returns catalog and broadcasts updates.
    let refresh = send_http(addr, "POST", "/api/models/refresh", &[auth], None).await;
    assert_eq!(refresh.status, 200, "body: {}", refresh.body);
    let catalog_json = refresh.json();
    assert_eq!(catalog_json["cursor"][0]["id"], "default");
    assert_eq!(catalog_json["cursor"][1]["id"], "grok-4");
    assert_eq!(catalog_json["codex"][0]["id"], "gpt-5-codex");
    assert_eq!(catalog_json["codex"][1]["id"], "gpt-5-mini");

    let state_resp = send_http(addr, "GET", "/api/state", &[auth], None).await;
    assert_eq!(state_resp.status, 200);
    assert_eq!(
        state_resp.json()["modelsCatalog"]["codex"][0]["id"],
        "gpt-5-codex"
    );

    let persisted = load_cached_model_catalog(&store);
    assert_eq!(persisted.cursor.len(), 2);
    assert_eq!(persisted.codex.len(), 2);

    let mut saw_ws_catalog = false;
    let ws_deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < ws_deadline {
        let frame = tokio::time::timeout(Duration::from_secs(2), ws.read_text_frame())
            .await
            .expect("ws frame before timeout");
        let msg: Value = serde_json::from_str(&frame).expect("ws json");
        if msg["type"] == "modelsCatalogUpdated" {
            assert_eq!(msg["modelsCatalog"]["codex"][0]["id"], "gpt-5-codex");
            saw_ws_catalog = true;
            break;
        }
    }
    assert!(saw_ws_catalog, "expected modelsCatalogUpdated WS frame");

    let mut saw_ui_event = false;
    while let Ok(ev) = ui_rx.recv_timeout(Duration::from_millis(250)) {
        if let ServerUiEvent::ModelsCatalogUpdated { catalog: cat, .. } = ev
            && cat.codex.len() == 2
        {
            saw_ui_event = true;
            break;
        }
    }
    assert!(saw_ui_event, "expected ServerUiEvent::ModelsCatalogUpdated");

    // Forward explicit model for Cursor & Codex on create + follow-up prompt.
    let ws_str = proj.display().to_string();
    let create_cursor = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth, json_ct],
        Some(
            &json!({
                "workspacePath": ws_str,
                "prompt": "hi cursor",
                "agentType": "cursor",
                "model": "grok-4"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(create_cursor.status, 202, "body: {}", create_cursor.body);

    let create_codex = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth, json_ct],
        Some(
            &json!({
                "workspacePath": ws_str,
                "prompt": "hi codex",
                "agentType": "codex",
                "model": "gpt-5-mini"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(create_codex.status, 202, "body: {}", create_codex.body);

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let cur_ok = cursor_calls.lock().unwrap().iter().any(|(m, p)| {
            m == "session/set_config_option" && p["configId"] == "model" && p["value"] == "grok-4"
        });
        let codex_ok = codex_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(m, p)| m == "thread/start" && p["model"] == "gpt-5-mini");
        if cur_ok && codex_ok {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for forwarded models"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Wait for codex-th-m to become idle, then forward a follow-up model on /prompt.
    let idle_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let st = send_http(addr, "GET", "/api/state", &[auth], None).await;
        let idle = st.json()["sessions"].as_array().is_some_and(|arr| {
            arr.iter()
                .any(|s| s["id"] == "codex-th-m" && s["status"] == "idle")
        });
        if idle {
            break;
        }
        assert!(
            Instant::now() < idle_deadline,
            "codex session did not settle idle"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let follow_codex = send_http(
        addr,
        "POST",
        "/api/sessions/codex-th-m/prompt",
        &[auth, json_ct],
        Some(&json!({ "prompt": "switch model", "model": "gpt-5-codex" }).to_string()),
    )
    .await;
    assert_eq!(follow_codex.status, 202, "body: {}", follow_codex.body);
    let follow_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let ok = codex_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(m, p)| m == "turn/start" && p["model"] == "gpt-5-codex");
        if ok {
            break;
        }
        assert!(
            Instant::now() < follow_deadline,
            "follow-up model not forwarded"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    handle.shutdown();
    runtime.shutdown();
}

struct HandoffPipeBuf {
    buf: Vec<u8>,
    closed: bool,
}
struct HandoffPipe {
    inner: Mutex<HandoffPipeBuf>,
    cv: std::sync::Condvar,
}
impl HandoffPipe {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(HandoffPipeBuf {
                buf: Vec::new(),
                closed: false,
            }),
            cv: std::sync::Condvar::new(),
        })
    }
    fn close(&self) {
        let mut g = self.inner.lock().unwrap();
        g.closed = true;
        self.cv.notify_all();
    }
}
struct HandoffPipeReader(Arc<HandoffPipe>);
impl std::io::Read for HandoffPipeReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let mut g = self.0.inner.lock().unwrap();
        while g.buf.is_empty() && !g.closed {
            g = self.0.cv.wait(g).unwrap();
        }
        if g.buf.is_empty() {
            return Ok(0);
        }
        let n = out.len().min(g.buf.len());
        out[..n].copy_from_slice(&g.buf[..n]);
        g.buf.drain(..n);
        Ok(n)
    }
}
struct HandoffPipeWriter(Arc<HandoffPipe>);
impl std::io::Write for HandoffPipeWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let mut g = self.0.inner.lock().unwrap();
        if g.closed {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "closed",
            ));
        }
        g.buf.extend_from_slice(data);
        self.0.cv.notify_all();
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct HandoffTestStarter {
    is_codex: bool,
    session_id: String,
    reply_text: String,
    prompts: Arc<Mutex<Vec<(String, String)>>>,
    cancelled: Arc<Mutex<Vec<String>>>,
    block_prompt: Arc<std::sync::atomic::AtomicBool>,
}
impl AcpStarter for HandoffTestStarter {
    fn start(
        &self,
        _binary: &str,
        _args: &[String],
    ) -> Result<agent_desk_core::acp::AcpTransport, agent_desk_core::models::CoreError> {
        use std::io::{BufRead, BufReader, Write};
        let to_srv = HandoffPipe::new();
        let to_cli = HandoffPipe::new();
        let to_srv_shut = Arc::clone(&to_srv);
        let to_cli_shut = Arc::clone(&to_cli);
        let reader = BufReader::new(HandoffPipeReader(to_srv));
        let mut writer = HandoffPipeWriter(to_cli);
        let is_codex = self.is_codex;
        let sid = self.session_id.clone();
        let reply = self.reply_text.clone();
        let prompts = Arc::clone(&self.prompts);
        let cancelled = Arc::clone(&self.cancelled);
        let block_prompt = Arc::clone(&self.block_prompt);

        let handle = std::thread::spawn(move || {
            for line in reader.lines().map_while(Result::ok) {
                let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
                let id = msg.get("id").cloned();
                if is_codex {
                    match method {
                        "initialize" => {
                            let _ = writeln!(
                                writer,
                                "{}",
                                json!({"jsonrpc":"2.0","id":id,"result":{"userAgent":"codex-test"}})
                            );
                        }
                        "thread/start" | "thread/resume" => {
                            let _ = writeln!(
                                writer,
                                "{}",
                                json!({"jsonrpc":"2.0","id":id,"result":{"thread":{"id":sid},"model":"gpt-5"}})
                            );
                        }
                        "turn/interrupt" => {
                            let req_tid = msg["params"]["threadId"]
                                .as_str()
                                .unwrap_or(&sid)
                                .to_string();
                            cancelled.lock().unwrap().push(req_tid.clone());
                            let _ = writeln!(
                                writer,
                                "{}",
                                json!({"jsonrpc":"2.0","id":id,"result":{}})
                            );
                            let _ = writeln!(
                                writer,
                                "{}",
                                json!({
                                    "jsonrpc":"2.0",
                                    "method":"turn/completed",
                                    "params":{"threadId":req_tid,"turn":{"id":"turn-1","status":"interrupted"}}
                                })
                            );
                        }
                        "turn/start" => {
                            let req_tid = msg["params"]["threadId"]
                                .as_str()
                                .unwrap_or(&sid)
                                .to_string();
                            let text = msg["params"]["input"][0]["text"]
                                .as_str()
                                .unwrap_or("")
                                .to_string();
                            prompts.lock().unwrap().push((req_tid.clone(), text));
                            let _ = writeln!(
                                writer,
                                "{}",
                                json!({"jsonrpc":"2.0","id":id,"result":{"turn":{"id":"turn-1","status":"inProgress"}}})
                            );
                            if block_prompt.load(std::sync::atomic::Ordering::Acquire) {
                                continue;
                            }
                            let _ = writeln!(
                                writer,
                                "{}",
                                json!({
                                    "jsonrpc":"2.0",
                                    "method":"item/agentMessage/delta",
                                    "params":{"threadId":req_tid,"turnId":"turn-1","itemId":"i1","delta":reply}
                                })
                            );
                            let _ = writeln!(
                                writer,
                                "{}",
                                json!({
                                    "jsonrpc":"2.0",
                                    "method":"turn/completed",
                                    "params":{"threadId":req_tid,"turn":{"id":"turn-1","status":"completed"}}
                                })
                            );
                        }
                        _ => {
                            if let Some(id_val) = id {
                                let _ = writeln!(
                                    writer,
                                    "{}",
                                    json!({"jsonrpc":"2.0","id":id_val,"result":{}})
                                );
                            }
                        }
                    }
                } else {
                    match method {
                        "initialize" => {
                            let _ = writeln!(
                                writer,
                                "{}",
                                json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":1,"agentCapabilities":{"loadSession":true}}})
                            );
                        }
                        "session/new" | "session/load" => {
                            let _ = writeln!(
                                writer,
                                "{}",
                                json!({"jsonrpc":"2.0","id":id,"result":{"sessionId":sid}})
                            );
                        }
                        "session/prompt" => {
                            let req_sid = msg["params"]["sessionId"]
                                .as_str()
                                .unwrap_or(&sid)
                                .to_string();
                            let text = msg["params"]["prompt"][0]["text"]
                                .as_str()
                                .unwrap_or("")
                                .to_string();
                            prompts.lock().unwrap().push((req_sid.clone(), text));
                            let _ = writeln!(
                                writer,
                                "{}",
                                json!({
                                    "jsonrpc":"2.0",
                                    "method":"session/update",
                                    "params":{
                                        "sessionId":req_sid,
                                        "update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":reply}}
                                    }
                                })
                            );
                            let _ = writeln!(
                                writer,
                                "{}",
                                json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"end_turn"}})
                            );
                        }
                        _ => {
                            if let Some(id_val) = id {
                                let _ = writeln!(
                                    writer,
                                    "{}",
                                    json!({"jsonrpc":"2.0","id":id_val,"result":{}})
                                );
                            }
                        }
                    }
                }
            }
        });
        let handle_cell = Mutex::new(Some(handle));
        Ok(agent_desk_core::acp::AcpTransport {
            stdin: Box::new(HandoffPipeWriter(to_srv_shut.clone())),
            stdout: Box::new(HandoffPipeReader(to_cli_shut.clone())),
            stderr: None,
            pid: None,
            shutdown: Box::new(move || {
                to_srv_shut.close();
                to_cli_shut.close();
                if let Some(h) = handle_cell.lock().unwrap().take() {
                    let _ = h.join();
                }
            }),
        })
    }
}

#[tokio::test]
async fn cross_agent_handoff_roundtrip_stop_delete_and_startup_message_order() {
    use agent_desk_core::handoff::{
        SessionAgentMeta, load_multi_agent_messages, load_session_agent_meta,
        save_multi_agent_message, save_session_agent_meta,
    };
    use agent_desk_core::models::ChatMessage;
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new("stage2f7-handoff");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj = temp.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let store =
        Arc::new(SettingsStore::open(temp.path().join(".agent-desk").join("state.db")).unwrap());

    let uri_json = json!([format!("file://{}", proj.display())])
        .to_string()
        .replace('\'', "''");
    let seed_sql = format!(
        "INSERT INTO conversation_summaries VALUES ('agy-h1', 'Handoff Session', '{uri_json}', 'CASCADE_RUN_STATUS_IDLE', '', '', 0, 0, 0, '2026-12-19T01:00:00Z');"
    );
    seed_antigravity_summaries_db(&paths.antigravity_summaries_db, &seed_sql);
    let tx_dir = paths
        .antigravity_brain_dir
        .join("agy-h1")
        .join(".system_generated")
        .join("logs");
    std::fs::create_dir_all(&tx_dir).unwrap();
    std::fs::write(
        tx_dir.join("transcript.jsonl"),
        concat!(
            r#"{"type":"USER_INPUT","content":"agy seed q","timestamp":"2026-12-19T01:00:00Z"}"#,
            "\n",
            r#"{"type":"PLANNER_RESPONSE","content":"agy seed a","timestamp":"2026-12-19T01:00:01Z"}"#,
            "\n"
        ),
    )
    .unwrap();

    save_multi_agent_message(
        &store,
        &ChatMessage {
            id: "s-ord:0".into(),
            session_id: "s-ord".into(),
            step_index: 0,
            role: "assistant".into(),
            content: "late-codex".into(),
            agent_type: Some(AgentType::Codex),
            backend_session_id: "codex-old".into(),
            source_step_index: Some(0),
            created_at_ms: 1_797_642_005_000,
            ..Default::default()
        },
    )
    .unwrap();
    save_multi_agent_message(
        &store,
        &ChatMessage {
            id: "s-ord:1".into(),
            session_id: "s-ord".into(),
            step_index: 1,
            role: "assistant".into(),
            content: "early-agy".into(),
            agent_type: Some(AgentType::Antigravity),
            backend_session_id: "s-ord".into(),
            source_step_index: Some(0),
            created_at_ms: 1_797_642_001_000,
            ..Default::default()
        },
    )
    .unwrap();
    let mut ord_meta = SessionAgentMeta {
        primary_backend_agent: Some(AgentType::Antigravity),
        active_agent: Some(AgentType::Codex),
        updated_at_ms: 1_797_642_005_000,
        ..Default::default()
    };
    ord_meta.handoff_watermarks.insert("codex".into(), 1);
    save_session_agent_meta(&store, "s-ord", &ord_meta).unwrap();

    let codex_prompts = Arc::new(Mutex::new(Vec::new()));
    let codex_cancelled = Arc::new(Mutex::new(Vec::new()));
    let codex_block = Arc::new(AtomicBool::new(false));
    let oc_prompts = Arc::new(Mutex::new(Vec::new()));
    let agy_prompts = Arc::new(Mutex::new(Vec::new()));
    let cline_prompts = Arc::new(Mutex::new(Vec::new()));

    let (runtime, _rx) = AgentRuntime::from_all_configs(
        AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-agy")),
            app_data_dir: "antigravity".into(),
            disable_sandbox: true,
            starter: Arc::new(HandoffTestStarter {
                is_codex: false,
                session_id: "agy-h1".into(),
                reply_text: "agy-reply".into(),
                prompts: Arc::clone(&agy_prompts),
                cancelled: Arc::new(Mutex::new(Vec::new())),
                block_prompt: Arc::new(AtomicBool::new(false)),
            }),
            agent_type: AgentType::Antigravity,
        },
        Some(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-cline")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter: Arc::new(HandoffTestStarter {
                is_codex: false,
                session_id: "cline-unused".into(),
                reply_text: "cline-reply".into(),
                prompts: Arc::clone(&cline_prompts),
                cancelled: Arc::new(Mutex::new(Vec::new())),
                block_prompt: Arc::new(AtomicBool::new(false)),
            }),
            agent_type: AgentType::Cline,
        }),
        None,
        None,
        Some(AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-oc")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter: Arc::new(HandoffTestStarter {
                is_codex: false,
                session_id: "oc-h1".into(),
                reply_text: "oc-reply".into(),
                prompts: Arc::clone(&oc_prompts),
                cancelled: Arc::new(Mutex::new(Vec::new())),
                block_prompt: Arc::new(AtomicBool::new(false)),
            }),
            agent_type: AgentType::OpenCode,
        }),
        Some(CodexConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-codex")),
            starter: Arc::new(HandoffTestStarter {
                is_codex: true,
                session_id: "cx-h1".into(),
                reply_text: "cx-reply".into(),
                prompts: Arc::clone(&codex_prompts),
                cancelled: Arc::clone(&codex_cancelled),
                block_prompt: Arc::clone(&codex_block),
            }),
            decision_timeout: Duration::from_secs(5),
        }),
        Some(make_default_auto_approve()),
    );
    let runtime = Arc::new(runtime);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".into(),
        port: 0,
        access_token: Some("secret-pin".into()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&runtime),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth = ("Authorization", "Bearer secret-pin");
    let json_ct = ("Content-Type", "application/json");

    let ord_msgs = load_multi_agent_messages(&store, "s-ord");
    assert_eq!(ord_msgs[0].content, "early-agy");
    assert_eq!(ord_msgs[1].content, "late-codex");
    assert_eq!(
        load_session_agent_meta(&store, "s-ord")
            .unwrap()
            .unwrap()
            .handoff_watermarks
            .get("codex"),
        Some(&0)
    );

    let bad_cline = send_http(
        addr,
        "POST",
        "/api/sessions/agy-h1/prompt",
        &[auth, json_ct],
        Some(
            &json!({
                "prompt": "look",
                "agentType": "cline",
                "attachments": [{"id":"img1","kind":"upload","name":"a.png","isImage":true}]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(bad_cline.status, 400, "body: {}", bad_cline.body);
    assert_eq!(bad_cline.json()["code"], "cline_image_unsupported");

    let wait_idle = |expected_agent: &'static str| async move {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let st = send_http(addr, "GET", "/api/state", &[auth], None).await;
            let body = st.json();
            let sessions = body["sessions"].as_array().unwrap();
            assert!(
                !sessions
                    .iter()
                    .any(|s| s["id"] == "codex-cx-h1" || s["id"] == "opencode-oc-h1"),
                "peer session leaked into /api/state: {sessions:?}"
            );
            let done = sessions.iter().any(|s| {
                s["id"] == "agy-h1"
                    && s["agentType"] == expected_agent
                    && s["isMultiAgent"] == true
                    && s["status"] == "idle"
            });
            let streaming_empty = !body["streamingTurns"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|t| t["sessionId"] == "agy-h1"));
            if done && streaming_empty {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for agy-h1 ({expected_agent}) idle: {body}"
            );
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    };

    let r1 = send_http(
        addr,
        "POST",
        "/api/sessions/agy-h1/prompt",
        &[auth, json_ct],
        Some(&json!({"prompt":"turn1 codex","agentType":"codex","model":"gpt-5"}).to_string()),
    )
    .await;
    assert_eq!(r1.status, 202, "body: {}", r1.body);
    wait_idle("codex").await;
    assert!(codex_prompts.lock().unwrap()[0].1.contains("agy seed a"));

    let r2 = send_http(
        addr,
        "POST",
        "/api/sessions/agy-h1/prompt",
        &[auth, json_ct],
        Some(&json!({"prompt":"turn2 oc","agentType":"opencode"}).to_string()),
    )
    .await;
    assert_eq!(r2.status, 202, "body: {}", r2.body);
    wait_idle("opencode").await;
    assert!(oc_prompts.lock().unwrap()[0].1.contains("cx-reply"));

    let r3 = send_http(
        addr,
        "POST",
        "/api/sessions/agy-h1/prompt",
        &[auth, json_ct],
        Some(&json!({"prompt":"turn3 codex","agentType":"codex"}).to_string()),
    )
    .await;
    assert_eq!(r3.status, 202, "body: {}", r3.body);
    wait_idle("codex").await;
    {
        let sent = codex_prompts.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert!(sent[1].1.contains("oc-reply"));
        assert!(!sent[1].1.contains("agy seed q"));
        assert!(!sent[1].1.contains("turn1 codex"));
    }

    let msgs_resp = send_http(addr, "GET", "/api/sessions/agy-h1/messages", &[auth], None).await;
    assert_eq!(msgs_resp.status, 200);
    let msgs_arr = msgs_resp.json()["messages"].as_array().cloned().unwrap();
    assert!(msgs_arr.len() >= 8);
    assert!(
        msgs_arr
            .iter()
            .any(|m| m["agentType"] == "codex" && m["backendSessionId"] == "codex-cx-h1")
    );

    codex_block.store(true, std::sync::atomic::Ordering::Release);
    let r4 = send_http(
        addr,
        "POST",
        "/api/sessions/agy-h1/prompt",
        &[auth, json_ct],
        Some(&json!({"prompt":"blocking turn","agentType":"codex"}).to_string()),
    )
    .await;
    assert_eq!(r4.status, 202, "body: {}", r4.body);
    let block_deadline = Instant::now() + Duration::from_secs(5);
    while codex_prompts.lock().unwrap().len() < 3 {
        assert!(Instant::now() < block_deadline, "blocking prompt not sent");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let stop_resp = send_http(addr, "POST", "/api/sessions/agy-h1/stop", &[auth], None).await;
    assert_eq!(stop_resp.status, 200, "body: {}", stop_resp.body);
    wait_idle("codex").await;
    assert!(
        codex_cancelled
            .lock()
            .unwrap()
            .contains(&"cx-h1".to_string())
    );

    let del_resp = send_http(addr, "DELETE", "/api/sessions/agy-h1", &[auth], None).await;
    assert_eq!(del_resp.status, 200, "body: {}", del_resp.body);
    assert!(load_session_agent_meta(&store, "agy-h1").unwrap().is_none());
    assert!(load_multi_agent_messages(&store, "agy-h1").is_empty());
    let final_state = send_http(addr, "GET", "/api/state", &[auth], None).await;
    let final_sessions = final_state.json()["sessions"].as_array().cloned().unwrap();
    assert!(!final_sessions.iter().any(|s| {
        let id = s["id"].as_str().unwrap_or("");
        id == "agy-h1" || id == "codex-cx-h1" || id == "opencode-oc-h1"
    }));

    handle.shutdown();
    runtime.shutdown();
}

#[tokio::test]
async fn ls_permission_poller_surfaces_decides_guards_double_tap_and_handles_subagent_auto_approve()
{
    use agent_desk_core::antigravity_ls::{
        LsPermissionTarget, LsResolveError, WaitingInteraction, format_ls_permission_id,
    };
    use agent_desk_core::questions::AskQuestionItem;
    use agent_desk_server::LsPermissionHooks;

    let temp = TempDir::new("stage2g-ls-poll");
    let paths = WorkspacePaths::from_home(temp.path());
    let proj = temp.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let store =
        Arc::new(SettingsStore::open(temp.path().join(".agent-desk").join("state.db")).unwrap());
    let uri_json = json!([format!("file://{}", proj.display())])
        .to_string()
        .replace('\'', "''");
    let seed_sql = format!(
        "INSERT INTO conversation_summaries VALUES ('conv-ls-parent-1', 'LS Parent', '{uri_json}', 'CASCADE_RUN_STATUS_RUNNING', '', '', 0, 0, 0, '2026-12-19T01:00:00Z');
         INSERT INTO conversation_summaries VALUES ('conv-ls-sub-1', 'LS Sub', '{uri_json}', 'CASCADE_RUN_STATUS_RUNNING', '', 'conv-ls-parent-1', 1, 0, 0, '2026-12-19T01:00:01Z');
         INSERT INTO conversation_summaries VALUES ('agy-draft-skip', 'Draft Skip', '{uri_json}', 'CASCADE_RUN_STATUS_RUNNING', '', '', 0, 0, 0, '2026-12-19T01:00:02Z');"
    );
    seed_antigravity_summaries_db(&paths.antigravity_summaries_db, &seed_sql);

    let (runtime, _rx) = AgentRuntime::from_all_configs(
        AcpConfig {
            home_dir: None,
            binary_path: None,
            app_data_dir: "antigravity".into(),
            disable_sandbox: true,
            starter: Arc::new(FakeAcpStarter::new("unused", "unused")),
            agent_type: AgentType::Antigravity,
        },
        None,
        None,
        None,
        None,
        None,
        Some(make_default_auto_approve()),
    );
    let runtime = Arc::new(runtime);
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".into(),
        port: 0,
        access_token: Some("secret-pin".into()),
        home_dir: Some(temp.path().to_path_buf()),
        enable_ls_permission_poller: false,
        ..Default::default()
    };
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&runtime),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let ui_rx = handle.subscribe_ui_events();
    let auth = ("Authorization", "Bearer secret-pin");
    let json_ct = ("Content-Type", "application/json");

    let parent_waiting: Arc<Mutex<Option<(WaitingInteraction, bool)>>> = Arc::new(Mutex::new(None));
    let sub_waiting: Arc<Mutex<Option<(WaitingInteraction, bool)>>> = Arc::new(Mutex::new(None));
    let saw_draft_poll = Arc::new(std::sync::atomic::AtomicBool::new(false));
    type ResolvedLsCall = (
        String,
        Option<LsPermissionTarget>,
        bool,
        Option<String>,
        usize,
    );
    let resolved_calls: Arc<Mutex<Vec<ResolvedLsCall>>> = Arc::new(Mutex::new(Vec::new()));
    let hold_resolve = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let in_resolve = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let return_no_waiting = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let pw = Arc::clone(&parent_waiting);
    let sw = Arc::clone(&sub_waiting);
    let sdp = Arc::clone(&saw_draft_poll);
    let rc = Arc::clone(&resolved_calls);
    let hr = Arc::clone(&hold_resolve);
    let ir = Arc::clone(&in_resolve);
    let rnw = Arc::clone(&return_no_waiting);
    handle.set_ls_permission_hooks(LsPermissionHooks {
        inspect: Arc::new(move |cascade_id: &str| {
            if cascade_id == "agy-draft-skip" {
                sdp.store(true, std::sync::atomic::Ordering::Release);
                return (None, true);
            }
            let slot = if cascade_id == "conv-ls-parent-1" {
                pw.lock().unwrap().clone()
            } else {
                sw.lock().unwrap().clone()
            };
            match slot {
                Some((w, r)) => (Some(w), r),
                None => (None, true),
            }
        }),
        resolve: Arc::new(move |cascade_id, target, allow, opt, answers| {
            ir.store(true, std::sync::atomic::Ordering::Release);
            let wait_deadline = Instant::now() + Duration::from_secs(2);
            while hr.load(std::sync::atomic::Ordering::Acquire) && Instant::now() < wait_deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if rnw.load(std::sync::atomic::Ordering::Acquire) {
                return Err(LsResolveError::NoWaitingInteraction);
            }
            rc.lock().unwrap().push((
                cascade_id.to_string(),
                target.cloned(),
                allow,
                opt.map(str::to_string),
                answers.map_or(0, |a| a.len()),
            ));
            Ok(())
        }),
    });

    // 1. Poll surfaces parent askQuestion LS permission + UI event and skips synthetic `agy-*` draft IDs.
    let ask_w = WaitingInteraction {
        trajectory_id: "traj-p1".into(),
        step_index: 4,
        interaction_kind: "askQuestion".into(),
        tool_name: "ask_question".into(),
        summary: "Pick DB?".into(),
        options: vec!["SQLite".into(), "Postgres".into()],
        questions: vec![AskQuestionItem {
            question: "Pick DB?".into(),
            options: vec!["SQLite".into(), "Postgres".into()],
            is_multi_select: false,
        }],
        args_json: "{}".into(),
    };
    let ask_perm_id = format_ls_permission_id("conv-ls-parent-1", &ask_w);
    *parent_waiting.lock().unwrap() = Some((ask_w, true));
    let st1 = handle.poll_ls_permissions_once();
    assert_eq!(st1.surfaced, 1);
    assert!(
        !saw_draft_poll.load(std::sync::atomic::Ordering::Acquire),
        "expected synthetic agy-draft-skip id not to be polled"
    );
    let mut saw_ui_req = false;
    while let Ok(ev) = ui_rx.recv_timeout(Duration::from_millis(100)) {
        if matches!(ev, ServerUiEvent::HookPermissionRequested(ref p) if p.id == ask_perm_id) {
            saw_ui_req = true;
            break;
        }
    }
    assert!(saw_ui_req, "expected HookPermissionRequested for LS perm");

    let state_json = send_http(addr, "GET", "/api/state", &[auth], None)
        .await
        .json();
    assert!(
        state_json["pendingPermissions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == ask_perm_id)
    );

    // 2. Decide with structured answers while holding resolve -> concurrent double-tap returns 409.
    in_resolve.store(false, std::sync::atomic::Ordering::Release);
    hold_resolve.store(true, std::sync::atomic::Ordering::Release);
    let url_decide = format!("/api/permissions/{ask_perm_id}/decide");
    let body_decide = json!({
        "allow": true,
        "answers": [{ "question": "Pick DB?", "selectedOptions": ["SQLite"], "customText": "", "skipped": false }]
    })
    .to_string();
    let url_c = url_decide.clone();
    let body_c = body_decide.clone();
    let fut1 = tokio::spawn(async move {
        send_http(addr, "POST", &url_c, &[auth, json_ct], Some(&body_c)).await
    });
    let enter_deadline = Instant::now() + Duration::from_secs(2);
    while !in_resolve.load(std::sync::atomic::Ordering::Acquire) && Instant::now() < enter_deadline
    {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        in_resolve.load(std::sync::atomic::Ordering::Acquire),
        "first decide request should have entered resolve hook"
    );
    let fut2 = send_http(
        addr,
        "POST",
        &url_decide,
        &[auth, json_ct],
        Some(&body_decide),
    )
    .await;
    hold_resolve.store(false, std::sync::atomic::Ordering::Release);
    let res1 = fut1.await.unwrap();
    let statuses = [res1.status, fut2.status];
    assert!(
        statuses.contains(&200) && statuses.contains(&409),
        "got: {statuses:?}"
    );
    {
        let calls = resolved_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "conv-ls-parent-1");
        assert_eq!(calls[0].4, 1);
    }

    // 3. Stale NoWaitingInteraction closes card cleanly with 200.
    let stale_w = WaitingInteraction {
        trajectory_id: "traj-p2".into(),
        step_index: 9,
        interaction_kind: "runCommand".into(),
        tool_name: "run_command".into(),
        summary: "ls".into(),
        options: Vec::new(),
        questions: Vec::new(),
        args_json: "{}".into(),
    };
    let stale_id = format_ls_permission_id("conv-ls-parent-1", &stale_w);
    *parent_waiting.lock().unwrap() = Some((stale_w, true));
    assert_eq!(handle.poll_ls_permissions_once().surfaced, 1);
    return_no_waiting.store(true, std::sync::atomic::Ordering::Release);
    let stale_res = send_http(
        addr,
        "POST",
        &format!("/api/permissions/{stale_id}/decide"),
        &[auth, json_ct],
        Some(&json!({ "allow": true }).to_string()),
    )
    .await;
    assert_eq!(stale_res.status, 200);
    return_no_waiting.store(false, std::sync::atomic::Ordering::Release);

    // 4. Subagent LS permission rolls up onto parent; toggling Auto-Approve on parent sweeps subagent LS perm.
    *parent_waiting.lock().unwrap() = None;
    let sub_w = WaitingInteraction {
        trajectory_id: "traj-sub".into(),
        step_index: 2,
        interaction_kind: "runCommand".into(),
        tool_name: "run_command".into(),
        summary: "cargo check".into(),
        options: Vec::new(),
        questions: Vec::new(),
        args_json: "{}".into(),
    };
    let sub_perm_id = format_ls_permission_id("conv-ls-sub-1", &sub_w);
    *sub_waiting.lock().unwrap() = Some((sub_w, true));
    assert_eq!(handle.poll_ls_permissions_once().surfaced, 1);
    let sub_state = send_http(addr, "GET", "/api/state", &[auth], None)
        .await
        .json();
    let parent_entry = sub_state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "conv-ls-parent-1")
        .expect("parent session present");
    assert_eq!(parent_entry["status"], "waiting_permission");
    assert!(
        parent_entry["subagents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|sub| sub["id"] == "conv-ls-sub-1" && sub["hasPendingPermission"] == true)
    );

    let aa_resp = send_http(
        addr,
        "POST",
        "/api/settings/auto-approve",
        &[auth, json_ct],
        Some(
            &json!({ "scope": "session", "target": "conv-ls-parent-1", "enabled": true })
                .to_string(),
        ),
    )
    .await;
    assert_eq!(aa_resp.status, 200, "body: {}", aa_resp.body);
    let after_sweep = send_http(addr, "GET", "/api/state", &[auth], None)
        .await
        .json();
    assert!(
        !after_sweep["pendingPermissions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == sub_perm_id),
        "expected parent Auto-Approve toggle to sweep subagent LS permission"
    );

    // 5. Turn Auto-Approve off, surface fresh LS perm, Stop session clears it and suppresses immediate re-poll.
    let aa_off = send_http(
        addr,
        "POST",
        "/api/settings/auto-approve",
        &[auth, json_ct],
        Some(
            &json!({ "scope": "session", "target": "conv-ls-parent-1", "enabled": false })
                .to_string(),
        ),
    )
    .await;
    assert_eq!(aa_off.status, 200, "body: {}", aa_off.body);
    *sub_waiting.lock().unwrap() = None;
    let stop_w = WaitingInteraction {
        trajectory_id: "traj-p3".into(),
        step_index: 12,
        interaction_kind: "runCommand".into(),
        tool_name: "run_command".into(),
        summary: "sleep 10".into(),
        options: Vec::new(),
        questions: Vec::new(),
        args_json: "{}".into(),
    };
    let stop_perm_id = format_ls_permission_id("conv-ls-parent-1", &stop_w);
    *parent_waiting.lock().unwrap() = Some((stop_w, true));
    assert_eq!(handle.poll_ls_permissions_once().surfaced, 1);

    let stop_resp = send_http(
        addr,
        "POST",
        "/api/sessions/conv-ls-parent-1/stop",
        &[auth],
        None,
    )
    .await;
    assert_eq!(stop_resp.status, 200, "body: {}", stop_resp.body);

    let after_stop = send_http(addr, "GET", "/api/state", &[auth], None)
        .await
        .json();
    assert!(
        !after_stop["pendingPermissions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == stop_perm_id),
        "expected Stop to clear pending LS permission"
    );
    assert_eq!(
        handle.poll_ls_permissions_once().surfaced,
        0,
        "expected stopped LS permission to remain suppressed for 3s"
    );

    handle.shutdown();
    runtime.shutdown();
}

type TunnelStateCallback = Arc<dyn Fn(agent_desk_core::tunnel::TunnelState) + Send + Sync>;

struct FakeServerTunnelBackend {
    last_port: Mutex<Option<u16>>,
    last_cb: Mutex<Option<TunnelStateCallback>>,
    stop_calls: AtomicUsize,
}

impl FakeServerTunnelBackend {
    fn new() -> Self {
        Self {
            last_port: Mutex::new(None),
            last_cb: Mutex::new(None),
            stop_calls: AtomicUsize::new(0),
        }
    }

    fn emit(&self, state: agent_desk_core::tunnel::TunnelState) {
        if let Some(cb) = self.last_cb.lock().unwrap().clone() {
            cb(state);
        }
    }
}

impl agent_desk_server::TunnelBackend for FakeServerTunnelBackend {
    fn start(
        &self,
        port: u16,
        on_state: Arc<dyn Fn(agent_desk_core::tunnel::TunnelState) + Send + Sync>,
    ) -> Result<(), String> {
        *self.last_port.lock().unwrap() = Some(port);
        *self.last_cb.lock().unwrap() = Some(on_state);
        Ok(())
    }

    fn stop(&self) {
        self.stop_calls.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn live_server_settings_update_auth_node_name_roots_and_port_restart_flag() {
    let temp = TempDir::new("live-settings");
    let home = temp.path();
    let root_a = home.join("root-a");
    let root_b = home.join("root-b");
    std::fs::create_dir_all(&root_a).unwrap();
    std::fs::create_dir_all(&root_b).unwrap();

    let paths = WorkspacePaths::from_home(home);
    let store = Arc::new(SettingsStore::open(home.join(".agent-desk").join("state.db")).unwrap());
    let (runtime, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(home)));
    let runtime = Arc::new(runtime);
    let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(
        FakeSleepInhibitor::new(),
    )));
    let auto_approve = make_default_auto_approve();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        home_dir: Some(home.to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&runtime),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        auto_approve,
    )
    .unwrap();
    let addr = handle.local_addr();
    let ui_rx = handle.subscribe_ui_events();

    // Open mode initially -> /api/state returns 200.
    let open_health = send_http(addr, "GET", "/api/health", &[], None)
        .await
        .json();
    assert_eq!(open_health["authRequired"], false);
    assert_eq!(
        send_http(addr, "GET", "/api/state", &[], None).await.status,
        200
    );

    // Enable PIN + nodeName + allowed_roots + different configured port.
    let target_port = addr.port().checked_add(1).unwrap_or(addr.port() - 1);
    let next = agent_desk_core::settings_store::RemoteServerSettings {
        port: target_port,
        access_token: Some("PIN-9999".to_string()),
        node_name: "Mac Studio Home".to_string(),
        allowed_roots: vec![root_a.to_string_lossy().into_owned()],
        auto_start_tunnel: false,
    };
    let applied = handle.apply_live_settings(&next, home).unwrap();
    assert!(applied.port_restart_required);
    assert_eq!(applied.settings.node_name, "Mac Studio Home");
    assert_eq!(applied.settings.node_id, "mac-studio-home");
    assert_eq!(applied.settings.configured_port, target_port);

    // Persisted in state.db.
    assert_eq!(
        store.get_remote_server_settings().unwrap(),
        Some(next.clone())
    );

    // Health and auth update immediately.
    let locked_health = send_http(addr, "GET", "/api/health", &[], None)
        .await
        .json();
    assert_eq!(locked_health["authRequired"], true);
    assert_eq!(locked_health["nodeName"], "Mac Studio Home");
    assert_eq!(
        send_http(addr, "GET", "/api/state", &[], None).await.status,
        401
    );

    let verify = send_http(
        addr,
        "POST",
        "/api/auth/verify",
        &[("Content-Type", "application/json")],
        Some(r#"{"token":"PIN-9999"}"#),
    )
    .await;
    assert_eq!(verify.status, 200);

    let auth = ("Authorization", "Bearer PIN-9999");
    let locked_state = send_http(addr, "GET", "/api/state", &[auth], None)
        .await
        .json();
    assert_eq!(locked_state["nodeName"], "Mac Studio Home");

    // allowed_roots enforced live: root_b rejected (403), root_a accepted (200).
    let root_b_enc: String =
        url::form_urlencoded::byte_serialize(root_b.to_string_lossy().as_bytes()).collect();
    let root_a_enc: String =
        url::form_urlencoded::byte_serialize(root_a.to_string_lossy().as_bytes()).collect();
    let root_b_q = format!("/api/workspace-files?workspacePath={root_b_enc}");
    let root_a_q = format!("/api/workspace-files?workspacePath={root_a_enc}");
    assert_eq!(
        send_http(addr, "GET", &root_b_q, &[auth], None)
            .await
            .status,
        403
    );
    assert_eq!(
        send_http(addr, "GET", &root_a_q, &[auth], None)
            .await
            .status,
        200
    );

    // Saving non-existent root is rejected without mutating live settings.
    let bad_root = agent_desk_core::settings_store::RemoteServerSettings {
        allowed_roots: vec![home.join("does-not-exist").to_string_lossy().into_owned()],
        ..next.clone()
    };
    assert!(handle.apply_live_settings(&bad_root, home).is_err());
    assert_eq!(
        handle.live_settings().access_token.as_deref(),
        Some("PIN-9999")
    );

    // Disable PIN live -> open mode restored immediately.
    let open_again = agent_desk_core::settings_store::RemoteServerSettings {
        port: addr.port(),
        access_token: None,
        ..next
    };
    let applied_open = handle.apply_live_settings(&open_again, home).unwrap();
    assert!(!applied_open.port_restart_required);
    assert_eq!(
        send_http(addr, "GET", "/api/state", &[], None).await.status,
        200
    );

    // ServerStatusUpdated emitted.
    let mut saw_status_update = false;
    while let Ok(ev) = ui_rx.try_recv() {
        if matches!(ev, ServerUiEvent::ServerStatusUpdated(_)) {
            saw_status_update = true;
        }
    }
    assert!(saw_status_update);

    handle.shutdown();
    runtime.shutdown();
}

#[tokio::test]
async fn tunnel_lifecycle_updates_access_urls_ui_events_and_ws_clients() {
    let temp = TempDir::new("tunnel-lifecycle");
    let home = temp.path();
    let paths = WorkspacePaths::from_home(home);
    let (runtime, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(home)));
    let runtime = Arc::new(runtime);
    let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(
        FakeSleepInhibitor::new(),
    )));
    let auto_approve = make_default_auto_approve();
    let backend = Arc::new(FakeServerTunnelBackend::new());
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        home_dir: Some(home.to_path_buf()),
        ..Default::default()
    };

    let handle = agent_desk_server::start_embedded_server_on_ephemeral_port_with_tunnel(
        cfg,
        paths,
        Arc::clone(&runtime),
        AppInfo::default(),
        keep_awake,
        None,
        auto_approve,
        backend.clone(),
    )
    .unwrap();
    let addr = handle.local_addr();
    let ui_rx = handle.subscribe_ui_events();

    let mut ws = RawWsClient::connect(addr, "/ws").await.unwrap();
    let hello = read_ws_until(&mut ws, |v| v["type"] == "hello").await;
    assert_eq!(hello["type"], "hello");

    assert_eq!(
        handle.start_tunnel(),
        agent_desk_server::TunnelState::Starting
    );
    assert_eq!(*backend.last_port.lock().unwrap(), Some(addr.port()));

    backend.emit(agent_desk_server::TunnelState::Running {
        public_url: "https://live-demo.ngrok-free.app".to_string(),
    });

    // Access URLs now prepend Tunnel endpoint.
    let urls = handle.access_urls();
    assert_eq!(
        urls[0].kind,
        agent_desk_core::network::AccessUrlKind::Tunnel
    );
    assert_eq!(urls[0].url, "https://live-demo.ngrok-free.app");

    // WS receives accessUrlsUpdated with tunnel at index 0.
    let ws_msg = read_ws_until(&mut ws, |v| v["type"] == "accessUrlsUpdated").await;
    assert_eq!(ws_msg["accessUrls"][0]["kind"], "tunnel");
    assert_eq!(
        ws_msg["accessUrls"][0]["url"],
        "https://live-demo.ngrok-free.app"
    );

    // Stop removes tunnel endpoint and broadcasts updated accessUrls.
    assert_eq!(
        handle.stop_tunnel(),
        agent_desk_server::TunnelState::Stopped
    );
    let urls_after = handle.access_urls();
    assert!(
        urls_after
            .iter()
            .all(|u| u.kind != agent_desk_core::network::AccessUrlKind::Tunnel)
    );

    let ws_after = read_ws_until(&mut ws, |v| v["type"] == "accessUrlsUpdated").await;
    assert!(
        ws_after["accessUrls"]
            .as_array()
            .unwrap()
            .iter()
            .all(|u| u["kind"] != "tunnel")
    );

    let mut saw_running = false;
    while let Ok(ev) = ui_rx.try_recv() {
        if matches!(
            ev,
            ServerUiEvent::TunnelStateChanged(agent_desk_server::TunnelState::Running { .. })
        ) {
            saw_running = true;
        }
    }
    assert!(saw_running);

    handle.shutdown();
    assert!(backend.stop_calls.load(Ordering::SeqCst) >= 2);
    runtime.shutdown();
}

struct EmptyTestEditorEnv;

impl agent_desk_core::editors::EditorEnv for EmptyTestEditorEnv {
    fn os_name(&self) -> &str {
        "macos"
    }

    fn home_dir(&self) -> Option<PathBuf> {
        None
    }

    fn look_path(&self, _name: &str) -> Option<PathBuf> {
        None
    }

    fn stat_kind(&self, _path: &Path) -> agent_desk_core::editors::EditorFileKind {
        agent_desk_core::editors::EditorFileKind::Missing
    }

    fn launch(&self, _cmd: &agent_desk_core::editors::LaunchCommand) -> Result<(), String> {
        Ok(())
    }
}

struct MockStage5EditorEnv {
    home: PathBuf,
    launched: Mutex<Vec<agent_desk_core::editors::LaunchCommand>>,
    has_zed: AtomicBool,
}

impl agent_desk_core::editors::EditorEnv for MockStage5EditorEnv {
    fn os_name(&self) -> &str {
        "macos"
    }

    fn home_dir(&self) -> Option<PathBuf> {
        Some(self.home.clone())
    }

    fn look_path(&self, name: &str) -> Option<PathBuf> {
        match name {
            "code" => Some(PathBuf::from("/usr/local/bin/code")),
            "zed" if self.has_zed.load(Ordering::SeqCst) => {
                Some(PathBuf::from("/usr/local/bin/zed"))
            }
            "open" => Some(PathBuf::from("/usr/bin/open")),
            _ => None,
        }
    }

    fn stat_kind(&self, _path: &Path) -> agent_desk_core::editors::EditorFileKind {
        agent_desk_core::editors::EditorFileKind::Missing
    }

    fn launch(&self, cmd: &agent_desk_core::editors::LaunchCommand) -> Result<(), String> {
        self.launched.lock().unwrap().push(cmd.clone());
        Ok(())
    }
}

struct MockStage5CloneRunner {
    fail_with: Mutex<Option<String>>,
    delay: Duration,
}

impl agent_desk_core::projectfs::GitCloneRunner for MockStage5CloneRunner {
    fn clone_repo(
        &self,
        _clone_url: &str,
        target_path: &Path,
        _extra_env: &[(String, String)],
        cancel: &AtomicBool,
        _timeout: Duration,
    ) -> Result<(), String> {
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        if cancel.load(Ordering::SeqCst) {
            return Err("cancelled".to_string());
        }
        if let Some(msg) = self.fail_with.lock().unwrap().clone() {
            std::fs::create_dir_all(target_path).unwrap();
            return Err(msg);
        }
        std::fs::create_dir_all(target_path.join(".git")).unwrap();
        Ok(())
    }
}

fn seed_stage5_hub_db(hub_db: &Path) {
    let _ = SettingsStore::open(hub_db.to_path_buf()).unwrap();
}

#[tokio::test]
async fn stage5_fs_import_create_and_workspace_dir_endpoints() {
    let temp = TempDir::new("stage5-fs");
    let home = temp.path();
    let ws = home.join("Documents/ws");
    let existing = ws.join("existing-app");
    std::fs::create_dir_all(existing.join(".git")).unwrap();
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::create_dir_all(home.join(".agent-desk")).unwrap();

    let paths = WorkspacePaths::from_home(home);
    seed_stage5_hub_db(&paths.hub_db);
    let store = Arc::new(SettingsStore::open(home.join(".agent-desk/state.db")).unwrap());
    let (runtime, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(home)));
    let runtime = Arc::new(runtime);
    let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(
        FakeSleepInhibitor::new(),
    )));
    let editor_env = Arc::new(MockStage5EditorEnv {
        home: home.to_path_buf(),
        launched: Mutex::new(Vec::new()),
        has_zed: AtomicBool::new(false),
    });
    let clone_runner = Arc::new(MockStage5CloneRunner {
        fail_with: Mutex::new(None),
        delay: Duration::ZERO,
    });
    let handle = agent_desk_server::start_embedded_server_on_ephemeral_port_for_stage5_test(
        ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            home_dir: Some(home.to_path_buf()),
            ..Default::default()
        },
        paths,
        Arc::clone(&runtime),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
        editor_env,
        clone_runner,
    )
    .unwrap();
    let addr = handle.local_addr();

    let dirs = send_http(addr, "GET", "/api/fs/dirs", &[], None).await;
    assert_eq!(dirs.status, 200);
    let dirs_json = dirs.json();
    assert!(dirs_json["entries"].is_array());

    let json_hdr = [("Content-Type", "application/json")];
    let import_ok = send_http(
        addr,
        "POST",
        "/api/projects/import-local",
        &json_hdr,
        Some(&json!({ "path": existing.to_string_lossy() }).to_string()),
    )
    .await;
    assert_eq!(import_ok.status, 201, "body={}", import_ok.body);
    assert_eq!(import_ok.json()["project"]["name"], "existing-app");

    let import_dup = send_http(
        addr,
        "POST",
        "/api/projects/import-local",
        &json_hdr,
        Some(&json!({ "path": existing.to_string_lossy() }).to_string()),
    )
    .await;
    assert_eq!(import_dup.status, 409);

    let import_sens = send_http(
        addr,
        "POST",
        "/api/projects/import-local",
        &json_hdr,
        Some(&json!({ "path": home.join(".ssh").to_string_lossy() }).to_string()),
    )
    .await;
    assert_eq!(import_sens.status, 400);

    let import_outside = send_http(
        addr,
        "POST",
        "/api/projects/import-local",
        &json_hdr,
        Some(&json!({ "path": "/tmp" }).to_string()),
    )
    .await;
    assert_eq!(import_outside.status, 400);

    let created = send_http(
        addr,
        "POST",
        "/api/projects/create-local",
        &json_hdr,
        Some(
            &json!({
                "name": "brand-new",
                "parentDir": ws.to_string_lossy(),
                "initGit": true
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(created.status, 201, "body={}", created.body);
    assert!(ws.join("brand-new/.git").exists());

    let created_dup = send_http(
        addr,
        "POST",
        "/api/projects/create-local",
        &json_hdr,
        Some(
            &json!({
                "name": "brand-new",
                "parentDir": ws.to_string_lossy(),
                "initGit": false
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(created_dup.status, 409);

    let patch_ws = send_http(
        addr,
        "PATCH",
        "/api/settings/workspace-dir",
        &json_hdr,
        Some(&json!({ "path": ws.to_string_lossy() }).to_string()),
    )
    .await;
    assert_eq!(patch_ws.status, 200);
    let canon_ws = std::fs::canonicalize(&ws).unwrap();
    assert_eq!(
        patch_ws.json()["defaultWorkspaceDir"],
        canon_ws.to_string_lossy().as_ref()
    );

    // Enforce live allowed_roots BEFORE creating any directory on disk.
    let allowed = ws.join("allowed");
    let forbidden_parent = ws.join("forbidden");
    std::fs::create_dir_all(&allowed).unwrap();
    handle
        .apply_live_settings(
            &agent_desk_core::settings_store::RemoteServerSettings {
                port: addr.port(),
                allowed_roots: vec![allowed.to_string_lossy().into_owned()],
                ..Default::default()
            },
            home,
        )
        .unwrap();
    let blocked_create = send_http(
        addr,
        "POST",
        "/api/projects/create-local",
        &json_hdr,
        Some(
            &json!({
                "name": "should-not-exist",
                "parentDir": forbidden_parent.to_string_lossy(),
                "initGit": false
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(blocked_create.status, 400);
    assert!(!forbidden_parent.join("should-not-exist").exists());

    handle.shutdown();
    runtime.shutdown();
}

#[tokio::test]
async fn stage5_clone_async_ws_broadcast_duplicate_guard_and_token_redaction() {
    let temp = TempDir::new("stage5-clone");
    let home = temp.path();
    let ws = home.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let paths = WorkspacePaths::from_home(home);
    seed_stage5_hub_db(&paths.hub_db);
    let store = Arc::new(SettingsStore::open(home.join(".agent-desk/state.db")).unwrap());
    let (runtime, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(home)));
    let runtime = Arc::new(runtime);
    let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(
        FakeSleepInhibitor::new(),
    )));
    let editor_env = Arc::new(MockStage5EditorEnv {
        home: home.to_path_buf(),
        launched: Mutex::new(Vec::new()),
        has_zed: AtomicBool::new(false),
    });
    let clone_runner = Arc::new(MockStage5CloneRunner {
        fail_with: Mutex::new(None),
        delay: Duration::from_millis(80),
    });
    let handle = agent_desk_server::start_embedded_server_on_ephemeral_port_for_stage5_test(
        ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            home_dir: Some(home.to_path_buf()),
            ..Default::default()
        },
        paths,
        Arc::clone(&runtime),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
        editor_env,
        Arc::clone(&clone_runner) as Arc<dyn agent_desk_core::projectfs::GitCloneRunner>,
    )
    .unwrap();
    let addr = handle.local_addr();
    let mut ws_stream = RawWsClient::connect(addr, "/ws").await.unwrap();
    let _ = read_ws_until(&mut ws_stream, |v| v["type"] == "hello").await;

    let json_hdr = [("Content-Type", "application/json")];
    let started = send_http(
        addr,
        "POST",
        "/api/projects/clone",
        &json_hdr,
        Some(
            &json!({
                "url": "https://github.com/acme/demo-repo.git",
                "parentDir": ws.to_string_lossy(),
                "folderName": "demo-repo"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(started.status, 202, "body={}", started.body);
    assert_eq!(started.json()["job"]["status"], "cloning");

    let dup = send_http(
        addr,
        "POST",
        "/api/projects/clone",
        &json_hdr,
        Some(
            &json!({
                "url": "https://github.com/acme/demo-repo.git",
                "parentDir": ws.to_string_lossy(),
                "folderName": "demo-repo"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(dup.status, 409);

    let done_ws = read_ws_until(&mut ws_stream, |v| {
        v["type"] == "projectCloneJobsUpdated"
            && v["projectCloneJobs"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|j| j["status"] == "done"))
    })
    .await;
    assert!(done_ws["projectCloneJobs"][0]["project"]["name"] == "demo-repo");

    let state = send_http(addr, "GET", "/api/state", &[], None).await;
    assert_eq!(state.status, 200);
    assert!(
        state.json()["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "demo-repo")
    );

    // Token redaction on clone failure.
    let secret = "ghp_secret_token+42";
    *clone_runner.fail_with.lock().unwrap() = Some(format!("fatal: auth rejected for {secret}"));
    let fail_started = send_http(
        addr,
        "POST",
        "/api/projects/clone",
        &json_hdr,
        Some(
            &json!({
                "url": "https://github.com/acme/private-repo.git",
                "parentDir": ws.to_string_lossy(),
                "token": secret
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(fail_started.status, 202, "body={}", fail_started.body);
    let failed_job_id = fail_started.json()["job"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let failed_ws = read_ws_until(&mut ws_stream, |v| {
        v["type"] == "projectCloneJobsUpdated"
            && v["projectCloneJobs"].as_array().is_some_and(|arr| {
                arr.iter()
                    .any(|j| j["id"] == failed_job_id && j["status"] == "failed")
            })
    })
    .await;
    let err_msg = failed_ws["projectCloneJobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["id"] == failed_job_id)
        .unwrap()["error"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!err_msg.contains(secret), "secret leaked: {err_msg}");
    assert!(err_msg.contains("[REDACTED]"));

    handle.shutdown();
    runtime.shutdown();
}

#[tokio::test]
async fn stage5_unregister_hide_unhide_clean_and_local_editor_guard() {
    let temp = TempDir::new("stage5-manage-editors");
    let home = temp.path();
    let active_dir = home.join("ws/active-proj");
    let idle_dir = home.join("ws/idle-proj");
    std::fs::create_dir_all(&active_dir).unwrap();
    std::fs::create_dir_all(&idle_dir).unwrap();
    std::fs::write(active_dir.join("main.rs"), "fn main() {}\n").unwrap();

    let paths = WorkspacePaths::from_home(home);
    seed_stage5_hub_db(&paths.hub_db);
    {
        let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
        hub_store
            .set_kv(
                "session",
                "s-active",
                &json!({
                    "id": "s-active",
                    "projectName": "active-proj",
                    "workspacePath": active_dir.to_string_lossy(),
                    "status": "running"
                })
                .to_string(),
            )
            .unwrap();
        hub_store
            .set_kv(
                "session",
                "s-idle",
                &json!({
                    "id": "s-idle",
                    "projectName": "idle-proj",
                    "workspacePath": idle_dir.to_string_lossy(),
                    "status": "idle"
                })
                .to_string(),
            )
            .unwrap();
    }

    let store = Arc::new(SettingsStore::open(home.join(".agent-desk/state.db")).unwrap());
    let (runtime, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(home)));
    let runtime = Arc::new(runtime);
    let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(
        FakeSleepInhibitor::new(),
    )));
    let editor_env = Arc::new(MockStage5EditorEnv {
        home: home.to_path_buf(),
        launched: Mutex::new(Vec::new()),
        has_zed: AtomicBool::new(false),
    });
    let clone_runner = Arc::new(MockStage5CloneRunner {
        fail_with: Mutex::new(None),
        delay: Duration::ZERO,
    });
    let handle = agent_desk_server::start_embedded_server_on_ephemeral_port_for_stage5_test(
        ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            home_dir: Some(home.to_path_buf()),
            ..Default::default()
        },
        paths,
        Arc::clone(&runtime),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
        Arc::clone(&editor_env) as Arc<dyn agent_desk_core::editors::EditorEnv>,
        clone_runner,
    )
    .unwrap();
    let addr = handle.local_addr();

    let json_hdr = [("Content-Type", "application/json")];
    // Register idle project and create a group inside it, then unregister (group cascades).
    let imported = send_http(
        addr,
        "POST",
        "/api/projects/import-local",
        &json_hdr,
        Some(&json!({ "path": idle_dir.to_string_lossy() }).to_string()),
    )
    .await;
    assert_eq!(imported.status, 201, "body={}", imported.body);
    let idle_proj_id = imported.json()["project"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let grp = send_http(
        addr,
        "POST",
        "/api/groups",
        &json_hdr,
        Some(&json!({ "projectId": idle_proj_id, "name": "G1" }).to_string()),
    )
    .await;
    assert_eq!(grp.status, 201, "body={}", grp.body);
    let grp_id = grp.json()["id"].as_str().unwrap().to_string();

    let unreg = send_http(
        addr,
        "DELETE",
        &format!("/api/projects/{idle_proj_id}"),
        &[],
        None,
    )
    .await;
    assert_eq!(unreg.status, 200);
    let st_after_unreg = send_http(addr, "GET", "/api/state", &[], None).await.json();
    assert!(
        st_after_unreg["groups"]
            .as_array()
            .unwrap()
            .iter()
            .all(|g| g["id"] != grp_id)
    );
    assert!(idle_dir.is_dir());

    // Hide active project -> 409 conflict.
    let hide_active = send_http(
        addr,
        "POST",
        "/api/projects/delete",
        &json_hdr,
        Some(&json!({ "projectName": "active-proj" }).to_string()),
    )
    .await;
    assert_eq!(hide_active.status, 409);

    // Clean idle -> removes s-idle, protects s-active.
    let clean = send_http(addr, "POST", "/api/projects/clean", &[], None).await;
    assert_eq!(clean.status, 200);
    let st_clean = send_http(addr, "GET", "/api/state", &[], None).await.json();
    assert!(
        st_clean["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == "s-active")
    );
    assert!(
        st_clean["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["id"] != "s-idle")
    );

    // Unhide idle-proj restores project key.
    let unhide = send_http(
        addr,
        "POST",
        "/api/projects/unhide",
        &json_hdr,
        Some(&json!({ "projectName": "idle-proj" }).to_string()),
    )
    .await;
    assert_eq!(unhide.status, 200);
    let st_unhide = send_http(addr, "GET", "/api/state", &[], None).await.json();
    assert!(
        st_unhide["hiddenProjects"]
            .as_array()
            .unwrap()
            .iter()
            .all(|k| k != "idle-proj")
    );

    // Host-local editor detection vs remote proxy headers.
    assert_eq!(st_unhide["editors"]["localSupported"], true);
    let proxied = send_http(
        addr,
        "GET",
        "/api/state",
        &[("X-Forwarded-For", "203.0.113.10")],
        None,
    )
    .await;
    assert_eq!(proxied.json()["editors"]["localSupported"], false);
    let ts_proxied = send_http(
        addr,
        "GET",
        "/api/state",
        &[("Tailscale-User-Login", "alice@example.com")],
        None,
    )
    .await;
    assert_eq!(ts_proxied.json()["editors"]["localSupported"], false);

    // Remote editor mutation -> 403 Forbidden.
    let remote_open = send_http(
        addr,
        "POST",
        "/api/editors/open",
        &[
            ("Content-Type", "application/json"),
            ("X-Forwarded-For", "203.0.113.10"),
        ],
        Some(
            &json!({
                "targetType": "project",
                "workspacePath": active_dir.to_string_lossy()
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(remote_open.status, 403);

    // Refresh editors picks up newly installed zed, and setting default works.
    editor_env.has_zed.store(true, Ordering::SeqCst);
    let refreshed = send_http(addr, "POST", "/api/editors/refresh", &[], None).await;
    assert_eq!(refreshed.status, 200);
    assert!(
        refreshed.json()["editors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == "zed")
    );
    let set_def = send_http(
        addr,
        "PUT",
        "/api/settings/default-editor",
        &json_hdr,
        Some(&json!({ "editorId": "zed" }).to_string()),
    )
    .await;
    assert_eq!(set_def.status, 200);
    assert_eq!(set_def.json()["defaultEditor"], "zed");

    // Open project, file with line jump, folder, and reject traversal.
    let open_proj = send_http(
        addr,
        "POST",
        "/api/editors/open",
        &json_hdr,
        Some(
            &json!({
                "targetType": "project",
                "workspacePath": active_dir.to_string_lossy()
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(open_proj.status, 200);
    let open_file = send_http(
        addr,
        "POST",
        "/api/editors/open",
        &json_hdr,
        Some(
            &json!({
                "targetType": "file",
                "sessionId": "s-active",
                "path": "main.rs",
                "line": 12
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(open_file.status, 200);
    let traversal = send_http(
        addr,
        "POST",
        "/api/editors/open",
        &json_hdr,
        Some(
            &json!({
                "targetType": "file",
                "sessionId": "s-active",
                "path": "../secret"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(traversal.status, 400);
    let open_folder = send_http(
        addr,
        "POST",
        "/api/editors/open-folder",
        &json_hdr,
        Some(&json!({ "sessionId": "s-active" }).to_string()),
    )
    .await;
    assert_eq!(open_folder.status, 200);

    let launched = editor_env.launched.lock().unwrap().clone();
    assert_eq!(launched.len(), 3);
    assert_eq!(launched[1].program, "/usr/local/bin/zed");
    assert!(launched[1].args[0].ends_with("main.rs:12"));
    assert_eq!(launched[2].program, "/usr/bin/open");

    handle.shutdown();
    runtime.shutdown();
}

#[tokio::test]
async fn session_markdown_list_read_save_conflict_and_guards() {
    let temp = TempDir::new("session-markdown-routes");
    let home = temp.path();
    let ws = home.join("ws/demo-proj");
    std::fs::create_dir_all(ws.join("docs")).unwrap();
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("docs/plan.md"), "# Plan\n\nInitial\n").unwrap();
    std::fs::write(ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(ws.join(".env"), "SECRET=1\n").unwrap();

    let paths = WorkspacePaths::from_home(home);
    let brain_sess = paths.antigravity_brain_dir.join("s-md-1");
    std::fs::create_dir_all(&brain_sess).unwrap();
    std::fs::write(brain_sess.join("notes.md"), "# Artifact Notes\n").unwrap();

    seed_stage5_hub_db(&paths.hub_db);
    {
        let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
        hub_store
            .set_kv(
                "session",
                "s-md-1",
                &json!({
                    "id": "s-md-1",
                    "projectName": "demo-proj",
                    "workspacePath": ws.to_string_lossy(),
                    "status": "idle"
                })
                .to_string(),
            )
            .unwrap();
        hub_store
            .set_kv(
                "message",
                "s-md-1:m1",
                &json!({
                    "id": "m1",
                    "sessionId": "s-md-1",
                    "role": "assistant",
                    "content": "Check [plan](docs/plan.md#L1) and [main](src/main.rs#L1)."
                })
                .to_string(),
            )
            .unwrap();
    }

    let store = Arc::new(SettingsStore::open(home.join(".agent-desk/state.db")).unwrap());
    let (runtime, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(home)));
    let runtime = Arc::new(runtime);
    let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(
        FakeSleepInhibitor::new(),
    )));
    let editor_env = Arc::new(MockStage5EditorEnv {
        home: home.to_path_buf(),
        launched: Mutex::new(Vec::new()),
        has_zed: AtomicBool::new(false),
    });
    let clone_runner = Arc::new(MockStage5CloneRunner {
        fail_with: Mutex::new(None),
        delay: Duration::ZERO,
    });
    let handle = agent_desk_server::start_embedded_server_on_ephemeral_port_for_stage5_test(
        ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            home_dir: Some(home.to_path_buf()),
            ..Default::default()
        },
        paths,
        Arc::clone(&runtime),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
        Arc::clone(&editor_env) as Arc<dyn agent_desk_core::editors::EditorEnv>,
        clone_runner,
    )
    .unwrap();
    let addr = handle.local_addr();
    let json_hdr = [("Content-Type", "application/json")];

    // 1. List all / markdown / code / invalid kind
    let list_all = send_http(addr, "GET", "/api/sessions/s-md-1/markdown", &[], None).await;
    assert_eq!(list_all.status, 200, "body={}", list_all.body);
    let all_paths: Vec<String> = list_all.json()["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap().to_string())
        .collect();
    assert!(all_paths.contains(&"docs/plan.md".to_string()));
    assert!(all_paths.contains(&"src/main.rs".to_string()));
    assert!(all_paths.contains(&"@artifact/notes.md".to_string()));

    let list_code = send_http(
        addr,
        "GET",
        "/api/sessions/s-md-1/markdown?kind=code",
        &[],
        None,
    )
    .await;
    assert_eq!(list_code.status, 200);
    assert_eq!(list_code.json()["files"].as_array().unwrap().len(), 1);
    assert_eq!(list_code.json()["files"][0]["path"], "src/main.rs");

    let list_bad = send_http(
        addr,
        "GET",
        "/api/sessions/s-md-1/markdown?kind=invalid",
        &[],
        None,
    )
    .await;
    assert_eq!(list_bad.status, 400);

    // 2. Read markdown + 304 Not Modified + Read code + Read secret 403
    let read_md = send_http(
        addr,
        "GET",
        "/api/sessions/s-md-1/markdown/file?path=docs/plan.md",
        &[],
        None,
    )
    .await;
    assert_eq!(read_md.status, 200);
    let md_json = read_md.json();
    assert_eq!(md_json["kind"], "markdown");
    assert_eq!(md_json["readOnly"], false);
    let hash1 = md_json["hash"].as_str().unwrap().to_string();

    let not_mod = send_http(
        addr,
        "GET",
        &format!("/api/sessions/s-md-1/markdown/file?path=docs/plan.md&ifNoneMatch={hash1}"),
        &[],
        None,
    )
    .await;
    assert_eq!(not_mod.status, 304);

    let read_code = send_http(
        addr,
        "GET",
        "/api/sessions/s-md-1/markdown/file?path=src/main.rs",
        &[],
        None,
    )
    .await;
    assert_eq!(read_code.status, 200);
    assert_eq!(read_code.json()["kind"], "code");
    assert_eq!(read_code.json()["readOnly"], true);
    assert_eq!(read_code.json()["language"], "rust");

    let read_secret = send_http(
        addr,
        "GET",
        "/api/sessions/s-md-1/markdown/file?path=.env",
        &[],
        None,
    )
    .await;
    assert_eq!(read_secret.status, 403);

    // 3. Save markdown, stale hash 409 conflict with current doc, force overwrite, reject code save 400
    let saved = send_http(
        addr,
        "PUT",
        "/api/sessions/s-md-1/markdown/file",
        &json_hdr,
        Some(
            &json!({
                "path": "docs/plan.md",
                "content": "# Plan\n\nUpdated\n",
                "expectedHash": hash1
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(saved.status, 200, "body={}", saved.body);
    let hash2 = saved.json()["hash"].as_str().unwrap().to_string();
    assert_ne!(hash2, hash1);

    let conflict = send_http(
        addr,
        "PUT",
        "/api/sessions/s-md-1/markdown/file",
        &json_hdr,
        Some(
            &json!({
                "path": "docs/plan.md",
                "content": "# Stale\n",
                "expectedHash": hash1
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(conflict.status, 409, "body={}", conflict.body);
    let conflict_json = conflict.json();
    assert_eq!(conflict_json["code"], "conflict");
    assert_eq!(conflict_json["current"]["hash"], hash2);

    let forced = send_http(
        addr,
        "PUT",
        "/api/sessions/s-md-1/markdown/file",
        &json_hdr,
        Some(
            &json!({
                "path": "docs/plan.md",
                "content": "# Forced\n",
                "expectedHash": "stale",
                "force": true
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(forced.status, 200);

    let save_code = send_http(
        addr,
        "PUT",
        "/api/sessions/s-md-1/markdown/file",
        &json_hdr,
        Some(
            &json!({
                "path": "src/main.rs",
                "content": "fn hacked() {}",
                "expectedHash": "",
                "force": true
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(save_code.status, 400);

    handle.shutdown();
    runtime.shutdown();
}

#[tokio::test]
async fn session_markdown_file_git_changes_route_handles_statuses_and_guards() {
    let temp = TempDir::new("session-markdown-git-changes");
    let home = temp.path();
    let repo_ws = home.join("ws/repo-proj");
    std::fs::create_dir_all(repo_ws.join("src")).unwrap();
    std::fs::write(repo_ws.join("src/clean.rs"), "fn clean() {}\n").unwrap();
    std::fs::write(
        repo_ws.join("src/modified.rs"),
        "fn a() {}\nfn b() {}\nfn c() {}\n",
    )
    .unwrap();

    run_git(&repo_ws, &["init"]);
    run_git(&repo_ws, &["config", "user.email", "test@example.com"]);
    run_git(&repo_ws, &["config", "user.name", "Test User"]);
    run_git(&repo_ws, &["add", "."]);
    run_git(&repo_ws, &["commit", "-m", "initial"]);

    // Modify one tracked file and add one untracked file
    std::fs::write(
        repo_ws.join("src/modified.rs"),
        "fn a() {}\nfn b_changed() {}\nfn c() {}\nfn d() {}\n",
    )
    .unwrap();
    std::fs::write(repo_ws.join("src/untracked.rs"), "fn new_one() {}\n").unwrap();

    // Non-git workspace
    let plain_ws = home.join("ws/plain-proj");
    std::fs::create_dir_all(&plain_ws).unwrap();
    std::fs::write(plain_ws.join("notes.md"), "# Notes\n").unwrap();

    // Workspace outside allowed roots
    let outside_ws = home.join("outside/other-proj");
    std::fs::create_dir_all(&outside_ws).unwrap();
    std::fs::write(outside_ws.join("file.rs"), "fn x() {}\n").unwrap();

    let paths = WorkspacePaths::from_home(home);
    seed_stage5_hub_db(&paths.hub_db);
    {
        let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
        for (id, name, ws) in [
            ("s-git-1", "repo-proj", &repo_ws),
            ("s-plain-1", "plain-proj", &plain_ws),
            ("s-outside-1", "other-proj", &outside_ws),
        ] {
            hub_store
                .set_kv(
                    "session",
                    id,
                    &json!({
                        "id": id,
                        "projectName": name,
                        "workspacePath": ws.to_string_lossy(),
                        "status": "idle"
                    })
                    .to_string(),
                )
                .unwrap();
        }
    }

    let store = Arc::new(SettingsStore::open(home.join(".agent-desk/state.db")).unwrap());
    let (runtime, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(home)));
    let runtime = Arc::new(runtime);
    let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(
        FakeSleepInhibitor::new(),
    )));
    let editor_env = Arc::new(MockStage5EditorEnv {
        home: home.to_path_buf(),
        launched: Mutex::new(Vec::new()),
        has_zed: AtomicBool::new(false),
    });
    let clone_runner = Arc::new(MockStage5CloneRunner {
        fail_with: Mutex::new(None),
        delay: Duration::ZERO,
    });
    let handle = agent_desk_server::start_embedded_server_on_ephemeral_port_for_stage5_test(
        ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            home_dir: Some(home.to_path_buf()),
            allowed_roots: Some(vec![home.join("ws")]),
            ..Default::default()
        },
        paths,
        Arc::clone(&runtime),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
        Arc::clone(&editor_env) as Arc<dyn agent_desk_core::editors::EditorEnv>,
        clone_runner,
    )
    .unwrap();
    let addr = handle.local_addr();

    // 1. Clean tracked file -> 200 OK, null JSON
    let clean = send_http(
        addr,
        "GET",
        "/api/sessions/s-git-1/markdown/file/git-changes?path=src/clean.rs",
        &[],
        None,
    )
    .await;
    assert_eq!(clean.status, 200, "body={}", clean.body);
    assert!(clean.json().is_null(), "expected null, got {}", clean.body);

    // 2. Modified tracked file -> 200 OK, FileLineChanges JSON
    let modified = send_http(
        addr,
        "GET",
        "/api/sessions/s-git-1/markdown/file/git-changes?path=src/modified.rs",
        &[],
        None,
    )
    .await;
    assert_eq!(modified.status, 200, "body={}", modified.body);
    let mod_json = modified.json();
    assert_eq!(mod_json["status"], "modified");
    assert_eq!(mod_json["additions"], 2);
    assert_eq!(mod_json["deletions"], 1);
    assert_eq!(mod_json["lines"]["2"], "modified");
    assert_eq!(mod_json["lines"]["4"], "added");

    // 3. Untracked file -> 200 OK, FileLineChanges JSON
    let untracked = send_http(
        addr,
        "GET",
        "/api/sessions/s-git-1/markdown/file/git-changes?path=src/untracked.rs",
        &[],
        None,
    )
    .await;
    assert_eq!(untracked.status, 200, "body={}", untracked.body);
    let unt_json = untracked.json();
    assert_eq!(unt_json["status"], "untracked");
    assert_eq!(unt_json["additions"], 1);
    assert_eq!(unt_json["deletions"], 0);
    assert_eq!(unt_json["lines"]["1"], "added");

    // 4. Invalid paths -> 400 Bad Request
    for bad_query in [
        "",
        "?path=",
        "?path=../secret.rs",
        "?path=src/../clean.rs",
        "?path=/etc/passwd",
    ] {
        let resp = send_http(
            addr,
            "GET",
            &format!("/api/sessions/s-git-1/markdown/file/git-changes{bad_query}"),
            &[],
            None,
        )
        .await;
        assert_eq!(
            resp.status, 400,
            "query={bad_query} status={} body={}",
            resp.status, resp.body
        );
    }

    // 5. Non-git workspace -> 200 OK, null JSON
    let non_git = send_http(
        addr,
        "GET",
        "/api/sessions/s-plain-1/markdown/file/git-changes?path=notes.md",
        &[],
        None,
    )
    .await;
    assert_eq!(non_git.status, 200, "body={}", non_git.body);
    assert!(
        non_git.json().is_null(),
        "expected null, got {}",
        non_git.body
    );

    // 6. Workspace outside allowed roots -> 400 Bad Request
    let outside = send_http(
        addr,
        "GET",
        "/api/sessions/s-outside-1/markdown/file/git-changes?path=file.rs",
        &[],
        None,
    )
    .await;
    assert_eq!(outside.status, 400, "body={}", outside.body);

    // 7. Unknown session -> 404 Not Found
    let missing_session = send_http(
        addr,
        "GET",
        "/api/sessions/no-such-session/markdown/file/git-changes?path=src/clean.rs",
        &[],
        None,
    )
    .await;
    assert_eq!(missing_session.status, 404, "body={}", missing_session.body);

    handle.shutdown();
    runtime.shutdown();
}

#[tokio::test]
async fn create_session_isolate_worktree_validation_and_creation() {
    use agent_desk_core::metadata::get_session_worktree;
    use std::process::Command;

    let temp = TempDir::new("create-session-wt");
    let paths = WorkspacePaths::from_home(temp.path());
    let non_git_dir = temp.path().join("repos").join("PlainDir");
    let git_dir = temp.path().join("repos").join("GitProj");
    std::fs::create_dir_all(&non_git_dir).unwrap();
    std::fs::create_dir_all(&git_dir).unwrap();

    // Initialize a minimal git repo in git_dir on branch `main`.
    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test User"],
    ] {
        let st = Command::new("git")
            .args(&args)
            .current_dir(&git_dir)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?} failed");
    }
    std::fs::write(git_dir.join("README.md"), "# test\n").unwrap();
    let st = Command::new("git")
        .args(["add", "."])
        .current_dir(&git_dir)
        .status()
        .unwrap();
    assert!(st.success());
    let st = Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(&git_dir)
        .status()
        .unwrap();
    assert!(st.success());

    let store = Arc::new(
        SettingsStore::open(temp.path().join(".agent-desk").join("state.db"))
            .expect("temp settings store should open"),
    );
    let (acp, _recorded_prompts) = make_recording_acp("s-wt", "Worktree reply");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("wt-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(Arc::clone(&store)),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();
    let auth_header = ("Authorization", "Bearer wt-pin");
    let json_ct = ("Content-Type", "application/json");

    // 1. isolateWorktree: true on non-git dir -> 400 git_worktree_unavailable
    let non_git_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": non_git_dir.display().to_string(),
                "prompt": "Try isolate on plain dir",
                "isolateWorktree": true
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(non_git_resp.status, 400, "body={}", non_git_resp.body);
    assert_eq!(non_git_resp.json()["code"], "git_worktree_unavailable");

    // 2. isolateWorktree: true combined with parentSessionId -> 400 invalid_worktree_request
    let sub_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": git_dir.display().to_string(),
                "prompt": "Try isolate on sub",
                "parentSessionId": "s-parent",
                "isolateWorktree": true
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(sub_resp.status, 400, "body={}", sub_resp.body);
    assert_eq!(sub_resp.json()["code"], "invalid_worktree_request");

    // 2b. isolateWorktree: true combined with branchFromSessionId -> 400 invalid_worktree_request
    let branch_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": git_dir.display().to_string(),
                "prompt": "Try isolate on branch",
                "branchFromSessionId": "s-src",
                "branchFromStepIndex": 1,
                "isolateWorktree": true
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(branch_resp.status, 400, "body={}", branch_resp.body);
    assert_eq!(branch_resp.json()["code"], "invalid_worktree_request");

    // 3. isolateWorktree: true on valid git repo -> 202 and persists worktree metadata
    let ok_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": git_dir.display().to_string(),
                "prompt": "Work on isolated branch",
                "isolateWorktree": true,
                "worktreeBranch": "feat/api-isolated"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(ok_resp.status, 202, "body={}", ok_resp.body);

    // Wait briefly for async on_created callback.
    let mut persisted = None;
    for _ in 0..40 {
        if let Ok(Some(wt)) = get_session_worktree(&store, "s-wt-1") {
            persisted = Some(wt);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let wt = persisted.expect("session worktree metadata should be saved in state.db");
    assert_eq!(wt.worktree_branch, "feat/api-isolated");
    assert_eq!(wt.base_branch, "main");
    assert!(std::path::Path::new(&wt.worktree_path).exists());

    // 3b. Duplicate branch name -> 400 git_worktree_unavailable and no extra worktree created
    let wt_entries_before = std::fs::read_dir(git_dir.join(".worktrees"))
        .unwrap()
        .count();
    let dup_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": git_dir.display().to_string(),
                "prompt": "Duplicate branch",
                "isolateWorktree": true,
                "worktreeBranch": "feat/api-isolated"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(dup_resp.status, 400, "body={}", dup_resp.body);
    assert_eq!(dup_resp.json()["code"], "git_worktree_unavailable");
    assert_eq!(
        std::fs::read_dir(git_dir.join(".worktrees"))
            .unwrap()
            .count(),
        wt_entries_before
    );

    // 4. isolateWorktree: false on git repo keeps direct behavior (no extra .worktrees entry)
    let direct_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": git_dir.display().to_string(),
                "prompt": "Direct session on git dir",
                "isolateWorktree": false
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(direct_resp.status, 202, "body={}", direct_resp.body);
    assert_eq!(
        std::fs::read_dir(git_dir.join(".worktrees"))
            .unwrap()
            .count(),
        wt_entries_before
    );

    // 5. Sync launch failure after ACP shutdown rolls back worktree directory and branch
    acp.shutdown();
    let fail_resp = send_http(
        addr,
        "POST",
        "/api/sessions",
        &[auth_header, json_ct],
        Some(
            &json!({
                "workspacePath": git_dir.display().to_string(),
                "prompt": "Should fail and rollback",
                "isolateWorktree": true,
                "worktreeBranch": "feat/should-rollback"
            })
            .to_string(),
        ),
    )
    .await;
    assert!(
        fail_resp.status >= 400,
        "expected failure after shutdown, got {} {}",
        fail_resp.status,
        fail_resp.body
    );
    assert_eq!(
        std::fs::read_dir(git_dir.join(".worktrees"))
            .unwrap()
            .count(),
        wt_entries_before,
        "worktree directory should have been rolled back"
    );
    let branches_out = Command::new("git")
        .args(["branch", "--list", "feat/should-rollback"])
        .current_dir(&git_dir)
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&branches_out.stdout)
            .trim()
            .is_empty(),
        "rollback branch should have been deleted"
    );

    handle.shutdown();
}

#[tokio::test]
async fn create_session_isolate_worktree_returns_503_without_settings_store() {
    use std::process::Command;

    let temp = TempDir::new("create-session-wt-503");
    let paths = WorkspacePaths::from_home(temp.path());
    let git_dir = temp.path().join("repos").join("GitProj");
    std::fs::create_dir_all(&git_dir).unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test User"],
    ] {
        assert!(
            Command::new("git")
                .args(&args)
                .current_dir(&git_dir)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(git_dir.join("README.md"), "# test\n").unwrap();
    assert!(
        Command::new("git")
            .args(["add", "."])
            .current_dir(&git_dir)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .args(["commit", "-m", "init"])
            .current_dir(&git_dir)
            .status()
            .unwrap()
            .success()
    );

    let (acp, _) = make_recording_acp("s-wt-503", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("wt-503-pin".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };
    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        None,
        make_default_auto_approve(),
    )
    .expect("server should start");
    let resp = send_http(
        handle.local_addr(),
        "POST",
        "/api/sessions",
        &[
            ("Authorization", "Bearer wt-503-pin"),
            ("Content-Type", "application/json"),
        ],
        Some(
            &json!({
                "workspacePath": git_dir.display().to_string(),
                "prompt": "No store",
                "isolateWorktree": true
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(resp.status, 503, "body={}", resp.body);
    assert!(!git_dir.join(".worktrees").exists());

    handle.shutdown();
    acp.shutdown();
}

#[tokio::test]
async fn state_endpoint_and_ws_hello_include_notifications_count_and_preferences() {
    use agent_desk_core::notifications::{
        NewNotificationInput, NotificationKind, NotificationPreferencesPatch, NotificationTarget,
    };

    let temp = TempDir::new("ws-hello-notifications");
    let paths = WorkspacePaths::from_home(temp.path());
    let store =
        Arc::new(SettingsStore::open(temp.path().join(".agent-desk").join("state.db")).unwrap());
    let (acp, _) = make_recording_acp("s-notif-ws", "noop");
    let (keep_awake, _) = make_fake_keep_awake();
    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        access_token: Some("notif-secret".to_string()),
        home_dir: Some(temp.path().to_path_buf()),
        ..Default::default()
    };

    let handle = start_embedded_server_on_ephemeral_port(
        cfg,
        paths,
        Arc::clone(&acp),
        AppInfo::default(),
        keep_awake,
        Some(store),
        make_default_auto_approve(),
    )
    .expect("server should start");
    let addr = handle.local_addr();

    handle
        .publish_app_update_notification("v2.0.0", Some("Major update"))
        .expect("update notification should publish");
    handle
        .publish_notification(NewNotificationInput {
            kind: NotificationKind::SessionDone,
            severity: None,
            title: "Finished".to_string(),
            subtitle: None,
            body: "All checks green".to_string(),
            project_name: Some("agent-desk".to_string()),
            target: Some(NotificationTarget::Session {
                session_id: "s-notif-ws".to_string(),
                subagent_id: None,
            }),
            dedupe_key: None,
            created_at_ms: None,
        })
        .expect("session notification should publish");
    handle
        .update_notification_preferences(&NotificationPreferencesPatch {
            workflow_status: Some(false),
            git_new_pr: Some(false),
            ..Default::default()
        })
        .unwrap();

    let state_resp = send_http(
        addr,
        "GET",
        "/api/state",
        &[("Authorization", "Bearer notif-secret")],
        None,
    )
    .await;
    assert_eq!(state_resp.status, 200, "body={}", state_resp.body);
    let state_json: Value = serde_json::from_str(&state_resp.body).unwrap();
    assert_eq!(state_json["unreadNotificationsCount"], 2);
    assert_eq!(state_json["notificationPreferences"]["enabled"], true);
    assert_eq!(
        state_json["notificationPreferences"]["workflowStatus"],
        false
    );
    assert_eq!(state_json["notificationPreferences"]["gitNewPr"], false);
    assert_eq!(state_json["notificationPreferences"]["appUpdate"], true);

    let mut ws = RawWsClient::connect(addr, "/ws?token=notif-secret")
        .await
        .expect("websocket handshake should succeed");
    let hello = read_ws_until(&mut ws, |v| v["type"] == "hello").await;
    assert_eq!(hello["unreadNotificationsCount"], 2);
    assert_eq!(hello["notificationPreferences"]["enabled"], true);
    assert_eq!(hello["notificationPreferences"]["workflowStatus"], false);
    assert_eq!(hello["notificationPreferences"]["gitNewPr"], false);
    assert_eq!(hello["notificationPreferences"]["appUpdate"], true);

    handle.shutdown();
    acp.shutdown();
}
