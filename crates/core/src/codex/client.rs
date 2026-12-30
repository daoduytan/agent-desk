//! Low-level `codex app-server --stdio` JSON-RPC 2.0 client and configuration.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::acp::client::resolve_named_binaries;
use crate::acp::{AcpStarter, AcpTransport, DefaultAcpStarter};
use crate::models::CoreError;

/// App-facing session id prefix for Codex threads.
pub const CODEX_SESSION_PREFIX: &str = "codex-";

/// User-facing message when the Codex CLI binary cannot be found or started.
pub const CODEX_MISSING_BINARY_MESSAGE: &str =
    "Codex CLI not found. Install `codex` and run `codex login`.";

/// User-facing message when the Codex CLI is not authenticated.
pub const CODEX_AUTH_REQUIRED_MESSAGE: &str =
    "Codex is not signed in. Run `codex login` in Terminal and try again.";

/// User-facing message when the Codex CLI does not speak the app-server protocol.
pub const CODEX_INCOMPATIBLE_PROTOCOL_MESSAGE: &str = "Codex CLI is incompatible with app-server";

const DEFAULT_DECISION_TIMEOUT: Duration = Duration::from_secs(580);
const STDERR_RING_CAPACITY: usize = 4096;
const CALL_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Configuration for the Codex app-server client.
#[derive(Clone)]
pub struct CodexConfig {
    pub binary_path: Option<PathBuf>,
    pub home_dir: Option<PathBuf>,
    pub starter: Arc<dyn AcpStarter>,
    pub decision_timeout: Duration,
}

impl fmt::Debug for CodexConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodexConfig")
            .field("binary_path", &self.binary_path)
            .field("home_dir", &self.home_dir)
            .field("decision_timeout", &self.decision_timeout)
            .finish_non_exhaustive()
    }
}

impl CodexConfig {
    /// Builds the default Codex config, resolving `codex` from `home_dir`, `PATH`,
    /// and standard macOS install locations.
    pub fn default_codex(home_dir: Option<&Path>) -> Self {
        Self {
            binary_path: resolve_codex_binary(home_dir, std::env::var_os("PATH").as_deref()),
            home_dir: home_dir.map(Path::to_path_buf),
            starter: Arc::new(DefaultAcpStarter),
            decision_timeout: DEFAULT_DECISION_TIMEOUT,
        }
    }
}

/// Resolves the `codex` binary across `~/.local/bin`, `PATH`, `/opt/homebrew/bin`,
/// `/usr/local/bin`.
pub fn resolve_codex_binary(home_dir: Option<&Path>, path_env: Option<&OsStr>) -> Option<PathBuf> {
    resolve_named_binaries(home_dir, path_env, &["codex"])
}

/// Builds the Codex app-server arguments.
pub fn build_codex_app_server_args() -> Vec<String> {
    vec!["app-server".to_string(), "--stdio".to_string()]
}

/// Incoming server-initiated message from `codex app-server`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexIncoming {
    Notification {
        method: String,
        params: Value,
    },
    ServerRequest {
        id: Value,
        method: String,
        params: Value,
    },
}

/// Callback handling notifications and server requests.
pub type CodexIncomingHandler = Arc<dyn Fn(CodexIncoming) + Send + Sync>;
/// Callback invoked once when the subprocess stdout reaches EOF.
pub type CodexExitHandler = Arc<dyn Fn() + Send + Sync>;

struct ClientInner {
    pid: Option<u32>,
    stdin: Mutex<Box<dyn Write + Send>>,
    pending: Mutex<HashMap<u64, mpsc::Sender<Result<Value, CoreError>>>>,
    next_id: AtomicU64,
    closed: AtomicBool,
    incoming: Mutex<Option<CodexIncomingHandler>>,
    exit: Mutex<Option<CodexExitHandler>>,
    stderr_tail: Arc<Mutex<String>>,
    shutdown: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl ClientInner {
    fn dead_error(&self) -> CoreError {
        let tail = lock_unpoisoned(&self.stderr_tail).clone();
        if tail.trim().is_empty() {
            CoreError::Acp("codex app-server stopped".to_string())
        } else {
            CoreError::Acp(format!("codex app-server stopped: {}", tail.trim()))
        }
    }

    fn write_json(&self, value: &Value) -> Result<(), CoreError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(self.dead_error());
        }
        let mut raw = serde_json::to_vec(value)
            .map_err(|err| CoreError::Acp(format!("codex rpc encode failed: {err}")))?;
        raw.push(b'\n');
        let mut stdin = lock_unpoisoned(&self.stdin);
        stdin
            .write_all(&raw)
            .and_then(|_| stdin.flush())
            .map_err(|_| self.dead_error())
    }

    fn handle_message(&self, value: Value) {
        let method = value
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_string);
        let id = value.get("id").cloned().filter(|v| !v.is_null());
        match (method, id) {
            (Some(method), Some(id)) => {
                let incoming = CodexIncoming::ServerRequest {
                    id,
                    method,
                    params: value.get("params").cloned().unwrap_or(Value::Null),
                };
                let handler = lock_unpoisoned(&self.incoming).clone();
                match handler {
                    Some(handler) => handler(incoming),
                    None => {
                        if let CodexIncoming::ServerRequest { id, .. } = incoming {
                            let _ = self.write_json(&json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32601, "message": "unhandled server request" }
                            }));
                        }
                    }
                }
            }
            (Some(method), None) => {
                let incoming = CodexIncoming::Notification {
                    method,
                    params: value.get("params").cloned().unwrap_or(Value::Null),
                };
                if let Some(handler) = lock_unpoisoned(&self.incoming).clone() {
                    handler(incoming);
                }
            }
            (None, Some(id)) => {
                let Some(numeric_id) = id.as_u64() else {
                    return;
                };
                let Some(tx) = lock_unpoisoned(&self.pending).remove(&numeric_id) else {
                    return;
                };
                let result = match value.get("error") {
                    Some(err) if !err.is_null() => {
                        let code = err.get("code").and_then(Value::as_i64).unwrap_or(0);
                        let message = err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown error");
                        Err(CoreError::Acp(format!("codex rpc error {code}: {message}")))
                    }
                    _ => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
                };
                let _ = tx.send(result);
            }
            (None, None) => {}
        }
    }

    fn handle_eof(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending: Vec<_> = lock_unpoisoned(&self.pending)
            .drain()
            .map(|(_, tx)| tx)
            .collect();
        let err = self.dead_error();
        for tx in pending {
            let _ = tx.send(Err(CoreError::Acp(err.to_string())));
        }
        if let Some(handler) = lock_unpoisoned(&self.exit).clone() {
            handler();
        }
    }
}

/// JSON-RPC 2.0 client for one `codex app-server --stdio` subprocess.
pub struct CodexClient {
    inner: Arc<ClientInner>,
    reader: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for CodexClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodexClient")
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

impl CodexClient {
    /// Spawns the Codex app-server subprocess.
    pub fn spawn(cfg: &CodexConfig) -> Result<Self, CoreError> {
        let Some(binary_path) = cfg.binary_path.as_deref() else {
            return Err(CoreError::Acp(CODEX_MISSING_BINARY_MESSAGE.to_string()));
        };
        let binary = binary_path.to_string_lossy().to_string();
        let args = build_codex_app_server_args();
        let transport = cfg
            .starter
            .start(&binary, &args)
            .map_err(|err| CoreError::Acp(format!("{CODEX_MISSING_BINARY_MESSAGE} ({err})")))?;
        Self::from_transport(transport)
    }

    fn from_transport(transport: AcpTransport) -> Result<Self, CoreError> {
        let AcpTransport {
            stdin,
            stdout,
            stderr,
            pid,
            shutdown,
        } = transport;
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        if let Some(mut stderr) = stderr {
            let tail = Arc::clone(&stderr_tail);
            let _ = thread::Builder::new()
                .name("codex-stderr".to_string())
                .spawn(move || {
                    let mut buf = [0u8; 1024];
                    loop {
                        match stderr.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let chunk = String::from_utf8_lossy(&buf[..n]);
                                let mut guard = lock_unpoisoned(&tail);
                                guard.push_str(&chunk);
                                if guard.len() > STDERR_RING_CAPACITY {
                                    let excess = guard.len() - STDERR_RING_CAPACITY;
                                    let cut = guard
                                        .char_indices()
                                        .find(|(idx, _)| *idx >= excess)
                                        .map(|(idx, _)| idx)
                                        .unwrap_or(0);
                                    guard.drain(..cut);
                                }
                            }
                        }
                    }
                });
        }
        let inner = Arc::new(ClientInner {
            pid,
            stdin: Mutex::new(stdin),
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            incoming: Mutex::new(None),
            exit: Mutex::new(None),
            stderr_tail,
            shutdown: Mutex::new(Some(shutdown)),
        });
        let reader_inner = Arc::clone(&inner);
        let reader = thread::Builder::new()
            .name("codex-rpc-reader".to_string())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
                                reader_inner.handle_message(value);
                            }
                        }
                    }
                }
                reader_inner.handle_eof();
            })
            .map_err(|err| CoreError::Acp(format!("failed to spawn codex reader: {err}")))?;
        Ok(Self {
            inner,
            reader: Mutex::new(Some(reader)),
        })
    }

    /// Registers the handler for notifications and server requests.
    pub fn set_incoming_handler(&self, handler: CodexIncomingHandler) {
        *lock_unpoisoned(&self.inner.incoming) = Some(handler);
    }

    /// Registers the handler invoked once when the subprocess exits.
    pub fn set_exit_handler(&self, handler: CodexExitHandler) {
        *lock_unpoisoned(&self.inner.exit) = Some(handler);
    }

    /// Sends a JSON-RPC request and waits for its response.
    pub fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, CoreError> {
        self.call_with_cancel(method, params, &AtomicBool::new(false), timeout)
    }

    /// Sends a JSON-RPC request, polling `cancel_flag` while waiting.
    pub fn call_with_cancel(
        &self,
        method: &str,
        params: Value,
        cancel_flag: &AtomicBool,
        timeout: Duration,
    ) -> Result<Value, CoreError> {
        if self.inner.closed.load(Ordering::Acquire) {
            return Err(self.inner.dead_error());
        }
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        lock_unpoisoned(&self.inner.pending).insert(id, tx);
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.inner.write_json(&request) {
            lock_unpoisoned(&self.inner.pending).remove(&id);
            return Err(err);
        }
        let deadline = Instant::now() + timeout;
        loop {
            if cancel_flag.load(Ordering::Acquire) {
                lock_unpoisoned(&self.inner.pending).remove(&id);
                return Err(CoreError::Acp(format!("codex rpc `{method}` cancelled")));
            }
            let now = Instant::now();
            if now >= deadline {
                lock_unpoisoned(&self.inner.pending).remove(&id);
                return Err(CoreError::Acp(format!("codex rpc `{method}` timeout")));
            }
            let wait = (deadline - now).min(CALL_POLL_INTERVAL);
            match rx.recv_timeout(wait) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(self.inner.dead_error());
                }
            }
        }
    }

    /// Sends a JSON-RPC notification (no id).
    pub fn notify(&self, method: &str, params: Value) -> Result<(), CoreError> {
        let message = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.inner.write_json(&message)
    }

    /// Responds to a server request with a result.
    pub fn respond_result(&self, id: Value, result: Value) -> Result<(), CoreError> {
        let message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        });
        self.inner.write_json(&message)
    }

    /// Responds to a server request with an error.
    pub fn respond_error(&self, id: Value, code: i64, message: &str) -> Result<(), CoreError> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        });
        self.inner.write_json(&payload)
    }

    /// Returns the captured stderr tail.
    pub fn stderr_tail(&self) -> String {
        lock_unpoisoned(&self.inner.stderr_tail).clone()
    }

    /// Returns whether the subprocess has exited or been closed.
    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    /// Returns the OS process ID of the backing subprocess, if known.
    pub fn pid(&self) -> Option<u32> {
        self.inner.pid
    }

    /// Closes stdin and kills the subprocess.
    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::Release);
        if let Some(shutdown) = lock_unpoisoned(&self.inner.shutdown).take() {
            shutdown();
        }
        let handle = lock_unpoisoned(&self.reader).take();
        if let Some(handle) = handle
            && handle.thread().id() != thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for CodexClient {
    fn drop(&mut self) {
        if let Some(shutdown) = lock_unpoisoned(&self.inner.shutdown).take() {
            shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::fs;
    use std::io;
    use std::sync::Condvar;
    use std::sync::atomic::AtomicUsize;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[derive(Clone)]
    struct MemPipeControl {
        shared: Arc<(Mutex<MemPipeState>, Condvar)>,
    }

    struct MemPipeState {
        buf: VecDeque<u8>,
        closed: bool,
    }

    impl MemPipeControl {
        fn force_close(&self) {
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().expect("mempipe lock");
            state.closed = true;
            cvar.notify_all();
        }
    }

    struct MemPipeReader {
        shared: Arc<(Mutex<MemPipeState>, Condvar)>,
    }

    impl Read for MemPipeReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if out.is_empty() {
                return Ok(0);
            }
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().expect("mempipe lock");
            while state.buf.is_empty() && !state.closed {
                state = cvar.wait(state).expect("mempipe wait");
            }
            if state.buf.is_empty() {
                return Ok(0);
            }
            let count = out.len().min(state.buf.len());
            for byte in out.iter_mut().take(count) {
                *byte = state.buf.pop_front().expect("checked non-empty");
            }
            Ok(count)
        }
    }

    struct MemPipeWriter {
        shared: Arc<(Mutex<MemPipeState>, Condvar)>,
    }

    impl Write for MemPipeWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().expect("mempipe lock");
            if state.closed {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"));
            }
            state.buf.extend(data);
            cvar.notify_all();
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Drop for MemPipeWriter {
        fn drop(&mut self) {
            let (lock, cvar) = &*self.shared;
            let mut state = lock.lock().expect("mempipe lock");
            state.closed = true;
            cvar.notify_all();
        }
    }

    fn mem_pipe() -> (MemPipeReader, MemPipeWriter, MemPipeControl) {
        let shared = Arc::new((
            Mutex::new(MemPipeState {
                buf: VecDeque::new(),
                closed: false,
            }),
            Condvar::new(),
        ));
        (
            MemPipeReader {
                shared: Arc::clone(&shared),
            },
            MemPipeWriter {
                shared: Arc::clone(&shared),
            },
            MemPipeControl { shared },
        )
    }

    fn write_json_line(writer: &mut impl Write, val: &Value) {
        let mut raw = serde_json::to_vec(val).expect("serialize test json");
        raw.push(b'\n');
        let _ = writer.write_all(&raw);
        let _ = writer.flush();
    }

    fn read_json_line(reader: &mut BufReader<MemPipeReader>) -> Option<Value> {
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => return None,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    return serde_json::from_str(trimmed).ok();
                }
                Err(_) => return None,
            }
        }
    }

    type ServerHandler = Box<dyn Fn(usize, BufReader<MemPipeReader>, MemPipeWriter) + Send + Sync>;

    struct ScriptedCodexStarter {
        starts: AtomicUsize,
        handler: Arc<dyn Fn(usize) -> Result<ServerHandler, CoreError> + Send + Sync>,
    }

    impl ScriptedCodexStarter {
        fn new(
            handler: impl Fn(usize) -> Result<ServerHandler, CoreError> + Send + Sync + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                starts: AtomicUsize::new(0),
                handler: Arc::new(handler),
            })
        }

        fn start_count(&self) -> usize {
            self.starts.load(Ordering::Acquire)
        }
    }

    impl AcpStarter for ScriptedCodexStarter {
        fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
            let idx = self.starts.fetch_add(1, Ordering::AcqRel);
            let server_fn = (self.handler)(idx)?;
            let (stdin_r, stdin_w, stdin_ctrl) = mem_pipe();
            let (stdout_r, stdout_w, stdout_ctrl) = mem_pipe();
            thread::spawn(move || {
                server_fn(idx, BufReader::new(stdin_r), stdout_w);
            });
            Ok(AcpTransport {
                stdin: Box::new(stdin_w),
                stdout: Box::new(stdout_r),
                stderr: None,
                pid: None,
                shutdown: Box::new(move || {
                    stdin_ctrl.force_close();
                    stdout_ctrl.force_close();
                }),
            })
        }
    }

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
                "agent_desk_codex_client_{label}_{}_{unique}",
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

    fn write_test_file(path: &Path, executable: bool) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(path, b"#!/bin/sh\nexit 0\n").expect("write test file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if executable { 0o755 } else { 0o644 };
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set permissions");
        }
        #[cfg(not(unix))]
        let _ = executable;
    }

    #[test]
    fn resolve_codex_binary_prefers_local_bin_then_path() {
        let temp = TempDir::new("resolve");
        let home_dir = temp.path().join("home");
        let home_bin = home_dir.join(".local/bin/codex");
        let path_dir_1 = temp.path().join("bin1");
        let path_dir_2 = temp.path().join("bin2");
        let path_bin_1 = path_dir_1.join("codex");
        let path_bin_2 = path_dir_2.join("codex");
        write_test_file(&path_bin_1, false);
        write_test_file(&path_bin_2, true);
        let joined_path =
            std::env::join_paths([&path_dir_1, &path_dir_2]).expect("join temp PATH entries");
        let path_env = joined_path.as_os_str();

        // Non-executable in bin1 and no local bin: skips to bin2 in PATH.
        assert_eq!(
            resolve_codex_binary(Some(&home_dir), Some(path_env)),
            Some(path_bin_2.clone())
        );

        // Executable in ~/.local/bin wins over PATH.
        write_test_file(&home_bin, true);
        write_test_file(&path_bin_1, true);
        assert_eq!(
            resolve_codex_binary(Some(&home_dir), Some(path_env)),
            Some(home_bin.clone())
        );

        // Without home, PATH order is used.
        assert_eq!(
            resolve_codex_binary(None, Some(path_env)),
            Some(path_bin_1.clone())
        );

        // Missing home directory falls back to PATH.
        let missing_home = temp.path().join("nohome");
        assert_eq!(
            resolve_codex_binary(Some(&missing_home), Some(path_env)),
            Some(path_bin_1.clone())
        );
    }

    #[test]
    fn build_codex_app_server_args_returns_app_server_stdio() {
        assert_eq!(
            build_codex_app_server_args(),
            vec!["app-server".to_string(), "--stdio".to_string()]
        );
    }

    #[test]
    fn default_codex_config_uses_expected_defaults() {
        let temp = TempDir::new("default-cfg");
        let bin_dir = temp.path().join(".local/bin");
        let bin = bin_dir.join("codex");
        write_test_file(&bin, true);

        let cfg = CodexConfig::default_codex(Some(temp.path()));
        assert_eq!(cfg.binary_path, Some(bin));
        assert_eq!(cfg.decision_timeout, Duration::from_secs(580));
    }

    #[test]
    fn codex_client_matches_responses_and_dispatches_requests_and_notifications() {
        let starter = ScriptedCodexStarter::new(|_idx| {
            Ok(Box::new(|_idx, mut reader, mut writer| {
                while let Some(msg) = read_json_line(&mut reader) {
                    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                    let id = msg.get("id").cloned().unwrap_or(Value::Null);
                    if method == "initialize" {
                        write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "userAgent": "fake/1" }
                            }),
                        );
                        write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "turn/started",
                                "params": { "threadId": "th-1" }
                            }),
                        );
                        write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": 99,
                                "method": "item/commandExecution/requestApproval",
                                "params": { "command": "ls" }
                            }),
                        );
                    } else if method.is_empty() && id == json!(99) {
                        let received = msg.get("result").cloned().unwrap_or(Value::Null);
                        write_json_line(
                            &mut writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "test/echo",
                                "params": { "result": received }
                            }),
                        );
                    }
                }
            }))
        });
        let cfg = CodexConfig {
            binary_path: Some(PathBuf::from("fake-codex")),
            home_dir: None,
            starter: starter.clone(),
            decision_timeout: Duration::from_secs(5),
        };
        let client = CodexClient::spawn(&cfg).expect("spawn fake client");
        let (tx, rx) = mpsc::channel::<CodexIncoming>();
        let tx = Mutex::new(tx);
        client.set_incoming_handler(Arc::new(move |incoming| {
            let _ = tx.lock().expect("incoming tx lock").send(incoming);
        }));

        let result = client
            .call(
                "initialize",
                json!({ "clientInfo": { "name": "test" } }),
                Duration::from_secs(3),
            )
            .expect("initialize response");
        assert_eq!(result["userAgent"], "fake/1");
        assert_eq!(starter.start_count(), 1);

        let first = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("notification");
        match first {
            CodexIncoming::Notification { method, params } => {
                assert_eq!(method, "turn/started");
                assert_eq!(params["threadId"], "th-1");
            }
            other => panic!("expected notification, got {other:?}"),
        }
        let second = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("server request");
        match second {
            CodexIncoming::ServerRequest { id, method, params } => {
                assert_eq!(id, json!(99));
                assert_eq!(method, "item/commandExecution/requestApproval");
                assert_eq!(params["command"], "ls");
                client
                    .respond_result(id, json!({ "decision": "accept" }))
                    .expect("respond to server request");
            }
            other => panic!("expected server request, got {other:?}"),
        }
        let echo = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("echo notification");
        match echo {
            CodexIncoming::Notification { method, params } => {
                assert_eq!(method, "test/echo");
                assert_eq!(params["result"]["decision"], "accept");
            }
            other => panic!("expected echo notification, got {other:?}"),
        }
        client.close();
    }

    #[test]
    fn codex_client_call_times_out_and_reports_closed_process() {
        let starter = ScriptedCodexStarter::new(|_idx| {
            Ok(Box::new(|_idx, mut reader, mut writer| {
                // Read one request and never respond; wait until stdin closes.
                let _ = read_json_line(&mut reader);
                write_json_line(&mut writer, &json!({ "jsonrpc": "2.0" }));
                loop {
                    if read_json_line(&mut reader).is_none() {
                        break;
                    }
                }
            }))
        });
        let cfg = CodexConfig {
            binary_path: Some(PathBuf::from("fake-codex")),
            home_dir: None,
            starter,
            decision_timeout: Duration::from_secs(5),
        };
        let client = CodexClient::spawn(&cfg).expect("spawn fake client");

        let err = client
            .call("hung/method", json!({}), Duration::from_millis(150))
            .expect_err("call must time out");
        assert!(err.to_string().contains("timeout"), "{err}");

        client.close();
        let err = client
            .notify("initialized", json!({}))
            .expect_err("notify after close must fail");
        assert!(
            err.to_string().contains("codex app-server stopped"),
            "{err}"
        );
    }

    #[test]
    fn codex_client_exposes_transport_pid() {
        for expected in [Some(5151), None] {
            let (_stdin_r, stdin_w, stdin_ctrl) = mem_pipe();
            let (stdout_r, _stdout_w, stdout_ctrl) = mem_pipe();
            let transport = AcpTransport {
                stdin: Box::new(stdin_w),
                stdout: Box::new(stdout_r),
                stderr: None,
                pid: expected,
                shutdown: Box::new(move || {
                    stdin_ctrl.force_close();
                    stdout_ctrl.force_close();
                }),
            };
            let client = CodexClient::from_transport(transport).expect("from_transport");
            assert_eq!(client.pid(), expected);
            client.close();
        }
    }
}
